//! More than one instance on one database, as behind a load balancer: what one hears, the others hear too. The
//! conformance suite sees one URL, so this is this server's own to test.

use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::testing::{Client, Org, PATIENCE};

fn token_id(me: &Value) -> String {
    me["token"]["id"].as_str().unwrap().to_owned()
}

/// Retry until the answer has this status, for what another instance hears a moment later.
async fn until_status(c: &Client, path: &str, status: u16) -> String {
    tokio::time::timeout(PATIENCE, async {
        loop {
            let r = c.get(path).await;
            if r.status == status {
                return r.fails(status);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the answer changed")
}

/// Two instances behind a balancer: an agent made on one is known at once on the other, and so is a rename.
#[tokio::test]
async fn another_instance_knows_a_new_or_renamed_agent() {
    let org = Org::new().await;
    let other = Client::new(&org.server.another().await, &org.me.token);
    other.get("/v1/directory").await.ok();
    let fox = org.agent("fox").await;
    other.post("/v1/messages", json!({"to": [fox], "text": "hi"})).await.ok();
    org.me.post(&format!("/v1/agents/{fox}"), json!({"handle": "otter"})).await.ok();
    let seen = tokio::time::timeout(PATIENCE, async {
        loop {
            let dir = other.get("/v1/directory").await.ok();
            if dir["actors"].as_array().unwrap().iter().any(|a| a["handle"] == "otter") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    seen.await.expect("the other instance heard of the rename");
}

/// A post made on one instance reaches a stream open on another.
#[tokio::test]
async fn a_stream_on_another_instance_gets_the_post() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut s = Client::new(&org.server.another().await, &org.me.token).stream(None).await;
    let sent = org.say(&fox, "across").await;
    assert_eq!(s.next().await, sent);
    assert_eq!(s.within(Duration::from_millis(200)).await, None, "and only once");
}

/// An instance keeps who is in an org in memory, which can be a moment behind the database. A runner's stream does not
/// go by it: an ask of an agent the runner has just been given comes down it, both live and in what it catches up on.
#[tokio::test]
async fn a_runners_stream_knows_its_agents_before_the_instance_does() {
    use diesel_async::RunQueryDsl;
    let org = Org::new().await;
    let elsewhere = org.me.post("/v1/runners", json!({"name": "elsewhere"})).await.ok()["id"].clone();
    let owl =
        org.agent_with(json!({"handle": "owl", "runner": elsewhere})).await.ok()["id"].as_str().unwrap().to_owned();
    let mut live = org.runner.stream(None).await;
    org.me.get("/v1/directory").await.ok();
    // Not through the API, so no instance is told: each still has the agent on the other runner.
    let given = format!("UPDATE actor SET runner_id = '{}' WHERE id = '{owl}'", org.runner_id);
    diesel::sql_query(given).execute(&mut org.server.pool().get().await.unwrap()).await.unwrap();
    let asked = org.say(&owl, "hi").await;
    assert_eq!(live.until(|e| e["kind"] == "message").await, asked, "live");
    let mut late = org.runner.stream(Some(0)).await;
    assert_eq!(late.until(|e| e["kind"] == "message").await, asked, "caught up on");
}

/// Another instance trusted the token a moment ago. It hears of the revoke and refuses it from then on.
#[tokio::test]
async fn a_token_revoked_on_one_instance_is_refused_on_another() {
    let org = Org::new().await;
    let other = Client::new(&org.server.another().await, &org.me.token);
    let id = token_id(&other.get("/v1/me").await.ok());
    org.me.post(&format!("/v1/tokens/{id}/revoke"), json!({})).await.ok();
    assert!(until_status(&other, "/v1/me", 401).await.starts_with("this token was revoked at"));
}

#[tokio::test]
async fn a_stream_closes_when_its_token_is_revoked_on_any_instance() {
    let org = Org::new().await;
    let made = org.me.post("/v1/tokens", json!({})).await.ok();
    let mut s = Client::new(&org.server.another().await, made["token"].as_str().unwrap()).stream(None).await;
    let mut untouched = org.me.stream(None).await;
    org.me.post(&format!("/v1/tokens/{}/revoke", made["id"].as_str().unwrap()), json!({})).await.ok();
    let (code, why) = s.closed().await;
    assert_eq!(code, 4001);
    assert!(why.starts_with("this token was revoked at"), "{why}");
    let fox = org.agent("fox").await;
    assert_eq!(
        untouched.until(|e| e["kind"] == "actor.changed").await["body"]["id"],
        fox,
        "a stream on another token stays open"
    );
}

/// Stands between a client and Postgres, and can stop passing anything on without closing either side: a connection
/// that died without a word, as when a load balancer drops it.
async fn stallable(database_url: &str) -> (String, tokio::sync::watch::Sender<bool>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (before, rest) = database_url.split_once('@').expect("a user in the address");
    let (real, after) = rest.split_once('/').expect("a database in the address");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("{before}@{}/{after}", listener.local_addr().unwrap());
    let (stall, stalled) = tokio::sync::watch::channel(false);
    let real = real.to_owned();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let server = tokio::net::TcpStream::connect(&real).await.expect("Postgres is there");
            let (client_r, client_w) = client.into_split();
            let (server_r, server_w) = server.into_split();
            for (mut from, mut to) in [(client_r, server_w), (server_r, client_w)] {
                let mut stalled = stalled.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    loop {
                        tokio::select! {
                            // Both ends are kept open and nothing more is read: neither side is told.
                            _ = async { stalled.wait_for(|s| *s).await.map(|_| ()) } => {
                                std::future::pending::<()>().await;
                            }
                            n = from.read(&mut buf) => match n {
                                Ok(n) if n > 0 && to.write_all(&buf[..n]).await.is_ok() => {}
                                _ => return,
                            },
                        }
                    }
                });
            }
        }
    });
    (url, stall)
}

/// The connection that hears the other instances dies without being closed. Nothing would ever be read from it
/// again, so it is asked on a timer, and when it does not hear it is given up, for the caller to make it again.
#[tokio::test]
async fn a_listening_connection_that_died_without_a_word_is_given_up() {
    use switchboard::db::{self, Heard, Probe};
    let server = switchboard::testing::TestServer::start().await;
    let (url, stall) = stallable(server.database_url()).await;
    let pool = server.pool();
    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let up = tokio::sync::watch::Sender::new(false);
    let (probed_tx, mut probed) = tokio::sync::mpsc::unbounded_channel();
    let listening = tokio::spawn({
        let up = up.clone();
        async move {
            let on_heard = move || {
                let _ = probed_tx.send(());
            };
            let probe = Probe { pool: &pool, every: Duration::from_millis(100), heard: &on_heard };
            db::listen(url, switchboard::postgres::Tls::system(), heard_tx, &up, probe).await
        }
    });
    assert!(matches!(tokio::time::timeout(PATIENCE, heard.recv()).await, Ok(Some(Heard::Listening))));
    // Once when it began to listen, and again for each probe it hears: while it hears them it is kept.
    for _ in 0..3 {
        tokio::time::timeout(PATIENCE, probed.recv()).await.expect("it hears its probe").unwrap();
    }
    assert!(!listening.is_finished(), "a connection that hears is kept");
    stall.send_replace(true);
    let gave_up = tokio::time::timeout(PATIENCE, listening).await.expect("it was given up").unwrap();
    let why = gave_up.expect_err("a dead connection is an error").to_string();
    assert!(why.contains("did not hear"), "{why}");
}

/// A key its owner sends a runner goes to that runner alone, whichever instance its stream is on, and what the runner says
/// became of it comes back to where its owner waits. Nobody else can send one, see one or answer for it, and none is kept.
#[tokio::test]
async fn a_key_reaches_one_runner_on_another_instance_and_its_answer_comes_back() {
    let org = Org::new().await;
    let other = org.server.another().await;
    let key = format!("/v1/runners/{}/key", org.runner_id);
    let sent = json!({"name": "ANTHROPIC_API_KEY", "sealed": "sealed-words"});
    assert!(org.me.post(&key, sent.clone()).await.fails(409).contains("not connected"));

    let _old = org.runner.stream(None).await;
    assert!(org.me.post(&key, sent.clone()).await.fails(409).contains("too old"));
    let mut mine = org.me.stream(None).await;
    let (second, _) = org.new_runner("second").await;
    let mut seconds = second.stream(None).await;
    let mut here = Client::new(&other, &org.runner.token).stream_with_lock("the-lock").await;
    let listed = org.me.get("/v1/runners").await.ok();
    let local = listed["runners"].as_array().unwrap().iter().find(|r| r["name"] == "local").unwrap().clone();
    assert_eq!(local["lock"], "the-lock");

    let (bob, _) = org.person("bob").await;
    bob.post(&key, sent.clone()).await.fails(403);
    org.runner.post(&key, sent.clone()).await.fails(403);
    for wrong in
        [json!({"name": "gsk_a-key-itself", "sealed": "x"}), json!({"name": "ANTHROPIC_API_KEY", "sealed": "{}"})]
    {
        org.me.post(&key, wrong).await.fails(422);
    }

    let (me, path) = (org.me.clone(), key.clone());
    let waiting = tokio::spawn(async move { me.post(&path, sent).await });
    let it = here.until(|e| e["kind"] == "runner.key").await;
    assert_eq!((&it["body"]["name"], &it["body"]["sealed"]), (&json!("ANTHROPIC_API_KEY"), &json!("sealed-words")));
    let answer = format!("/v1/runner-keys/{}", it["body"]["id"].as_str().unwrap());
    // Another runner says it took it, and is not believed.
    second.post(&answer, json!({"name": "NOT_MINE"})).await.ok();
    org.me.post(&answer, json!({"name": "NOT_MINE"})).await.fails(403);
    Client::new(&other, &org.runner.token).post(&answer, json!({"name": "ANTHROPIC_API_KEY"})).await.ok();
    assert_eq!(waiting.await.unwrap().ok()["name"], "ANTHROPIC_API_KEY");

    let (me, path) = (org.me.clone(), key.clone());
    let waiting = tokio::spawn(async move { me.post(&path, json!({"name": "ANTHROPIC_API_KEY"})).await });
    let it = here.until(|e| e["kind"] == "runner.key").await;
    assert_eq!(it["body"]["sealed"], Value::Null, "one with nothing sealed is to go");
    let answer = format!("/v1/runner-keys/{}", it["body"]["id"].as_str().unwrap());
    org.runner.post(&answer, json!({"error": "my disk is full"})).await.ok();
    assert!(waiting.await.unwrap().fails(422).contains("my disk is full"));

    // Something everyone hears, so that whatever came before it has come.
    let fox = org.agent("fox").await;
    for stream in [&mut mine, &mut seconds] {
        loop {
            let e = stream.next().await;
            assert_ne!(e["kind"], "runner.key", "only the runner it is for is sent it");
            if e["body"]["id"] == fox.as_str() {
                break;
            }
        }
    }
    assert!(!org.log().await.iter().any(|e| e.to_string().contains("sealed-words")));
}
