//! What the tests of the bridge share: a bridge running against a real switchboard, and what the org's log says of
//! it. Each test file uses some of it.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use harbor_bridge::fake::{Fake, Sent};
use harbor_bridge::{Adapter, Bridge, Said, Settings, State};
use harbor_sdk::testing::{Org, PATIENCE};
use serde_json::json;
use tokio::task::JoinHandle;

/// A bridge that tries three times with no wait between.
pub fn quick() -> Settings {
    Settings { again_after: Duration::ZERO, tries: 3, wait: 25 }
}

/// A bridge of `org`'s, made by `me`: its id and its token.
pub async fn made(org: &Org, name: &str) -> (String, String) {
    let made = org.me.post("/v1/bridges", json!({"name": name})).await.ok();
    (made["id"].as_str().unwrap().to_owned(), made["token"].as_str().unwrap().to_owned())
}

/// A bridge program running against `org`. It stops when this is dropped.
pub struct Running<A: Adapter = Fake> {
    pub bridge: Arc<Bridge<A>>,
    pub id: String,
    pub token: String,
    pub run: JoinHandle<harbor_sdk::Error>,
    said: std::sync::atomic::AtomicU32,
}

impl<A: Adapter> Drop for Running<A> {
    fn drop(&mut self) {
        self.run.abort();
    }
}

impl<A: Adapter> Running<A> {
    /// Start it, and wait until it has its place in the log: only what is said after that is carried.
    pub async fn start(org: &Org, id: &str, token: &str, app: A, state: State, settings: Settings) -> Self {
        let bridge = Arc::new(Bridge::new(org.url(), token, app, state, settings));
        let run = tokio::spawn({
            let bridge = bridge.clone();
            async move { bridge.run().await }
        });
        tokio::time::timeout(PATIENCE, bridge.following()).await.expect("the bridge found its place in the log");
        Self { bridge, id: id.to_owned(), token: token.to_owned(), run, said: 0.into() }
    }

    /// The account `from` writes `text` to the bot, as a new message.
    pub async fn hears(&self, from: &str, text: &str) {
        let n = self.said.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let said = Said { from: from.into(), id: format!("{from}-{n}"), text: text.into() };
        self.bridge.heard(&said).await.expect("Harbor took it");
    }

    /// `me` asks for a code in Harbor, and the account `from` sends it to the bot.
    pub async fn links(&self, org: &Org, from: &str) {
        let code = org.me.post(&format!("/v1/bridges/{}/links", self.id), json!({})).await.ok()["code"].clone();
        self.hears(from, &format!("link {}", code.as_str().unwrap())).await;
    }
}

impl Running<Fake> {
    pub async fn new(org: &Org) -> Self {
        let (id, token) = made(org, "chat").await;
        Self::start(org, &id, &token, Fake::new(4000), State::in_memory(), quick()).await
    }

    pub async fn next(&self) -> Sent {
        self.bridge.adapter().next(PATIENCE).await
    }

    /// The next thing sent, which is the bridge's own words to `to`.
    pub async fn told(&self, to: &str) -> String {
        match self.next().await {
            Sent::Said { to: account, agent: None, text } if account == to => text,
            other => panic!("expected the bridge's own words to {to}, got {other:?}"),
        }
    }

    /// The next thing sent, which is something `agent` said to `to`.
    pub async fn answered(&self, to: &str, agent: &str) -> String {
        match self.next().await {
            Sent::Said { to: account, agent: Some(handle), text } if account == to && handle == agent => text,
            other => panic!("expected @{agent}'s words to {to}, got {other:?}"),
        }
    }
}

/// The messages in the org's log that are from `me`: to whom, and what.
pub async fn asked(org: &Org) -> Vec<(String, String)> {
    let said = org.log().await.into_iter().filter(|e| e["kind"] == "message" && e["actor"] == json!(org.me_id));
    said.map(|e| (e["body"]["to"][0].as_str().unwrap().to_owned(), e["body"]["text"].as_str().unwrap().to_owned()))
        .collect()
}

/// The task the last message in the log opened.
pub async fn last_task(org: &Org) -> String {
    let log = org.log().await;
    let said = log.iter().rev().find(|e| e["body"]["opens"][0]["task"].is_string()).expect("a message opened a task");
    said["body"]["opens"][0]["task"].as_str().unwrap().to_owned()
}

/// The runner answers the last ask as `agent`, with `text`.
pub async fn answer(org: &Org, agent: &str, text: &str) {
    let task = last_task(org).await;
    org.runner.post("/v1/messages", json!({"as": agent, "closes": task, "text": text})).await.ok();
}

/// Serve `app` on a port of its own, for as long as the test runs. Gives its address.
pub async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

/// The address of a switchboard that is not there: whoever calls it is hung up on, without a word. The port stays
/// taken for as long as the test runs, so nothing else of the tests comes to be at it.
pub async fn gone() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((caller, _)) = listener.accept().await {
            drop(caller);
        }
    });
    url
}
