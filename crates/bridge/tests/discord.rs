//! The Discord adapter against a real switchboard and a Discord that is not there: a stub of its HTTP API that keeps
//! each call and answers as told, and a stub of its Gateway, a real WebSocket whose every word a test says itself.
//!
//! Nothing here sleeps: a test waits for the call or the word the bridge sends, and the bridge waits no time between
//! tries.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use harbor_bridge::State;
use harbor_bridge::discord::{Discord, listen};
use harbor_sdk::testing::{Org, PATIENCE};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

mod common;
use common::{Running, answer, asked, last_task, made, quick, serve};

/// So long that no heartbeat but an asked-for one comes in a test.
const SELDOM: u64 = 3_600_000;

type Answers = Arc<Mutex<VecDeque<(u16, Value)>>>;

/// Discord, as far as the bridge uses it.
struct Stub {
    api: String,
    gateway: TcpListener,
    /// What the next calls are answered with, but for those that ask where the Gateway is.
    answers: Answers,
    /// What the next calls that ask where the Gateway is are told of starting a session.
    limits: Arc<Mutex<VecDeque<Value>>>,
    got: UnboundedReceiver<(String, Value)>,
}

impl Stub {
    async fn start() -> Self {
        let gateway = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("ws://{}", gateway.local_addr().unwrap());
        let (answers, limits) = (Answers::default(), Arc::new(Mutex::new(VecDeque::new())));
        let (sent, got) = unbounded_channel();
        let app = axum::Router::new().fallback({
            let (answers, limits) = (answers.clone(), limits.clone());
            move |method: axum::http::Method,
                  uri: axum::http::Uri,
                  headers: axum::http::HeaderMap,
                  body: String| async move {
                assert_eq!(headers["authorization"], "Bot token");
                assert!(headers["user-agent"].to_str().unwrap().starts_with("DiscordBot (https://"));
                let (status, said) = if uri.path() == "/gateway/bot" {
                    let limit = limits.lock().unwrap().pop_front();
                    let limit = limit.unwrap_or_else(|| json!({"remaining": 999, "reset_after": 1}));
                    let status = if limit == "not taken" { 401 } else { 200 };
                    (status, json!({"url": at, "shards": 1, "session_start_limit": limit}))
                } else {
                    let _ = sent.send((format!("{method} {}", uri.path()), serde_json::from_str(&body).unwrap_or_default()));
                    let done = match uri.path() {
                        "/users/@me/channels" => json!({"id": "900", "type": 1}),
                        _ => json!({"id": "1"}),
                    };
                    answers.lock().unwrap().pop_front().unwrap_or((200, done))
                };
                axum::http::Response::builder()
                    .status(status)
                    .body(axum::body::Body::from(said.to_string()))
                    .unwrap()
            }
        });
        Self { api: serve(app).await, gateway, answers, limits, got }
    }

    /// The next connection the bridge makes to the Gateway.
    async fn connection(&self) -> Connection {
        let (stream, _) =
            tokio::time::timeout(PATIENCE, self.gateway.accept()).await.expect("the bridge connected").unwrap();
        Connection(tokio_tungstenite::accept_async(stream).await.unwrap())
    }

    /// The next connection, taken through hello to a new session `id`.
    async fn session(&self, id: &str) -> Connection {
        let mut connection = self.connection().await;
        connection.says(json!({"op": 10, "d": {"heartbeat_interval": SELDOM}})).await;
        let who = connection.hears().await;
        assert_eq!((&who["op"], &who["d"]["token"], &who["d"]["intents"]), (&json!(2), &json!("token"), &json!(4096)));
        connection.ready(id, &format!("ws://{}", self.gateway.local_addr().unwrap())).await;
        connection
    }

    /// The next call of the HTTP API, whatever it was answered.
    async fn next(&mut self) -> (String, Value) {
        tokio::time::timeout(PATIENCE, self.got.recv()).await.expect("the bridge called nothing more").unwrap()
    }

    /// The next call, which writes to `channel`: the text.
    async fn posted(&mut self, channel: &str) -> String {
        let (call, body) = self.next().await;
        assert_eq!(call, format!("POST /channels/{channel}/messages"));
        assert_eq!(body["allowed_mentions"], json!({"parse": []}), "no one is pinged");
        body["content"].as_str().unwrap().to_owned()
    }

    fn answers(&self, with: impl IntoIterator<Item = (u16, Value)>) {
        self.answers.lock().unwrap().extend(with);
    }
}

/// One connection to the Gateway, from Discord's side.
struct Connection(WebSocketStream<TcpStream>);

impl Connection {
    async fn says(&mut self, what: Value) {
        self.0.send(Message::text(what.to_string())).await.unwrap();
    }

    /// The next thing the bridge says on it.
    async fn hears(&mut self) -> Value {
        let said = tokio::time::timeout(PATIENCE, self.0.next()).await.expect("the bridge said nothing more");
        serde_json::from_str(said.unwrap().unwrap().to_text().unwrap()).unwrap()
    }

    async fn ready(&mut self, id: &str, url: &str) {
        self.says(json!({"op": 0, "t": "READY", "s": 1, "d": {"session_id": id, "resume_gateway_url": url}})).await;
    }

    /// `user` writes `text` to the bot, as event `seq`.
    async fn wrote(&mut self, seq: i64, user: &str, id: &str, text: &str) {
        let message = json!({
            "id": id, "channel_id": "500", "channel_type": 1, "type": 0, "content": text, "author": {"id": user},
        });
        self.says(json!({"op": 0, "t": "MESSAGE_CREATE", "s": seq, "d": message})).await;
    }

    /// Read until the bridge drops it.
    async fn dropped(mut self) {
        let end = async { while let Some(Ok(_)) = self.0.next().await {} };
        tokio::time::timeout(PATIENCE, end).await.expect("the bridge let go of it");
    }

    async fn closes(mut self, code: u16) {
        self.0.close(Some(CloseFrame { code: code.into(), reason: "".into() })).await.unwrap();
    }
}

/// A bridge that hears Discord. It stops when this is dropped.
struct Listening {
    chat: Running<Discord>,
    listening: JoinHandle<String>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.listening.abort();
    }
}

async fn discord(org: &Org, stub: &Stub) -> Listening {
    let (id, token) = made(org, "discord").await;
    let app = Discord::at(&stub.api, "token");
    let chat = Running::start(org, &id, &token, app, State::in_memory(), quick()).await;
    let listening = tokio::spawn(listen(chat.bridge.clone()));
    Listening { chat, listening }
}

#[tokio::test]
async fn a_person_writes_to_their_agent_from_discord_and_reads_what_it_says() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stub = Stub::start().await;
    let on = discord(&org, &stub).await;
    let mut gateway = stub.session("s1").await;

    gateway.wrote(2, "3", "70", "hello").await;
    assert!(stub.posted("500").await.ends_with(r"link \<code>"), "an account no one linked is told how to");
    let code = org.me.post(&format!("/v1/bridges/{}/links", on.chat.id), json!({})).await.ok()["code"].clone();
    gateway.wrote(3, "3", "71", &format!("link {}", code.as_str().unwrap())).await;
    assert!(stub.posted("500").await.contains("@fox"));

    // Asked, and then something else written: the mark is on what the agent was asked in.
    gateway.wrote(4, "3", "72", "@fox is 1 < 2 & why?").await;
    gateway.wrote(5, "3", "73", "agents").await;
    assert!(stub.posted("500").await.contains("@fox"));
    assert_eq!(asked(&org).await, [(fox.clone(), "is 1 < 2 & why?".to_owned())]);
    let task = last_task(&org).await;
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    assert_eq!(stub.next().await.0, "PUT /channels/500/messages/72/reactions/%F0%9F%91%80/@me");
    answer(&org, &fox, "It *is*.").await;
    assert_eq!(stub.posted("500").await, "**@fox**\nIt *is*.");

    // Asked in Harbor: answered in Discord too, with nothing marked.
    org.say(&fox, "from Harbor").await;
    let task = last_task(&org).await;
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    answer(&org, &fox, "to Discord too").await;
    assert_eq!(stub.posted("500").await, "**@fox**\nto Discord too");
}

#[tokio::test]
async fn a_lost_connection_is_picked_up_where_it_was() {
    let org = Org::new().await;
    let stub = Stub::start().await;
    let _on = discord(&org, &stub).await;
    let picked_up = |seq: i64| json!({"op": 6, "d": {"token": "token", "session_id": "s1", "seq": seq}});
    let hello = |every: u64| json!({"op": 10, "d": {"heartbeat_interval": every}});

    // Discord asks whether the bot is there, and is told how far it has read.
    let mut gateway = stub.session("s1").await;
    gateway.wrote(2, "3", "70", "one").await;
    gateway.says(json!({"op": 1})).await;
    assert_eq!(gateway.hears().await, json!({"op": 1, "d": 2}));
    // It asks for another connection.
    gateway.says(json!({"op": 7, "d": null})).await;
    gateway.dropped().await;

    // The next goes quiet: a heartbeat that is not answered is the last it is trusted with.
    // What it sent before that is not asked for again.
    let mut gateway = stub.connection().await;
    gateway.wrote(3, "3", "71", "two").await;
    gateway.says(hello(1)).await;
    assert_eq!(gateway.hears().await, picked_up(3));
    gateway.dropped().await;

    // The next is closed in a way that can be come back from.
    let mut gateway = stub.connection().await;
    gateway.says(hello(SELDOM)).await;
    assert_eq!(gateway.hears().await, picked_up(3));
    gateway.says(json!({"op": 0, "t": "RESUMED", "s": 4, "d": {}})).await;
    gateway.closes(4000).await;

    // The next is told the session is gone, and starts another.
    let mut gateway = stub.connection().await;
    gateway.says(hello(SELDOM)).await;
    assert_eq!(gateway.hears().await, picked_up(4));
    gateway.says(json!({"op": 9, "d": false})).await;
    gateway.dropped().await;
    let gateway = stub.session("s2").await;

    // And so does one whose session ran out.
    gateway.closes(4009).await;
    let mut gateway = stub.session("s3").await;

    // One that Discord neither gives back nor says is gone is asked for five times, and then let go.
    for _ in 0..5 {
        gateway.closes(4000).await;
        gateway = stub.connection().await;
        gateway.says(hello(SELDOM)).await;
        assert_eq!(gateway.hears().await["d"]["session_id"], "s3");
    }
    gateway.closes(4000).await;
    stub.session("s4").await;
}

#[tokio::test]
async fn no_session_is_started_that_discord_does_not_allow() {
    let org = Org::new().await;
    let stub = Stub::start().await;
    stub.limits.lock().unwrap().push_back(json!({"remaining": 0, "reset_after": 1}));
    let _on = discord(&org, &stub).await;
    // It asked, waited as long as it was told to, and asked again before it connected.
    stub.session("s1").await;
    assert_eq!(*stub.limits.lock().unwrap(), Vec::<Value>::new());
}

#[tokio::test]
async fn a_token_discord_does_not_take_stops_the_bridge() {
    let org = Org::new().await;
    let stub = Stub::start().await;
    let mut on = discord(&org, &stub).await;
    let mut gateway = stub.connection().await;
    gateway.says(json!({"op": 10, "d": {"heartbeat_interval": SELDOM}})).await;
    gateway.hears().await;
    gateway.closes(4004).await;
    let why = tokio::time::timeout(PATIENCE, &mut on.listening).await.expect("it stopped").unwrap();
    assert!(why.contains("token"), "{why}");

    // And so does one that is no longer taken when the bridge asks where to connect.
    on.listening = tokio::spawn(listen(on.chat.bridge.clone()));
    let gateway = stub.session("s1").await;
    stub.limits.lock().unwrap().push_back(json!("not taken"));
    gateway.closes(4009).await;
    let why = tokio::time::timeout(PATIENCE, &mut on.listening).await.expect("it stopped").unwrap();
    assert!(why.contains("token"), "{why}");
}

#[tokio::test]
async fn what_discord_puts_off_is_sent_again_and_what_it_refuses_is_not() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stub = Stub::start().await;
    let on = discord(&org, &stub).await;
    // Linked without a word from Discord, as after a restart: the bot has to ask where to write.
    on.chat.links(&org, "3").await;
    assert_eq!(stub.next().await, ("POST /users/@me/channels".to_owned(), json!({"recipient_id": "3"})));
    stub.posted("900").await;

    on.chat.hears("3", "dig a hole").await;
    stub.answers([
        (429, json!({"message": "You are being rate limited.", "retry_after": 0.001, "global": false})),
        (502, json!("bad gateway")),
    ]);
    answer(&org, &fox, "dug").await;
    for _ in 0..3 {
        assert_eq!(stub.posted("900").await, "**@fox**\ndug");
    }
    // Refused: the next thing Discord gets is the next message.
    stub.answers([(403, json!({"message": "Cannot send messages to this user", "code": 50007}))]);
    for text in ["refused", "and on"] {
        org.say(&fox, "again").await;
        answer(&org, &fox, text).await;
        assert_eq!(stub.posted("900").await, format!("**@fox**\n{text}"));
    }
}
