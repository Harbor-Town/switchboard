//! The audit log, sent out of the server: to whatever a company keeps its records in. `GET /v1/audit` is the log to
//! ask; this is the log arriving on its own, entry by entry, where it cannot be changed by whoever runs the server.
//!
//! Two places can be sent to, and either or both may be set:
//!
//! - the server's own output (`SB_AUDIT_STDOUT=on`), one line an entry, for a log collector that already reads it;
//! - an address (`SB_AUDIT_WEBHOOK`), which is posted a JSON array of entries, with whatever headers it asks for.
//!
//! An entry is the same line in both (`audit::lines_after` says what is in it).
//!
//! Every entry is sent, in each org's order, and none is skipped: how far each place has taken each org's entries
//! is kept in the database (migrations/0011_audit_sent.sql) and moved on only once the place has answered for them.
//! So a place that is down is sent everything it missed when it is back, a restart loses nothing, and an entry may
//! arrive twice (after an answer that was lost) but never not at all. Its `id` says it is the same one.
//!
//! With several instances on one database, one of them sends at a time.
//!
//! `SB_AUDIT_KEEP` prunes entries older than it says, and never one that a place set here has not taken.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use diesel::QueryableByName;
use diesel::sql_types as st;
use diesel_async::{AsyncConnection, RunQueryDsl};
use serde_json::Value;
use uuid::Uuid;

use crate::App;
use crate::db::Pool;

/// Where the audit log is sent, and how long it is kept.
#[derive(Clone)]
pub struct Out {
    pub stdout: bool,
    pub webhook: Option<Webhook>,
    /// Entries older than this are pruned, once every place set here has them. None: all are kept.
    pub keep: Option<Duration>,
    /// How often the log is looked at for entries to send.
    pub every: Duration,
}

impl Default for Out {
    fn default() -> Self {
        Self { stdout: false, webhook: None, keep: None, every: Duration::from_secs(2) }
    }
}

impl Out {
    /// The places set, in the order they are sent to.
    pub fn sinks(&self) -> Vec<Sink> {
        let stdout = self.stdout.then_some(Sink::Stdout);
        let webhook = self.webhook.clone().map(|to| Sink::Webhook(to, reqwest::Client::new()));
        stdout.into_iter().chain(webhook).collect()
    }
}

/// An address entries are posted to.
#[derive(Clone)]
pub struct Webhook {
    url: reqwest::Url,
    headers: reqwest::header::HeaderMap,
}

impl Webhook {
    /// From the settings: the address, and the headers to send with each post, one `Name: value` a line. They are
    /// where a collector's key goes, so they are never logged.
    pub fn parse(url: &str, headers: Option<&str>) -> Result<Self, String> {
        let url = reqwest::Url::parse(url.trim())
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
            .ok_or("SB_AUDIT_WEBHOOK: it is not an http or https address")?;
        let mut map = reqwest::header::HeaderMap::new();
        for line in headers.unwrap_or("").lines().map(str::trim).filter(|l| !l.is_empty()) {
            let bad =
                || format!("SB_AUDIT_WEBHOOK_HEADERS: a line of it is not `Name: value` (line {})", map.len() + 1);
            let (name, value) = line.split_once(':').ok_or_else(bad)?;
            let name = reqwest::header::HeaderName::from_bytes(name.trim().as_bytes()).map_err(|_| bad())?;
            let mut value = reqwest::header::HeaderValue::from_str(value.trim()).map_err(|_| bad())?;
            value.set_sensitive(true);
            map.append(name, value);
        }
        Ok(Self { url, headers: map })
    }
}

/// How long entries are kept, as the setting gives it: a whole number of days, `400d`.
pub fn keep(s: &str) -> Result<Duration, String> {
    let days = s.trim().strip_suffix('d').and_then(|n| n.parse::<u64>().ok()).filter(|n| (1..=36_500).contains(n));
    days.map(|n| Duration::from_secs(n * 86_400)).ok_or_else(|| {
        format!("SB_AUDIT_KEEP: `{}` is not a number of days from 1d to 36500d, written like 400d", s.trim())
    })
}

/// A place the log is sent to.
pub enum Sink {
    Stdout,
    Webhook(Webhook, reqwest::Client),
}

/// The most entries of one org sent at once.
const BATCH: i64 = 200;

/// How long an address is given to answer a post.
const ANSWER_WITHIN: Duration = Duration::from_secs(15);

impl Sink {
    /// What its rows in `audit_sent` and its metrics are named by.
    pub fn name(&self) -> &'static str {
        match self {
            Sink::Stdout => "stdout",
            Sink::Webhook(..) => "webhook",
        }
    }

    /// Hand these over. Ok only once the place has them.
    async fn deliver(&self, lines: &[Value]) -> Result<(), String> {
        match self {
            Sink::Stdout => {
                use std::io::Write;
                let mut text = String::new();
                for line in lines {
                    text.push_str(&line.to_string());
                    text.push('\n');
                }
                // Whole lines in one write, so nothing else the server prints lands inside one.
                let mut out = std::io::stdout().lock();
                out.write_all(text.as_bytes()).and_then(|()| out.flush()).map_err(|e| e.to_string())
            }
            Sink::Webhook(to, http) => {
                let post = http.post(to.url.clone()).headers(to.headers.clone()).timeout(ANSWER_WITHIN).json(&lines);
                // The address may hold a key, so an error never repeats it.
                let answer = post.send().await.map_err(|e| e.without_url().to_string())?;
                if answer.status().is_success() {
                    Ok(())
                } else {
                    Err(format!("it answered {}", answer.status().as_u16()))
                }
            }
        }
    }
}

#[derive(QueryableByName)]
struct Behind {
    #[diesel(sql_type = st::Uuid)]
    id: Uuid,
}

#[derive(QueryableByName)]
struct Flag {
    #[diesel(sql_type = st::Bool)]
    it: bool,
}

#[derive(QueryableByName)]
struct Number {
    #[diesel(sql_type = st::BigInt)]
    it: i64,
}

/// Send one place everything it has not taken, at most a batch for each org. Gives how many entries it took. On an
/// error nothing it was not handed is marked as taken, and what was is taken as far as it answered.
pub async fn pass(pool: &Pool, sink: &Sink) -> anyhow::Result<u64> {
    let behind: Vec<Behind> = {
        let mut c = pool.get().await?;
        diesel::sql_query(
            "SELECT h.id FROM audit_head h LEFT JOIN audit_sent s ON s.sink = $1 AND s.organization_id = h.id \
             WHERE h.seq > coalesce(s.seq, 0) ORDER BY h.id",
        )
        .bind::<st::Text, _>(sink.name())
        .load(&mut c)
        .await?
    };
    let mut sent = 0;
    for org in behind {
        let mut c = pool.get().await?;
        sent += c
            .transaction(async |c| {
                // One instance sends to a place at a time. The lock is the transaction's, so it is let go whatever
                // becomes of this, and how far the place has got is read only once it is held.
                let mine: Flag = diesel::sql_query(
                    "SELECT pg_try_advisory_xact_lock(hashtextextended('sb_audit_out ' || $1, 0)) AS it",
                )
                .bind::<st::Text, _>(sink.name())
                .get_result(c)
                .await?;
                if !mine.it {
                    return Ok(0);
                }
                let taken: Number = diesel::sql_query(
                    "SELECT coalesce((SELECT seq FROM audit_sent WHERE sink = $1 AND organization_id = $2), 0) AS it",
                )
                .bind::<st::Text, _>(sink.name())
                .bind::<st::Uuid, _>(org.id)
                .get_result(c)
                .await?;
                let entries = crate::audit::lines_after(c, org.id, taken.it, BATCH).await?;
                let Some(&(last, _)) = entries.last() else { return Ok(0) };
                let lines: Vec<Value> = entries.into_iter().map(|(_, line)| line).collect();
                sink.deliver(&lines).await.map_err(|e| anyhow::anyhow!(e))?;
                diesel::sql_query(
                    "INSERT INTO audit_sent (sink, organization_id, seq) VALUES ($1, $2, $3) \
                     ON CONFLICT (organization_id, sink) DO UPDATE SET seq = excluded.seq",
                )
                .bind::<st::Text, _>(sink.name())
                .bind::<st::Uuid, _>(org.id)
                .bind::<st::BigInt, _>(last)
                .execute(c)
                .await?;
                Ok::<_, anyhow::Error>(lines.len() as u64)
            })
            .await?;
    }
    Ok(sent)
}

/// How many entries a place has not taken yet.
async fn waiting(pool: &Pool, sink: &Sink) -> anyhow::Result<u64> {
    let mut c = pool.get().await?;
    let n: Number = diesel::sql_query(
        "SELECT coalesce(sum(h.seq - coalesce(s.seq, 0)), 0)::bigint AS it \
         FROM audit_head h LEFT JOIN audit_sent s ON s.sink = $1 AND s.organization_id = h.id",
    )
    .bind::<st::Text, _>(sink.name())
    .get_result(&mut c)
    .await?;
    Ok(n.it.max(0) as u64)
}

/// Delete entries older than `keep` that every one of these places has taken. Gives how many went.
pub async fn prune(pool: &Pool, keep: Duration, sinks: &[&str]) -> anyhow::Result<u64> {
    let mut c = pool.get().await?;
    let gone = c
        .transaction(async |c| {
            // What the database asks of anything that deletes an entry (migrations/0009_audit.sql).
            diesel::sql_query("SET LOCAL sb.audit_prune = 'on'").execute(c).await?;
            diesel::sql_query(
                "DELETE FROM audit a WHERE a.at < now() - make_interval(secs => $1) AND NOT EXISTS ( \
                     SELECT 1 FROM unnest($2::text[]) AS want(sink) \
                     LEFT JOIN audit_sent s ON s.sink = want.sink AND s.organization_id = a.organization_id \
                     WHERE coalesce(s.seq, 0) < a.seq)",
            )
            .bind::<st::Double, _>(keep.as_secs_f64())
            .bind::<st::Array<st::Text>, _>(sinks)
            .execute(c)
            .await
        })
        .await?;
    Ok(gone as u64)
}

/// How often old entries are looked for.
const PRUNE_EVERY: Duration = Duration::from_secs(3600);

/// The longest a place that fails is left alone before it is tried again.
const TRY_AGAIN_WITHIN: Duration = Duration::from_secs(60);

/// Start sending and pruning as `out` says, for as long as the server runs.
pub fn start(app: &Arc<App>, out: Out) {
    let sinks = out.sinks();
    let names: Vec<&'static str> = sinks.iter().map(Sink::name).collect();
    for sink in sinks {
        tracing::info!("the audit log is sent to {}", sink.name());
        let app = app.clone();
        tokio::spawn(async move {
            let counted = app.metrics.audit_out(sink.name());
            let mut wait = out.every;
            loop {
                match pass(&app.pool, &sink).await {
                    Ok(sent) => {
                        counted.sent.fetch_add(sent, Ordering::Relaxed);
                        if wait > out.every {
                            tracing::info!("the audit log is sent to {} again", sink.name());
                        }
                        wait = out.every;
                    }
                    // It is said each time, and less often the longer it lasts.
                    Err(e) => {
                        counted.failed.fetch_add(1, Ordering::Relaxed);
                        wait = (wait * 2).min(TRY_AGAIN_WITHIN);
                        tracing::warn!(
                            "the audit log could not be sent to {}: {e:#}; trying again in {} seconds",
                            sink.name(),
                            wait.as_secs()
                        );
                    }
                }
                if let Ok(n) = waiting(&app.pool, &sink).await {
                    counted.waiting.store(n, Ordering::Relaxed);
                }
                tokio::time::sleep(wait).await;
            }
        });
    }
    if let Some(keep) = out.keep {
        let app = app.clone();
        tokio::spawn(async move {
            loop {
                match prune(&app.pool, keep, &names).await {
                    Ok(0) => {}
                    Ok(gone) => {
                        tracing::info!("pruned {gone} audit entries older than {} days", keep.as_secs() / 86_400)
                    }
                    Err(e) => tracing::warn!("the audit log could not be pruned: {e:#}"),
                }
                tokio::time::sleep(PRUNE_EVERY).await;
            }
        });
    }
}
