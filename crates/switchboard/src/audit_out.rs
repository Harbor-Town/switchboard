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
//! With several instances on one database, one of them sends to a place at a time.
//!
//! An address is a place of its own: one that is changed is another place, which has taken nothing, and is sent
//! the whole log that is kept.
//!
//! `SB_AUDIT_KEEP` prunes entries older than it says, and never one that a place set here has not taken.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use diesel::QueryableByName;
use diesel::sql_types as st;
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use serde_json::Value;
use sha2::{Digest, Sha256};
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
        // An address that sends the post elsewhere has not taken it: followed, a POST becomes a GET with nothing in
        // it, whose answer says nothing of the entries, and the key would go wherever it pointed.
        let http = || {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("a client with no settings of its own is always made")
        };
        let webhook = self.webhook.clone().map(|to| Sink::Webhook(Box::new(to), http()));
        stdout.into_iter().chain(webhook).collect()
    }
}

/// An address entries are posted to.
#[derive(Clone)]
pub struct Webhook {
    url: reqwest::Url,
    headers: reqwest::header::HeaderMap,
    /// What its rows in `audit_sent` are under: `webhook_` and letters that are the address's alone.
    key: String,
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
        // Letters only, as the table asks of a place's name.
        let letters: String = Sha256::digest(url.as_str())
            .iter()
            .take(8)
            .flat_map(|b| [b >> 4, b & 15])
            .map(|n| (b'a' + n) as char)
            .collect();
        Ok(Self { url, headers: map, key: format!("webhook_{letters}") })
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
    Webhook(Box<Webhook>, reqwest::Client),
}

/// The most entries of one org sent at once.
const BATCH: i64 = 200;

/// How long an address is given to answer a post.
const ANSWER_WITHIN: Duration = Duration::from_secs(15);

impl Sink {
    /// What its metrics and the server's log call it.
    pub fn name(&self) -> &'static str {
        match self {
            Sink::Stdout => "stdout",
            Sink::Webhook(..) => "webhook",
        }
    }

    /// What its rows in `audit_sent` are under. Another address is another place, with nothing taken yet.
    pub fn key(&self) -> &str {
        match self {
            Sink::Stdout => "stdout",
            Sink::Webhook(to, _) => &to.key,
        }
    }

    /// Hand these over. Ok only once the place has them.
    async fn deliver(&self, lines: &[Value]) -> Result<(), Refused> {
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
                out.write_all(text.as_bytes()).and_then(|()| out.flush()).map_err(|e| Refused::Away(e.to_string()))
            }
            Sink::Webhook(to, http) => {
                let post = http.post(to.url.clone()).headers(to.headers.clone()).timeout(ANSWER_WITHIN).json(&lines);
                // The address may hold a key, so an error never repeats it.
                let answer = post.send().await.map_err(|e| Refused::Away(e.without_url().to_string()))?;
                match answer.status() {
                    status if status.is_success() => Ok(()),
                    status if status.is_client_error() => Err(Refused::These(status.as_u16())),
                    status => Err(Refused::Away(format!("it answered {}", status.as_u16()))),
                }
            }
        }
    }
}

#[derive(QueryableByName)]
struct Behind {
    #[diesel(sql_type = st::Uuid)]
    id: Uuid,
    #[diesel(sql_type = st::BigInt)]
    head: i64,
    #[diesel(sql_type = st::BigInt)]
    taken: i64,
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

/// Why a place did not take what it was handed.
enum Refused {
    /// It said no to these entries (a 4xx): another org's may still be taken.
    These(u16),
    /// It did not answer, or is not well: nothing more is tried on this pass.
    Away(String),
}

/// What a pass did.
pub struct Passed {
    /// How many entries the place took.
    pub sent: u64,
    /// Why some were not taken, if any were not: the first reason met.
    pub failed: Option<anyhow::Error>,
    /// Why the pass could not go on, if it was the database and not the place: the log could not be read, or how
    /// far the place has got could not be kept.
    pub database: Option<anyhow::Error>,
}

/// Why a pass ended early.
enum Stopped {
    Database(anyhow::Error),
    /// The place did not answer, or is not well.
    Away(String),
}

impl From<diesel::result::Error> for Stopped {
    fn from(e: diesel::result::Error) -> Self {
        Stopped::Database(e.into())
    }
}

/// Send one place everything it has not taken, at most a batch for each org. Gives how many entries it took, or
/// why some were not: what was handed over before that stays taken.
pub async fn pass(pool: &Pool, sink: &Sink) -> anyhow::Result<u64> {
    let passed = send(pool, sink).await;
    passed.database.or(passed.failed).map_or(Ok(passed.sent), Err)
}

/// As `pass`, with what was taken said beside what was not.
pub async fn send(pool: &Pool, sink: &Sink) -> Passed {
    let mut passed = Passed { sent: 0, failed: None, database: None };
    let mut c = match pool.get().await {
        Ok(c) => c,
        Err(e) => return Passed { database: Some(e.into()), ..passed },
    };
    // One instance sends to a place at a time. The lock is the connection's and not a transaction's, so that no
    // transaction is open while the place is waited for: a database that ends idle transactions would end that one
    // and the entries would be posted again for ever. It is let go below whatever came of the sending, and by
    // Postgres if the connection is lost.
    let lock = "hashtextextended('sb_audit_out ' || $1, 0)";
    let mine = diesel::sql_query(format!("SELECT pg_try_advisory_lock({lock}) AS it"))
        .bind::<st::Text, _>(sink.key())
        .get_result::<Flag>(&mut c)
        .await;
    match mine {
        Ok(Flag { it: true }) => {}
        Ok(Flag { it: false }) => return passed,
        Err(e) => return Passed { database: Some(e.into()), ..passed },
    }
    match send_locked(&mut c, sink, &mut passed).await {
        Ok(()) => {}
        Err(Stopped::Database(e)) => passed.database = Some(e),
        Err(Stopped::Away(why)) => {
            passed.failed.get_or_insert_with(|| anyhow::anyhow!(why));
        }
    }
    let unlocked = diesel::sql_query(format!("SELECT pg_advisory_unlock({lock}) AS it"))
        .bind::<st::Text, _>(sink.key())
        .execute(&mut c)
        .await;
    if let Err(e) = unlocked {
        passed.database.get_or_insert(e.into());
    }
    passed
}

/// The sending itself, by the one instance that holds the place's lock. An error ends the pass.
async fn send_locked(c: &mut AsyncPgConnection, sink: &Sink, passed: &mut Passed) -> Result<(), Stopped> {
    // How far the place has got is read only once the lock is held. Every entry up to an org's `head` was committed
    // before this was read, as an org's entries commit in order.
    let behind: Vec<Behind> = diesel::sql_query(
        "SELECT h.id, h.seq AS head, coalesce(s.seq, 0) AS taken \
         FROM audit_head h LEFT JOIN audit_sent s ON s.sink = $1 AND s.organization_id = h.id \
         WHERE h.seq > coalesce(s.seq, 0) ORDER BY h.id",
    )
    .bind::<st::Text, _>(sink.key())
    .load(c)
    .await?;
    for org in behind {
        let entries = crate::audit::lines_after(c, org.id, org.taken, BATCH).await?;
        let lines: Vec<Value> = entries.iter().map(|(_, line)| line.clone()).collect();
        // With none left of those it has not taken, they were pruned, and there is nothing to wait for.
        let upto = entries.last().map_or(org.head, |&(seq, _)| seq);
        if !lines.is_empty() {
            match sink.deliver(&lines).await {
                Ok(()) => passed.sent += lines.len() as u64,
                Err(Refused::These(status)) => {
                    passed.failed.get_or_insert_with(|| {
                        anyhow::anyhow!("it answered {status} to the entries after {} of org {}", org.taken, org.id)
                    });
                    continue;
                }
                Err(Refused::Away(why)) => return Err(Stopped::Away(why)),
            }
        }
        diesel::sql_query(
            "INSERT INTO audit_sent (sink, organization_id, seq) VALUES ($1, $2, $3) \
             ON CONFLICT (organization_id, sink) DO UPDATE SET seq = excluded.seq",
        )
        .bind::<st::Text, _>(sink.key())
        .bind::<st::Uuid, _>(org.id)
        .bind::<st::BigInt, _>(upto)
        .execute(c)
        .await?;
    }
    Ok(())
}

/// How many entries a place has not taken yet.
async fn waiting(pool: &Pool, sink: &Sink) -> anyhow::Result<u64> {
    let mut c = pool.get().await?;
    let n: Number = diesel::sql_query(
        "SELECT coalesce(sum(h.seq - coalesce(s.seq, 0)), 0)::bigint AS it \
         FROM audit_head h LEFT JOIN audit_sent s ON s.sink = $1 AND s.organization_id = h.id",
    )
    .bind::<st::Text, _>(sink.key())
    .get_result(&mut c)
    .await?;
    Ok(n.it.max(0) as u64)
}

/// Delete entries older than `keep` that every one of these places (by `Sink::key`) has taken. Gives how many went.
pub async fn prune(pool: &Pool, keep: Duration, sinks: &[String]) -> anyhow::Result<u64> {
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
    let keys: Vec<String> = sinks.iter().map(|sink| sink.key().to_owned()).collect();
    for sink in sinks {
        tracing::info!("the audit log is sent to {}", sink.name());
        let app = app.clone();
        tokio::spawn(async move {
            let counted = app.metrics.audit_out(sink.name());
            let mut wait = out.every;
            loop {
                let passed = send(&app.pool, &sink).await;
                counted.sent.fetch_add(passed.sent, Ordering::Relaxed);
                // A place that fails is tried again after as long as a pass waits, and then less and less often.
                let mut pause = wait;
                match (passed.failed, passed.database) {
                    (None, None) => {
                        if wait > out.every {
                            tracing::info!("the audit log is sent to {} again", sink.name());
                        }
                        wait = out.every;
                        pause = wait;
                    }
                    // It is said each time, and less often the longer it lasts.
                    (Some(e), database) => {
                        counted.failed.fetch_add(1, Ordering::Relaxed);
                        wait = (wait * 2).min(TRY_AGAIN_WITHIN);
                        tracing::warn!(
                            "the audit log could not be sent to {}: {e:#}; trying again in {} seconds",
                            sink.name(),
                            pause.as_secs()
                        );
                        if let Some(e) = database {
                            tracing::warn!("the audit log could not be read for {}: {e:#}", sink.name());
                        }
                    }
                    // The database, not the place: waited out the same way, and not counted against the place.
                    (None, Some(e)) => {
                        wait = (wait * 2).min(TRY_AGAIN_WITHIN);
                        tracing::warn!(
                            "the audit log could not be read for {}: {e:#}; trying again in {} seconds",
                            sink.name(),
                            pause.as_secs()
                        );
                    }
                }
                if let Ok(n) = waiting(&app.pool, &sink).await {
                    counted.waiting.store(n, Ordering::Relaxed);
                }
                tokio::time::sleep(pause).await;
            }
        });
    }
    if let Some(keep) = out.keep {
        let app = app.clone();
        tokio::spawn(async move {
            loop {
                match prune(&app.pool, keep, &keys).await {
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
