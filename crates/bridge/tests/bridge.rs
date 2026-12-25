//! The bridge against a real switchboard, with an app that is not there: the fake adapter for what is the same for
//! every app, and a stub that answers HTTP as told for the signed webhook. One test has a real runner on the mock
//! harness answer; in the others the test answers as the agent, since which answers come when is what they check.
//!
//! Nothing here sleeps: a test waits for what the bridge sends, and the bridge waits `Duration::ZERO` between tries.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harbor_bridge::fake::{Fake, Sent};
use harbor_bridge::webhook::{Signer, Webhook, router};
use harbor_bridge::{Adapter, Bridge, Failed, Said, Settings, State};
use harbor_sdk::testing::{Org, PATIENCE, runner_program};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;

/// A bridge that tries three times with no wait between.
fn quick() -> Settings {
    Settings { again_after: Duration::ZERO, tries: 3, wait: 25 }
}

/// A bridge of `org`'s, made by `me`: its id and its token.
async fn made(org: &Org, name: &str) -> (String, String) {
    let made = org.me.post("/v1/bridges", json!({"name": name})).await.ok();
    (made["id"].as_str().unwrap().to_owned(), made["token"].as_str().unwrap().to_owned())
}

/// A bridge program running against `org`. It stops when this is dropped.
struct Running<A: Adapter = Fake> {
    bridge: Arc<Bridge<A>>,
    id: String,
    run: JoinHandle<harbor_sdk::Error>,
    said: std::sync::atomic::AtomicU32,
}

impl<A: Adapter> Drop for Running<A> {
    fn drop(&mut self) {
        self.run.abort();
    }
}

impl<A: Adapter> Running<A> {
    /// Start it, and wait until it has its place in the log: only what is said after that is carried.
    async fn start(org: &Org, id: &str, token: &str, app: A, state: State, settings: Settings) -> Self {
        let bridge = Arc::new(Bridge::new(org.url(), token, app, state, settings));
        let run = tokio::spawn({
            let bridge = bridge.clone();
            async move { bridge.run().await }
        });
        tokio::time::timeout(PATIENCE, bridge.following()).await.expect("the bridge found its place in the log");
        Self { bridge, id: id.to_owned(), run, said: 0.into() }
    }

    /// The account `from` writes `text` to the bot, as a new message.
    async fn hears(&self, from: &str, text: &str) {
        let n = self.said.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let said = Said { from: from.into(), id: format!("{from}-{n}"), text: text.into() };
        self.bridge.heard(&said).await.expect("Harbor took it");
    }

    /// `me` asks for a code in Harbor, and the account `from` sends it to the bot.
    async fn links(&self, org: &Org, from: &str) {
        let code = org.me.post(&format!("/v1/bridges/{}/links", self.id), json!({})).await.ok()["code"].clone();
        self.hears(from, &format!("link {}", code.as_str().unwrap())).await;
    }
}

impl Running<Fake> {
    async fn new(org: &Org) -> Self {
        let (id, token) = made(org, "chat").await;
        Self::start(org, &id, &token, Fake::new(4000), State::in_memory(), quick()).await
    }

    async fn next(&self) -> Sent {
        self.bridge.adapter().next(PATIENCE).await
    }

    /// The next thing sent, which is the bridge's own words to `to`.
    async fn told(&self, to: &str) -> String {
        match self.next().await {
            Sent::Said { to: account, agent: None, text } if account == to => text,
            other => panic!("expected the bridge's own words to {to}, got {other:?}"),
        }
    }

    /// The next thing sent, which is something `agent` said to `to`.
    async fn answered(&self, to: &str, agent: &str) -> String {
        match self.next().await {
            Sent::Said { to: account, agent: Some(handle), text } if account == to && handle == agent => text,
            other => panic!("expected @{agent}'s words to {to}, got {other:?}"),
        }
    }
}

/// The messages in the org's log that are from `me`: to whom, and what.
async fn asked(org: &Org) -> Vec<(String, String)> {
    let said = org.log().await.into_iter().filter(|e| e["kind"] == "message" && e["actor"] == json!(org.me_id));
    said.map(|e| (e["body"]["to"][0].as_str().unwrap().to_owned(), e["body"]["text"].as_str().unwrap().to_owned()))
        .collect()
}

/// The task the last message in the log opened.
async fn last_task(org: &Org) -> String {
    let log = org.log().await;
    let said = log.iter().rev().find(|e| e["body"]["opens"][0]["task"].is_string()).expect("a message opened a task");
    said["body"]["opens"][0]["task"].as_str().unwrap().to_owned()
}

/// The runner answers the last ask as `agent`, with `text`.
async fn answer(org: &Org, agent: &str, text: &str) {
    let task = last_task(org).await;
    org.runner.post("/v1/messages", json!({"as": agent, "closes": task, "text": text})).await.ok();
}

fn later() -> Failed {
    Failed::Later { after: None, why: "the app is busy".into() }
}

#[tokio::test]
async fn an_account_links_with_a_code_and_a_real_agent_answers_it() {
    let org = Org::new().await;
    org.agent("fox").await;
    let _runner = tokio::process::Command::new(runner_program())
        .args(["run", "--url", org.url(), "--no-tools"])
        // A Mac always has a sandbox. Elsewhere there may be none, and a runner with none runs no turn until told it may.
        .args(if cfg!(target_os = "macos") { &[][..] } else { &["--unrestricted"][..] })
        .env("HARBOR_HOME", std::env::temp_dir().join(format!("harbor-bridge-home-{}", std::process::id())))
        .env("HARBOR_RUNNER_TOKEN", &org.runner.token)
        .current_dir(std::env::temp_dir())
        .kill_on_drop(true)
        .spawn()
        .expect("the runner starts");
    let chat = Running::new(&org).await;
    chat.hears("U1", "hello").await;
    assert!(chat.told("U1").await.contains("not linked"), "an account no one linked is told how to");
    assert_eq!(asked(&org).await, [], "and nothing it says reaches Harbor");
    chat.hears("U1", "link harbor_l_00000000000000000000000000000000").await;
    assert!(chat.told("U1").await.contains("did not work"));
    chat.links(&org, "U1").await;
    let linked = chat.told("U1").await;
    assert!(linked.contains("@me") && linked.contains("@fox"), "{linked}");
    // An agent's whole turn: the sign that it began, and then what it said.
    chat.hears("U1", "hi from the app").await;
    assert_eq!(chat.next().await, Sent::Working { to: "U1".into(), agent: "fox".into() });
    let answer = chat.answered("U1", "fox").await;
    assert!(answer.contains("hi from the app"), "the mock harness says back what it was told: {answer}");
    // Unlinked, it is as it was.
    chat.hears("U1", "unlink").await;
    assert!(chat.told("U1").await.contains("no longer linked"));
    chat.hears("U1", "anyone there").await;
    assert!(chat.told("U1").await.contains("not linked"));
    assert_eq!(asked(&org).await.len(), 1);
}

#[tokio::test]
async fn a_message_goes_to_the_agent_it_names_or_the_one_last_written_to() {
    let org = Org::new().await;
    let (fox, hen) = (org.agent("fox").await, org.agent("hen").await);
    let chat = Running::new(&org).await;
    chat.links(&org, "U1").await;
    let linked = chat.told("U1").await;
    assert!(linked.contains("@fox, @hen"), "{linked}");
    chat.hears("U1", "who is this for").await;
    assert!(chat.told("U1").await.contains("Which agent"), "two agents and none named");
    chat.hears("U1", "@hen  lay an egg").await;
    chat.hears("U1", "and another").await;
    chat.hears("U1", "@owl hoot").await;
    assert!(chat.told("U1").await.contains("no agent @owl"));
    chat.hears("U1", "@FOX").await;
    assert!(chat.told("U1").await.contains("goes to @fox"));
    chat.hears("U1", "dig\na hole").await;
    // A name as people write one, and a word that is a command only with a code after it.
    chat.hears("U1", "@hen, cluck").await;
    chat.hears("U1", "link the two").await;
    chat.hears("U1", "agents").await;
    assert!(chat.told("U1").await.contains("@fox, @hen"));
    let want =
        [(&hen, "lay an egg"), (&hen, "and another"), (&fox, "dig\na hole"), (&hen, "cluck"), (&hen, "link the two")];
    assert_eq!(asked(&org).await, want.map(|(to, text)| (to.clone(), text.to_owned())));
    // Another account is no one, whatever the first one did.
    chat.hears("U2", "@fox hello").await;
    assert!(chat.told("U2").await.contains("not linked"));
}

#[tokio::test]
async fn a_message_the_app_delivers_twice_is_said_once() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let chat = Running::new(&org).await;
    chat.links(&org, "U1").await;
    chat.told("U1").await;
    let said = Said { from: "U1".into(), id: "1712345678.000200".into(), text: "once".into() };
    chat.bridge.heard(&said).await.unwrap();
    chat.bridge.heard(&said).await.unwrap();
    assert_eq!(asked(&org).await, [(fox, "once".to_owned())]);
}

#[tokio::test]
async fn what_harbor_refuses_is_told_to_the_account() {
    let org = Org::new().await;
    org.agent("fox").await;
    let chat = Running::new(&org).await;
    chat.links(&org, "U1").await;
    chat.told("U1").await;
    org.server.admin().post(&format!("/v1/admin/orgs/{}/asks", org.id), json!({"paused": true})).await.ok();
    chat.hears("U1", "hello").await;
    assert!(chat.told("U1").await.starts_with("Harbor did not take that: "));
    assert_eq!(asked(&org).await, []);
}

#[tokio::test]
async fn what_an_agent_says_is_sent_again_until_it_goes_through_or_is_given_up() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let chat = Running::new(&org).await;
    chat.links(&org, "U1").await;
    chat.told("U1").await;
    let app = chat.bridge.adapter();
    // Twice it does not go through, and the third try does.
    chat.hears("U1", "one").await;
    app.fail(later());
    app.fail(later());
    answer(&org, &fox, "first").await;
    assert_eq!(chat.answered("U1", "fox").await, "first");
    // Three times is as often as this bridge tries: that one is given up, and the next is not held up by it.
    chat.hears("U1", "two").await;
    (0..3).for_each(|_| app.fail(later()));
    answer(&org, &fox, "lost").await;
    chat.hears("U1", "three").await;
    answer(&org, &fox, "third").await;
    assert_eq!(chat.answered("U1", "fox").await, "third");
    // One the app refuses is not tried again.
    chat.hears("U1", "four").await;
    app.fail(Failed::Never("no such account".into()));
    answer(&org, &fox, "refused").await;
    chat.hears("U1", "five").await;
    answer(&org, &fox, "fifth").await;
    assert_eq!(chat.answered("U1", "fox").await, "fifth");
    // What the person says, here or in Harbor, is not sent back to them.
    org.say(&fox, "typed in Harbor").await;
    answer(&org, &fox, "sixth").await;
    assert_eq!(chat.answered("U1", "fox").await, "sixth");
    assert!(app.nothing_waiting().await);
}

#[tokio::test]
async fn a_long_answer_arrives_in_pieces_and_one_that_fails_is_the_one_sent_again() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let (id, token) = made(&org, "chat").await;
    let chat = Running::start(&org, &id, &token, Fake::new(60), State::in_memory(), quick()).await;
    chat.links(&org, "U1").await;
    // The bridge's own words are longer than this app takes at once too.
    while !chat.told("U1").await.ends_with("end it.") {}
    chat.hears("U1", "tell me a lot").await;
    // The second piece fails once: the first is not sent a second time.
    let app = chat.bridge.adapter();
    answer(&org, &fox, &format!("{}\n{}\n{}", "a".repeat(50), "b".repeat(50), "c".repeat(50))).await;
    assert_eq!(chat.answered("U1", "fox").await, "a".repeat(50));
    assert_eq!(chat.answered("U1", "fox").await, "b".repeat(50));
    assert_eq!(chat.answered("U1", "fox").await, "c".repeat(50));
    chat.hears("U1", "and again").await;
    app.fail(later());
    answer(&org, &fox, &format!("{}\n{}", "d".repeat(50), "e".repeat(50))).await;
    assert_eq!(chat.answered("U1", "fox").await, "d".repeat(50));
    assert_eq!(chat.answered("U1", "fox").await, "e".repeat(50));
    assert!(app.nothing_waiting().await);
}

#[tokio::test]
async fn a_bridge_that_was_stopped_carries_on_from_where_it_was() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let file = std::env::temp_dir().join(format!("harbor-bridge-{}.json", org.id));
    let (id, token) = made(&org, "chat").await;
    let start =
        async || Running::start(&org, &id, &token, Fake::new(4000), State::load(file.clone()).unwrap(), quick()).await;
    let chat = start().await;
    chat.links(&org, "U1").await;
    chat.told("U1").await;
    chat.hears("U1", "one").await;
    answer(&org, &fox, "while it ran").await;
    assert_eq!(chat.answered("U1", "fox").await, "while it ran");
    // The reply is carried before the place is saved, so wait for the save: it is the last thing the bridge did.
    let saved = org.log().await.len() as i64;
    tokio::time::timeout(PATIENCE, async {
        while State::load(file.clone()).unwrap().cursor() != Some(saved) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the bridge saved how far it read");
    drop(chat);
    org.say(&fox, "two").await;
    answer(&org, &fox, "while it was stopped").await;
    let chat = start().await;
    assert_eq!(chat.answered("U1", "fox").await, "while it was stopped");
    chat.hears("U1", "three").await;
    answer(&org, &fox, "after").await;
    assert_eq!(chat.answered("U1", "fox").await, "after");
    assert!(chat.bridge.adapter().nothing_waiting().await, "nothing was carried twice");
    std::fs::remove_file(&file).unwrap();
}

#[tokio::test]
async fn a_bridge_that_was_removed_stops() {
    let org = Org::new().await;
    let (id, token) = made(&org, "chat").await;
    // Its reads are held a second at most, so it is told within one.
    let settings = Settings { wait: 1, ..quick() };
    let mut chat = Running::start(&org, &id, &token, Fake::new(4000), State::in_memory(), settings).await;
    org.me.post(&format!("/v1/bridges/{id}/remove"), json!({})).await.ok();
    let why = tokio::time::timeout(PATIENCE, &mut chat.run).await.expect("the bridge stopped").unwrap();
    assert_eq!(why.status(), Some(401), "{why}");
    let said = Said { from: "U1".into(), id: "1".into(), text: "hello".into() };
    assert_eq!(chat.bridge.heard(&said).await.unwrap_err().status(), Some(401));
}

/// What a stub answers a POST with: a status, and `Retry-After` if any.
type Answers = Arc<Mutex<VecDeque<(u16, Option<&'static str>)>>>;

/// An app that answers each POST with the next status it was told to, or 200, and keeps what it was sent: the
/// headers that sign it, and the body.
struct Stub {
    url: String,
    answers: Answers,
    got: UnboundedReceiver<(String, String, String)>,
}

impl Stub {
    async fn start() -> Self {
        let answers = Answers::default();
        let (sent, got) = unbounded_channel();
        let app = axum::Router::new().route(
            "/in",
            axum::routing::post({
                let answers = answers.clone();
                move |headers: axum::http::HeaderMap, body: String| async move {
                    let header = |name: &str| headers[name].to_str().unwrap().to_owned();
                    let _ = sent.send((header("x-harbor-timestamp"), header("x-harbor-signature"), body));
                    let (status, retry_after) = answers.lock().unwrap().pop_front().unwrap_or((200, None));
                    let mut answer = axum::http::Response::builder().status(status);
                    if let Some(seconds) = retry_after {
                        answer = answer.header("retry-after", seconds);
                    }
                    answer.body(axum::body::Body::empty()).unwrap()
                }
            }),
        );
        Self { url: format!("{}/in", serve(app).await), answers, got }
    }

    /// The next POST the app got, whatever it answered: its two headers and its body as it was sent.
    async fn next(&mut self) -> (String, String, String) {
        tokio::time::timeout(PATIENCE, self.got.recv()).await.expect("the bridge sent nothing more").unwrap()
    }

    async fn next_body(&mut self) -> Value {
        serde_json::from_str(&self.next().await.2).unwrap()
    }
}

/// Serve `app` on a port of its own, for as long as the test runs. Gives its address.
async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

const NOW: u64 = 1_800_000_000;

fn signer(now: u64) -> Signer {
    Signer::new(b"a secret the bridge and the app share", Arc::new(move || now))
}

/// POST `body` to the bridge's door, signed by `by`. Gives the status.
async fn knock(door: &str, by: &Signer, body: &str) -> u16 {
    let (timestamp, signature) = by.sign(body.as_bytes());
    let sent = harbor_sdk::tls::client()
        .post(format!("{door}/said"))
        .header("x-harbor-timestamp", timestamp)
        .header("x-harbor-signature", signature)
        .body(body.to_owned())
        .send()
        .await
        .unwrap();
    sent.status().as_u16()
}

#[tokio::test]
async fn an_app_is_reached_by_signed_http_both_ways() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let (id, token) = made(&org, "chat").await;
    let mut app = Stub::start().await;
    let webhook = Webhook::new(&app.url, signer(NOW), 4000);
    let chat = Running::start(&org, &id, &token, webhook, State::in_memory(), quick()).await;
    let door = serve(router(chat.bridge.clone(), signer(NOW))).await;

    // In: only what the secret signed, and signed lately, is heard.
    let said = |text: &str| json!({"from": "U1", "id": text, "text": text}).to_string();
    assert_eq!(knock(&door, &Signer::new(b"another secret", Arc::new(|| NOW)), &said("hello")).await, 401);
    assert_eq!(knock(&door, &signer(NOW - 301), &said("hello")).await, 401, "signed too long ago");
    assert_eq!(knock(&door, &signer(NOW), "not json").await, 422);
    assert_eq!(knock(&door, &signer(NOW), &json!({"from": "", "id": "1", "text": "x"}).to_string()).await, 422);
    assert_eq!(knock(&door, &signer(NOW), &json!({"from": "U1", "id": "", "text": "x"}).to_string()).await, 422);
    let code = org.me.post(&format!("/v1/bridges/{id}/links"), json!({})).await.ok()["code"].clone();
    // Out: the app is busy, then broken, then takes it. Each try is signed, and it is the same message.
    app.answers.lock().unwrap().extend([(429, Some("0")), (500, None)]);
    assert_eq!(knock(&door, &signer(NOW - 200), &said(&format!("link {}", code.as_str().unwrap()))).await, 200);
    let mut tries = Vec::new();
    for _ in 0..3 {
        let (timestamp, signature, body) = app.next().await;
        assert!(signer(NOW).proves(&timestamp, &signature, body.as_bytes()), "{body}");
        tries.push(serde_json::from_str::<Value>(&body).unwrap());
    }
    assert_eq!((&tries[0], &tries[1]), (&tries[2], &tries[2]));
    assert_eq!((&tries[2]["to"], &tries[2]["agent"]), (&json!("U1"), &Value::Null));
    assert!(tries[2]["text"].as_str().unwrap().contains("@fox"), "{}", tries[2]);

    // A message in, and the agent's turn out: the sign that it began, then what it said, under its name.
    assert_eq!(knock(&door, &signer(NOW), &said("dig a hole")).await, 200);
    assert_eq!(asked(&org).await, [(fox.clone(), "dig a hole".to_owned())]);
    let task = last_task(&org).await;
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    assert_eq!(app.next_body().await, json!({"to": "U1", "agent": {"handle": "fox", "name": "fox"}, "working": true}));
    // An app that refuses a message is not sent it again: the next thing it gets is the next message.
    app.answers.lock().unwrap().push_back((404, None));
    answer(&org, &fox, "refused").await;
    assert_eq!(app.next_body().await["text"], "refused");
    org.say(&fox, "again").await;
    answer(&org, &fox, "dug").await;
    assert_eq!(app.next_body().await, json!({"to": "U1", "agent": {"handle": "fox", "name": "fox"}, "text": "dug"}));
}

#[tokio::test]
async fn an_app_is_told_to_send_again_what_harbor_could_not_take() {
    let app = Stub::start().await;
    // A switchboard that is not there: a port that was open a moment ago and is closed now.
    let gone = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let webhook = Webhook::new(&app.url, signer(NOW), 4000);
    let bridge = Arc::new(Bridge::new(&gone, "harbor_b_none", webhook, State::in_memory(), quick()));
    let door = serve(router(bridge, signer(NOW))).await;
    let said = json!({"from": "U1", "id": "1", "text": "hello"}).to_string();
    assert_eq!(knock(&door, &signer(NOW), &said).await, 503);
}
