//! The usage report: a few rough numbers a server sends to its makers once a day, so that they know which versions
//! are run and roughly how big an installation is. It is off unless whoever runs the server sets `SB_TELEMETRY=on`.
//!
//! What is in a report is `FIELDS`, all of it, and `switchboard telemetry show` prints the one this server would
//! send. There is no name in it, no email, no handle, no message, no address and no path: counts come as ranges
//! (`6-20`), and the installation is told from others by a random id that says nothing of whose it is
//! (migrations/0012_telemetry.sql). `switchboard telemetry forget` drops that id, and the next report is under a
//! new one.
//!
//! One report a day, however many instances share the database: the day is claimed in the database before the post.
//! A report that does not arrive is not sent again, so a machine with no way out makes one try a day and no noise.
//! The post follows no redirect and carries no header that says more than the report does.

use std::sync::Arc;
use std::time::Duration;

use diesel::sql_types as st;
use diesel::{OptionalExtension, QueryableByName};
use diesel_async::RunQueryDsl;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::App;
use crate::db::Pool;

/// Where reports go unless `SB_TELEMETRY_URL` says otherwise.
pub const ADDRESS: &str = "https://telemetry.harbor.town/v1/report";

/// Every field of a report. A test holds a report to exactly these, and docs/telemetry.md says what each is: a field
/// is added in all three places or not at all.
pub const FIELDS: &[&str] = &[
    "schema",
    "install",
    "version",
    "protocol",
    "os",
    "arch",
    "sign_in",
    "audit_out",
    "orgs",
    "people",
    "agents",
    "runners",
    "tasks_week",
];

/// Whether reports are sent, and where.
#[derive(Clone)]
pub struct Usage {
    pub on: bool,
    pub url: reqwest::Url,
    /// How long after it starts a server first looks whether a report is due. Not at once: a server that is
    /// restarting over and over says nothing.
    pub first: Duration,
}

impl Default for Usage {
    fn default() -> Self {
        Self { on: false, url: ADDRESS.parse().expect("the address is one"), first: Duration::from_secs(600) }
    }
}

/// `SB_TELEMETRY_URL`: an address reports are posted to.
pub fn address(s: &str) -> Result<reqwest::Url, String> {
    let url: reqwest::Url = s.trim().parse().map_err(|e| format!("`{s}` is not an address: {e}"))?;
    match url.scheme() {
        "https" | "http" => Ok(url),
        other => Err(format!("`{s}` is {other}, not http or https")),
    }
}

/// What a report says of how this server is set, which is not in the database.
#[derive(Clone, Copy, Default)]
pub struct About {
    /// People sign in through an issuer, not by an invite's code alone.
    pub issuer: bool,
    /// The audit log is sent somewhere.
    pub audit_out: bool,
}

impl About {
    pub fn of(cfg: &crate::Config) -> Self {
        Self { issuer: cfg.oidc.is_some(), audit_out: cfg.audit.stdout || cfg.audit.webhook.is_some() }
    }
}

/// A count as the range it is in. An exact count of people or orgs could single an installation out.
pub fn rough(n: i64) -> &'static str {
    match n {
        ..=0 => "0",
        1 => "1",
        2..=5 => "2-5",
        6..=20 => "6-20",
        21..=100 => "21-100",
        101..=1000 => "101-1000",
        _ => "1001+",
    }
}

#[derive(QueryableByName)]
struct Id {
    #[diesel(sql_type = st::Uuid)]
    id: Uuid,
}

#[derive(QueryableByName)]
struct Counts {
    #[diesel(sql_type = st::BigInt)]
    orgs: i64,
    #[diesel(sql_type = st::BigInt)]
    people: i64,
    #[diesel(sql_type = st::BigInt)]
    agents: i64,
    #[diesel(sql_type = st::BigInt)]
    runners: i64,
    #[diesel(sql_type = st::BigInt)]
    tasks_week: i64,
}

/// This installation's id in its reports, made if there is none yet.
pub async fn install(pool: &Pool) -> anyhow::Result<Uuid> {
    let mut c = pool.get().await?;
    // One statement, so that there is always a row to read: the update changes nothing and gives the id back.
    let it: Id = diesel::sql_query(
        "INSERT INTO telemetry DEFAULT VALUES ON CONFLICT (single) DO UPDATE SET single = true RETURNING id",
    )
    .get_result(&mut c)
    .await?;
    Ok(it.id)
}

/// Drop this installation's id for a new one. Gives whether there was one.
///
/// When a report was last sent is kept: were it dropped too, the next would go the same day, from the same
/// address and with the same counts, and whoever took both could tell that the new id is the old one's.
pub async fn forget(pool: &Pool) -> anyhow::Result<bool> {
    let mut c = pool.get().await?;
    Ok(diesel::sql_query("UPDATE telemetry SET id = gen_random_uuid()").execute(&mut c).await? > 0)
}

/// The report this server would send now.
pub async fn report(pool: &Pool, about: About) -> anyhow::Result<Value> {
    let install = install(pool).await?;
    report_under(pool, about, install).await
}

/// Where reports go, as it is shown to people: without a name, a password or a query, which may hold a key.
pub fn place(url: &reqwest::Url) -> String {
    let mut shown = url.clone();
    let _ = shown.set_username("");
    let _ = shown.set_password(None);
    shown.set_query(None);
    shown.set_fragment(None);
    shown.into()
}

/// The report under this id.
async fn report_under(pool: &Pool, about: About, install: Uuid) -> anyhow::Result<Value> {
    let mut c = pool.get().await?;
    let n: Counts = diesel::sql_query(
        "SELECT (SELECT count(*) FROM organization) AS orgs, \
                (SELECT count(*) FROM actor WHERE kind = 'person' AND removed_at IS NULL) AS people, \
                (SELECT count(*) FROM actor WHERE kind = 'agent' AND removed_at IS NULL) AS agents, \
                (SELECT count(*) FROM runner WHERE deleted_at IS NULL) AS runners, \
                (SELECT count(*) FROM task WHERE created_at > now() - interval '7 days') AS tasks_week",
    )
    .get_result(&mut c)
    .await?;
    Ok(json!({
        "schema": 1,
        "install": install,
        "version": harbor_sdk::VERSION,
        "protocol": harbor_sdk::PROTOCOL,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "sign_in": if about.issuer { "issuer" } else { "invite" },
        "audit_out": about.audit_out,
        "orgs": rough(n.orgs),
        "people": rough(n.people),
        "agents": rough(n.agents),
        "runners": rough(n.runners),
        "tasks_week": rough(n.tasks_week),
    }))
}

/// A report is due when none was sent in this long: a little under a day, so that it does not drift later each day.
const DUE_AFTER_HOURS: i32 = 23;

/// How long the place reports go to is given to answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(15);

/// The client reports are posted with. A redirect is not followed: the report goes where it was said to go.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(ANSWER_WITHIN)
        .build()
        .expect("a client with no settings of its own is always made")
}

/// Send today's report to `url`, if none has been sent today. Gives whether one was sent.
///
/// The day is claimed first, in one statement, so of the instances that look at once only one sends. A post that
/// fails leaves the day claimed.
pub async fn pass(pool: &Pool, url: &reqwest::Url, about: About, http: &reqwest::Client) -> anyhow::Result<bool> {
    install(pool).await?;
    // The id is read as the day is claimed, so the report goes under the id the claim was made for, whatever
    // is forgotten in between.
    let claimed: Option<Id> = {
        let mut c = pool.get().await?;
        diesel::sql_query(
            "UPDATE telemetry SET sent_at = now() \
             WHERE sent_at IS NULL OR sent_at < now() - make_interval(hours => $1) RETURNING id",
        )
        .bind::<st::Integer, _>(DUE_AFTER_HOURS)
        .get_result(&mut c)
        .await
        .optional()?
    };
    let Some(claimed) = claimed else {
        return Ok(false);
    };
    let report = report_under(pool, about, claimed.id).await?;
    let answer = http.post(url.clone()).json(&report).send().await?;
    anyhow::ensure!(answer.status().is_success(), "it answered {}", answer.status().as_u16());
    Ok(true)
}

/// How often a running server looks whether a report is due.
const LOOK_EVERY: Duration = Duration::from_secs(3600);

/// Send a report a day as `usage` says, for as long as the server runs. Does nothing when it is off.
pub fn start(app: &Arc<App>, usage: Usage, about: About) {
    if !usage.on {
        tracing::info!("usage reports are off (SB_TELEMETRY)");
        return;
    }
    tracing::info!(
        "usage reports are on: one a day goes to {}; `switchboard telemetry show` prints it",
        usage.url.host_str().unwrap_or("its address")
    );
    let app = app.clone();
    tokio::spawn(async move {
        let http = client();
        tokio::time::sleep(usage.first).await;
        loop {
            match pass(&app.pool, &usage.url, about, &http).await {
                Ok(true) => tracing::info!("today's usage report was sent"),
                Ok(false) => {}
                // Not a warning: nothing of the server's own work depends on it.
                Err(e) => tracing::info!("today's usage report was not sent: {e:#}"),
            }
            tokio::time::sleep(LOOK_EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_count_is_said_as_its_range() {
        let said: Vec<&str> = [-1, 0, 1, 2, 5, 6, 20, 21, 100, 101, 1000, 1001, i64::MAX].map(rough).into();
        assert_eq!(
            said,
            ["0", "0", "1", "2-5", "2-5", "6-20", "6-20", "21-100", "21-100", "101-1000", "101-1000", "1001+", "1001+"]
        );
    }

    #[test]
    fn reports_are_off_unless_turned_on_and_go_to_one_address() {
        let usage = Usage::default();
        assert!(!usage.on);
        assert_eq!(usage.url.as_str(), ADDRESS);
        assert!(address("ftp://example.com/in").is_err());
        assert!(address("not an address").is_err());
        assert_eq!(address(" https://example.com/in ").unwrap().as_str(), "https://example.com/in");
    }

    #[test]
    fn the_address_is_shown_without_what_may_be_a_secret() {
        let url = address("https://someone:secret@collector.example:8443/in?key=abc#x").unwrap();
        assert_eq!(place(&url), "https://collector.example:8443/in");
        assert_eq!(place(&address(ADDRESS).unwrap()), ADDRESS);
    }
}
