//! The audit log sent out of the server (src/audit_out.rs): every entry reaches the place it is sent to, in its
//! org's order, and one that was not taken is sent again.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use diesel_async::{RunQueryDsl, SimpleAsyncConnection};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::audit_out::{Out, Sink, Webhook, pass, prune, send};
use switchboard::testing::{Org, PATIENCE, TestServer};
use tokio::sync::{Notify, mpsc};

/// A place the log is posted to, as a company's collector would be.
struct Place {
    url: String,
    /// Each post it took: the key it came with and the entries in it.
    posts: mpsc::UnboundedReceiver<(String, Vec<Value>)>,
    /// How many posts it refuses before it takes one.
    refuse: Arc<AtomicUsize>,
    /// Posts that have arrived, taken or not.
    arrived: Arc<Notify>,
    /// While held, a post that arrived is not answered.
    hold: Arc<tokio::sync::Mutex<()>>,
    /// While set, a post with the server's own entries in it is told they are not wanted.
    no_to_the_servers_own: Arc<AtomicBool>,
}

impl Place {
    async fn open() -> Self {
        let (tx, posts) = mpsc::unbounded_channel();
        let (refuse, arrived) = (Arc::new(AtomicUsize::new(0)), Arc::new(Notify::new()));
        let hold = Arc::new(tokio::sync::Mutex::new(()));
        let (refusing, arriving, holding) = (refuse.clone(), arrived.clone(), hold.clone());
        let no_to_the_servers_own = Arc::new(AtomicBool::new(false));
        let picky = no_to_the_servers_own.clone();
        let take = async move |headers: axum::http::HeaderMap, axum::Json(entries): axum::Json<Vec<Value>>| {
            arriving.notify_one();
            let _held = holding.lock().await;
            if refusing.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
                return axum::http::StatusCode::SERVICE_UNAVAILABLE;
            }
            if picky.load(Ordering::SeqCst) && entries.iter().any(|line| line["audit"]["org"].is_null()) {
                return axum::http::StatusCode::UNPROCESSABLE_ENTITY;
            }
            let key = headers.get("x-key").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
            let _ = tx.send((key, entries));
            axum::http::StatusCode::ACCEPTED
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/in", listener.local_addr().unwrap());
        // An address that has moved, as one does to a sign-in page: what it points at answers anyone.
        let app = axum::Router::new()
            .route("/in", axum::routing::post(take))
            .route("/moved", axum::routing::post(async || axum::response::Redirect::to("/elsewhere")))
            .route("/elsewhere", axum::routing::get(async || "sign in"));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, posts, refuse, arrived, hold, no_to_the_servers_own }
    }

    fn sink(&self) -> Sink {
        self.sink_at(&self.url)
    }

    fn sink_at(&self, url: &str) -> Sink {
        let webhook = Webhook::parse(url, Some("X-Key: s3cret\nX-Other: 1")).unwrap();
        Out { webhook: Some(webhook), ..Out::default() }.sinks().remove(0)
    }

    async fn post(&mut self) -> (String, Vec<Value>) {
        tokio::time::timeout(PATIENCE, self.posts.recv()).await.expect("a post arrives").unwrap()
    }

    /// Everything it has taken so far and not been asked for.
    fn taken(&mut self) -> Vec<Value> {
        std::iter::from_fn(|| self.posts.try_recv().ok()).flat_map(|(_, entries)| entries).collect()
    }
}

/// An entry's org, number and action, as a line that was sent says them.
fn said(line: &Value) -> (Value, i64, String) {
    let entry = &line["audit"];
    (entry["org"].clone(), entry["seq"].as_i64().unwrap(), entry["action"].as_str().unwrap().to_owned())
}

/// What the org's log holds, as its admin reads it.
async fn log_of(org: &Org) -> Vec<(Value, i64, String)> {
    let page = org.me.get("/v1/audit?after=0&limit=1000").await.ok();
    let entries = page["entries"].as_array().unwrap().iter();
    entries.map(|e| (json!(org.id), e["seq"].as_i64().unwrap(), e["action"].as_str().unwrap().to_owned())).collect()
}

#[tokio::test]
async fn a_running_server_posts_every_entry_in_its_orgs_order() {
    let mut place = Place::open().await;
    let webhook = Webhook::parse(&place.url, Some("X-Key: s3cret")).unwrap();
    let out = Out { webhook: Some(webhook), every: Duration::from_millis(20), ..Out::default() };
    let server = TestServer::sending_audit(out).await;
    let org = server.org("acme").await;
    let (_bob, bob) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob}/role"), json!({"role": "member"})).await.ok();
    org.me.post(&format!("/v1/people/{bob}/remove"), json!({})).await.ok();

    let wanted = log_of(&org).await;
    assert!(wanted.len() >= 3, "{wanted:?}");
    let mut got = Vec::new();
    while got.len() < wanted.len() {
        let (key, entries) = place.post().await;
        assert_eq!(key, "s3cret");
        for line in entries {
            assert_eq!(
                (&line["target"], &line["level"], &line["service"]),
                (&json!("audit"), &json!("INFO"), &json!("switchboard"))
            );
            assert_eq!(line["message"], line["audit"]["action"]);
            assert!(line["timestamp"].is_string() && line["audit"]["id"].is_string(), "{line}");
            // The server's own entries, such as the org being made, come too, under no org.
            if line["audit"]["org"] == json!(org.id) {
                got.push(said(&line));
            }
        }
    }
    assert_eq!(got, wanted);
    assert!(server.metrics().await.contains("sb_audit_out_waiting{to=\"webhook\"}"));
}

#[tokio::test]
async fn a_place_that_refused_is_sent_it_all_again_and_nothing_twice_after() {
    let mut place = Place::open().await;
    let org = Org::new().await;
    org.person("bob").await;
    let (pool, sink) = (org.server.pool(), place.sink());
    let wanted = log_of(&org).await;

    place.refuse.store(1, Ordering::SeqCst);
    let refused = pass(&pool, &sink).await.unwrap_err();
    assert!(format!("{refused:#}").contains("it answered 503"), "{refused:#}");
    assert!(!format!("{refused:#}").contains("s3cret"));
    assert!(place.taken().is_empty());

    let sent = pass(&pool, &sink).await.unwrap();
    let taken = place.taken();
    assert_eq!(sent as usize, taken.len());
    let ours: Vec<_> = taken.iter().map(said).filter(|(org_id, ..)| *org_id == json!(org.id)).collect();
    assert_eq!(ours, wanted);

    // It has them, so nothing is sent until there is something new, and then only that.
    assert_eq!(pass(&pool, &sink).await.unwrap(), 0);
    assert!(place.taken().is_empty());
    org.person("cy").await;
    assert_eq!(pass(&pool, &sink).await.unwrap() as usize, log_of(&org).await.len() - wanted.len());
    let new: Vec<_> = place.taken().iter().map(said).collect();
    assert_eq!(new, log_of(&org).await[wanted.len()..]);
}

#[tokio::test]
async fn two_instances_do_not_send_the_same_entries_at_once() {
    let mut place = Place::open().await;
    let org = Org::new().await;
    let (pool, sink, other) = (org.server.pool(), place.sink(), place.sink());

    // One instance's post is in the place's hands and not yet answered.
    let held = place.hold.clone().lock_owned().await;
    let first = tokio::spawn({
        let pool = pool.clone();
        async move { pass(&pool, &sink).await.unwrap() }
    });
    tokio::time::timeout(PATIENCE, place.arrived.notified()).await.expect("the first post arrives");
    // Another, meanwhile, leaves them to it.
    assert_eq!(pass(&pool, &other).await.unwrap(), 0);
    drop(held);
    let sent = tokio::time::timeout(PATIENCE, first).await.unwrap().unwrap();
    let taken = place.taken();
    assert!(sent > 0 && sent as usize == taken.len(), "{sent} sent, {} taken", taken.len());
    let mut ids: Vec<&str> = taken.iter().map(|line| line["audit"]["id"].as_str().unwrap()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), taken.len());
}

#[tokio::test]
async fn an_address_that_points_elsewhere_has_taken_nothing() {
    let mut place = Place::open().await;
    let org = Org::new().await;
    let pool = org.server.pool();
    let moved = place.sink_at(&place.url.replace("/in", "/moved"));
    let refused = pass(&pool, &moved).await.unwrap_err();
    assert!(format!("{refused:#}").contains("it answered 303"), "{refused:#}");
    // Nothing was taken as sent: asked again, it is all still to send.
    pass(&pool, &moved).await.unwrap_err();
    assert!(place.taken().is_empty());
}

#[tokio::test]
async fn another_address_is_sent_the_whole_log() {
    let mut place = Place::open().await;
    let org = Org::new().await;
    org.person("bob").await;
    let pool = org.server.pool();
    let first = place.sink();
    let all = pass(&pool, &first).await.unwrap();
    assert!(all > 0 && place.taken().len() as u64 == all);

    // The same place under another address has none of it, as far as the server knows.
    let second = place.sink_at(&format!("{}?source=harbor", place.url));
    assert_ne!(first.key(), second.key());
    assert_eq!(pass(&pool, &second).await.unwrap(), all);
    assert_eq!(place.taken().len() as u64, all);
    // And the first is where it was.
    assert_eq!(pass(&pool, &place.sink()).await.unwrap(), 0);
}

#[tokio::test]
async fn entries_a_place_says_no_to_do_not_keep_another_orgs_back() {
    let mut place = Place::open().await;
    let org = Org::new().await;
    org.person("bob").await;
    let (pool, sink) = (org.server.pool(), place.sink());
    let wanted = log_of(&org).await;

    // The server's own entries are sent first, and are told no. The org's are sent all the same, and counted.
    place.no_to_the_servers_own.store(true, Ordering::SeqCst);
    let passed = send(&pool, &sink).await;
    let why = format!("{:#}", passed.failed.expect("some were not taken"));
    assert!(why.contains("it answered 422") && why.contains("00000000-0000-0000-0000-000000000000"), "{why}");
    assert_eq!(passed.sent as usize, wanted.len());
    let ours: Vec<_> = place.taken().iter().map(said).collect();
    assert_eq!(ours, wanted);

    // Once they are wanted, they are what is left to send.
    place.no_to_the_servers_own.store(false, Ordering::SeqCst);
    assert!(pass(&pool, &sink).await.unwrap() > 0);
    assert!(place.taken().iter().all(|line| line["audit"]["org"].is_null()));
    assert_eq!(pass(&pool, &sink).await.unwrap(), 0);
}

#[tokio::test]
async fn a_database_that_is_away_is_not_the_places_failure() {
    let place = Place::open().await;
    let org = Org::new().await;
    let (pool, sink) = (org.server.pool(), place.sink());

    org.server.database_away().await;
    let passed = send(&pool, &sink).await;
    assert!(passed.database.is_some(), "the log could not be read");
    assert!(passed.failed.is_none(), "and the place was never asked: {:?}", passed.failed);
    assert_eq!(passed.sent, 0);

    org.server.database_back().await;
    assert!(pass(&pool, &sink).await.unwrap() > 0);
}

#[tokio::test]
async fn what_was_pruned_before_a_place_was_named_is_not_waited_for() {
    let mut place = Place::open().await;
    let org = Org::new().await;
    let (pool, sink) = (org.server.pool(), place.sink());
    // With nowhere to send them, entries go by age alone.
    assert!(prune(&pool, Duration::ZERO, &[]).await.unwrap() > 0);

    assert_eq!(pass(&pool, &sink).await.unwrap(), 0);
    assert!(place.taken().is_empty());
    let mut c = pool.get().await.unwrap();
    let behind: Count = diesel::sql_query(
        "SELECT count(*) AS n FROM audit_head h LEFT JOIN audit_sent s ON s.organization_id = h.id AND s.sink = $1 \
         WHERE h.seq > coalesce(s.seq, 0)",
    )
    .bind::<diesel::sql_types::Text, _>(sink.key())
    .get_result(&mut c)
    .await
    .unwrap();
    assert_eq!(behind.n, 0);
    drop(c);

    // What is written after is sent as ever.
    org.person("bob").await;
    assert!(pass(&pool, &sink).await.unwrap() > 0);
    assert!(place.taken().iter().any(|line| line["audit"]["org"] == json!(org.id)));
}

#[derive(diesel::QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

#[tokio::test]
async fn old_entries_are_pruned_only_once_every_place_has_them() {
    let mut place = Place::open().await;
    let org = Org::new().await;
    org.person("bob").await;
    let (pool, sink) = (org.server.pool(), place.sink());
    let kept = async || -> i64 {
        let mut c = pool.get().await.unwrap();
        diesel::sql_query("SELECT count(*) AS n FROM audit").get_result::<Count>(&mut c).await.unwrap().n
    };
    let before = log_of(&org).await;
    let all = kept().await;

    // Kept a day: nothing here is that old.
    assert_eq!(prune(&pool, Duration::from_secs(86_400), &[]).await.unwrap(), 0);
    // Old enough, but the place it is sent to has none of it.
    assert_eq!(prune(&pool, Duration::ZERO, &[sink.key().to_owned()]).await.unwrap(), 0);
    assert_eq!(kept().await, all);

    assert_eq!(pass(&pool, &sink).await.unwrap() as i64, all);
    // What was written since is not the place's yet, and stays.
    org.person("cy").await;
    let newer = log_of(&org).await.len() - before.len();
    assert_eq!(prune(&pool, Duration::ZERO, &[sink.key().to_owned()]).await.unwrap() as i64, all);
    assert_eq!(kept().await as usize, newer);
    assert_eq!(place.taken().len() as i64, all);

    // The org's numbering goes on from where it was, and what is left is still sent.
    let left = log_of(&org).await;
    assert_eq!(left.first().map(|(_, seq, _)| *seq), Some(before.len() as i64 + 1));
    assert_eq!(pass(&pool, &sink).await.unwrap() as usize, newer);
    let sent: Vec<_> = place.taken().iter().map(said).collect();
    assert_eq!(sent, left);

    // Anything else is still refused its deleting.
    let refused = pool.get().await.unwrap().batch_execute("DELETE FROM audit").await.unwrap_err();
    assert!(refused.to_string().contains("only added to"), "{refused}");
}

#[test]
fn settings_that_say_nothing_are_refused() {
    assert_eq!(switchboard::audit_out::keep("400d").unwrap(), Duration::from_secs(400 * 86_400));
    for bad in ["", "400", "0d", "12h", "forever"] {
        assert!(switchboard::audit_out::keep(bad).unwrap_err().contains("SB_AUDIT_KEEP"), "{bad}");
    }
    assert!(Webhook::parse("https://logs.example.com/in?key=1", Some("Authorization: Bearer a:b\n\nX-A: 1\n")).is_ok());
    for bad in ["ftp://logs.example.com", "logs.example.com", ""] {
        assert!(Webhook::parse(bad, None).is_err(), "{bad}");
    }
    let refused = Webhook::parse("https://logs.example.com", Some("X-Key s3cret")).err().unwrap();
    assert!(refused.contains("Name: value") && !refused.contains("s3cret"), "{refused}");
}
