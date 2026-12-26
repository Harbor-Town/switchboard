//! The usage report (src/telemetry.rs): nothing is sent unless it was turned on, what is sent is the listed fields
//! and names nobody, and it is sent once a day however many instances there are.

use std::collections::BTreeSet;
use std::time::Duration;

use diesel_async::RunQueryDsl;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::telemetry::{About, FIELDS, Usage, client, forget, install, pass, report};
use switchboard::testing::{Org, PATIENCE, TestServer};
use tokio::sync::mpsc;

/// Where reports go, as the makers' service would be: each one it took, and the headers it came with.
struct Makers {
    url: reqwest::Url,
    reports: mpsc::UnboundedReceiver<(axum::http::HeaderMap, Value)>,
}

impl Makers {
    async fn open() -> Self {
        let (tx, reports) = mpsc::unbounded_channel();
        let take = async move |headers: axum::http::HeaderMap, axum::Json(report): axum::Json<Value>| {
            let _ = tx.send((headers, report));
            axum::http::StatusCode::NO_CONTENT
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .route("/v1/report", axum::routing::post(take))
            .route("/moved", axum::routing::post(async || axum::response::Redirect::to("/v1/report")));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url: format!("http://{at}/v1/report").parse().unwrap(), reports }
    }

    fn moved(&self) -> reqwest::Url {
        self.url.join("/moved").unwrap()
    }

    async fn next(&mut self) -> (axum::http::HeaderMap, Value) {
        tokio::time::timeout(PATIENCE, self.reports.recv()).await.expect("a report arrives").unwrap()
    }
}

async fn says_it_reports(server: &TestServer) -> Value {
    let said: Value = reqwest::get(format!("{}/v1/version", server.url())).await.unwrap().json().await.unwrap();
    said["telemetry"].clone()
}

/// Make it as if the last report was sent this long ago.
async fn last_sent(server: &TestServer, ago: &str) {
    let mut c = server.pool().get().await.unwrap();
    diesel::sql_query(format!("UPDATE telemetry SET sent_at = now() - interval '{ago}'"))
        .execute(&mut c)
        .await
        .unwrap();
}

async fn ids_kept(server: &TestServer) -> usize {
    let mut c = server.pool().get().await.unwrap();
    diesel::sql_query("SELECT id FROM telemetry").execute(&mut c).await.unwrap()
}

#[tokio::test]
async fn a_server_nobody_turned_it_on_for_says_so_and_has_no_id() {
    assert!(!Usage::default().on);
    let server = TestServer::start().await;
    assert_eq!(says_it_reports(&server).await, false);
    assert_eq!(ids_kept(&server).await, 0, "an id is made only when a report is shown or sent");
}

#[tokio::test]
async fn a_server_it_is_on_for_sends_the_listed_fields_and_nothing_with_them() {
    let mut makers = Makers::open().await;
    let server = TestServer::reporting_usage(Usage { on: true, url: makers.url.clone(), first: Duration::ZERO }).await;
    assert_eq!(says_it_reports(&server).await, true);

    let (headers, sent) = makers.next().await;
    let fields: BTreeSet<&str> = sent.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(fields, FIELDS.iter().copied().collect::<BTreeSet<_>>());
    assert_eq!(sent["schema"], 1);
    assert_eq!(sent["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(sent["install"], install(&server.pool()).await.unwrap().to_string());
    // What comes with a post says no more than the post: nothing that names the sender or is kept between posts.
    let came_with: BTreeSet<&str> = headers.keys().map(|k| k.as_str()).collect();
    assert_eq!(came_with, BTreeSet::from(["accept", "content-length", "content-type", "host"]));

    // A second look the same day sends nothing, and the day after sends one under the same id.
    let http = client();
    assert!(!pass(&server.pool(), &makers.url, About::default(), &http).await.unwrap());
    last_sent(&server, "22 hours").await;
    assert!(!pass(&server.pool(), &makers.url, About::default(), &http).await.unwrap());
    last_sent(&server, "24 hours").await;
    assert!(pass(&server.pool(), &makers.url, About::default(), &http).await.unwrap());
    let (_, next) = makers.next().await;
    assert_eq!(next["install"], sent["install"]);
    assert!(makers.reports.try_recv().is_err(), "two reports were due and two were sent");
}

#[tokio::test]
async fn a_report_counts_roughly_and_names_nobody() {
    let org = Org::new().await;
    org.person("bob").await;
    for n in 0..5 {
        org.person(&format!("carol{n}")).await;
    }
    let pool = org.server.pool();
    let said = report(&pool, About::default()).await.unwrap();
    assert_eq!(
        (&said["orgs"], &said["people"], &said["runners"], &said["agents"], &said["tasks_week"]),
        (&"1".into(), &"6-20".into(), &"1".into(), &"0".into(), &"0".into())
    );
    assert_eq!((&said["sign_in"], &said["audit_out"]), (&"invite".into(), &false.into()));
    let with_issuer = report(&pool, About { issuer: true, audit_out: true }).await.unwrap();
    assert_eq!((&with_issuer["sign_in"], &with_issuer["audit_out"]), (&"issuer".into(), &true.into()));

    let text = said.to_string();
    for theirs in ["acme", "bob", "carol", org.id.as_str(), org.me_id.as_str(), "127.0.0.1", "@"] {
        assert!(!text.contains(theirs), "`{theirs}` is in the report: {text}");
    }
}

#[tokio::test]
async fn a_removed_person_is_not_counted() {
    let org = Org::new().await;
    let (_, bob) = org.person("bob").await;
    let pool = org.server.pool();
    assert_eq!(report(&pool, About::default()).await.unwrap()["people"], "2-5");
    org.me.post(&format!("/v1/people/{bob}/remove"), json!({})).await.ok();
    assert_eq!(report(&pool, About::default()).await.unwrap()["people"], "1");
}

#[tokio::test]
async fn forgetting_the_id_sends_no_second_report_that_day() {
    let mut makers = Makers::open().await;
    let server = TestServer::start().await;
    let (pool, http) = (server.pool(), client());
    assert!(pass(&pool, &makers.url, About::default(), &http).await.unwrap());
    let (_, first) = makers.next().await;

    // A second report the same day would say that the new id is the old one's.
    assert!(forget(&pool).await.unwrap());
    assert!(!pass(&pool, &makers.url, About::default(), &http).await.unwrap());
    assert!(makers.reports.try_recv().is_err());

    last_sent(&server, "24 hours").await;
    assert!(pass(&pool, &makers.url, About::default(), &http).await.unwrap());
    let (_, next) = makers.next().await;
    assert_ne!(next["install"], first["install"]);
}

#[tokio::test]
async fn instances_that_look_at_once_send_one_report() {
    let mut makers = Makers::open().await;
    let server = TestServer::start().await;
    let (pool, http) = (server.pool(), client());
    let look = || pass(&pool, &makers.url, About::default(), &http);
    let sent = tokio::join!(look(), look(), look(), look());
    let sent = [sent.0.unwrap(), sent.1.unwrap(), sent.2.unwrap(), sent.3.unwrap()];
    assert_eq!(sent.iter().filter(|sent| **sent).count(), 1, "{sent:?}");
    makers.next().await;
    assert!(makers.reports.try_recv().is_err());
}

#[tokio::test]
async fn a_report_goes_where_it_was_sent_or_nowhere() {
    let mut makers = Makers::open().await;
    let server = TestServer::start().await;
    let (pool, http) = (server.pool(), client());
    let refused = pass(&pool, &makers.moved(), About::default(), &http).await.unwrap_err();
    assert_eq!(refused.to_string(), "it answered 303");
    // It is not tried again that day, there or at the right address.
    assert!(!pass(&pool, &makers.url, About::default(), &http).await.unwrap());
    assert!(makers.reports.try_recv().is_err());
}

#[tokio::test]
async fn forgetting_the_id_gives_the_next_report_another() {
    let server = TestServer::start().await;
    let pool = server.pool();
    assert!(!forget(&pool).await.unwrap(), "there was none yet");
    let first = install(&pool).await.unwrap();
    assert_eq!(install(&pool).await.unwrap(), first, "it stays the same from report to report");
    assert_eq!(first.get_version_num(), 4, "random: an id made from the time would say when");
    assert!(forget(&pool).await.unwrap());
    let second = install(&pool).await.unwrap();
    assert_ne!(second, first);
    assert_eq!(second.get_version_num(), 4);
}

/// Run `switchboard` with these arguments and settings on this database. Gives whether it succeeded, and what it printed.
async fn switchboard_command(database: &str, args: &[&str], settings: &[(&str, &str)]) -> (bool, String) {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_switchboard"))
        .args(args)
        .env("DATABASE_URL", database)
        .envs(settings.iter().copied())
        .output()
        .await
        .expect("switchboard runs");
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[tokio::test]
async fn whoever_runs_the_server_can_read_the_report_and_drop_its_id() {
    let org = Org::new().await;
    let database = org.server.database_url();

    let (ok, shown) = switchboard_command(database, &["telemetry", "show"], &[]).await;
    assert!(ok, "{shown}");
    let (said, json) = shown.split_once('\n').unwrap();
    assert_eq!(said, "Not sent: usage reports are off (SB_TELEMETRY). Were they on, this would be all of it:");
    let report: Value = serde_json::from_str(json).expect("the rest is the report");
    let fields: BTreeSet<&str> = report.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(fields, FIELDS.iter().copied().collect::<BTreeSet<_>>());
    assert_eq!(report["orgs"], "1");

    let on = [("SB_TELEMETRY", "on"), ("SB_TELEMETRY_URL", "https://reports.example/in")];
    let (ok, shown) = switchboard_command(database, &["telemetry", "show"], &on).await;
    assert!(ok, "{shown}");
    assert!(shown.starts_with("Sent once a day to https://reports.example/in, and this is all of it:\n"), "{shown}");
    let again: Value = serde_json::from_str(shown.split_once('\n').unwrap().1).unwrap();
    assert_eq!(again, report, "showing it sends nothing and changes nothing");

    let (ok, said) = switchboard_command(database, &["telemetry", "forget"], &[]).await;
    assert!(ok && said.contains("the id is dropped"), "{said}");

    let (ok, refused) = switchboard_command(database, &["telemetry", "show"], &[("SB_TELEMETRY", "yes")]).await;
    assert!(!ok && refused.contains("SB_TELEMETRY: `yes` is neither `on` nor `off`"), "{refused}");
    let (ok, refused) =
        switchboard_command(database, &["telemetry", "show"], &[("SB_TELEMETRY_URL", "ftp://x.example")]).await;
    assert!(!ok && refused.contains("SB_TELEMETRY_URL: `ftp://x.example` is ftp, not http or https"), "{refused}");
}
