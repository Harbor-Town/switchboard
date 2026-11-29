//! For tests: a real switchboard on an empty database of its own, and helpers to make an org in it and call it as anyone.
//!
//! The schema is applied once, to a template database named after a hash of the migrations. Each server gets a copy
//! of it, which Postgres makes in milliseconds, so every test starts from an empty switchboard and tests run in
//! parallel. The copy is dropped with the last handle to the server.
//!
//! The server runs on a runtime of its own, not the test's, and that runtime is shut down before the database is
//! dropped. Dropping blocks the test's thread. On a test runtime with one thread that froze a server sharing it with
//! connections to Postgres half opened, and Postgres holds every `DROP DATABASE` in the cluster until such a
//! connection finishes or its 60 seconds to sign in run out.
//!
//! Postgres comes from SB_TEST_POSTGRES, without a database name (default: the `just db` container).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection};
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use uuid::Uuid;

/// How long a test waits for anything before it fails.
pub const PATIENCE: Duration = Duration::from_secs(20);

const ADMIN_TOKEN: &str = "test-admin";

fn postgres() -> String {
    std::env::var("SB_TEST_POSTGRES").unwrap_or("postgres://harbor:harbor@127.0.0.1:54329".into())
}

async fn admin_connection() -> AsyncPgConnection {
    let url = format!("{}/postgres", postgres());
    AsyncPgConnection::establish(&url).await.unwrap_or_else(|e| panic!("tests need Postgres at {url} (start it with `just db`): {e}"))
}

#[derive(diesel::QueryableByName)]
struct Name {
    #[diesel(sql_type = diesel::sql_types::Text)]
    datname: String,
}

/// A new database, copied from the template for the current migrations, which is made first if there is none yet.
async fn fresh_database() -> String {
    let mut c = admin_connection().await;
    let hash = Sha256::digest(crate::db::MIGRATIONS.iter().map(|(_, sql)| *sql).collect::<String>());
    let template = format!("sb_template_{}", &format!("{hash:x}")[..16]);
    // nextest runs each test in a process of its own, and they start together: one makes the template, the rest wait.
    c.batch_execute("SELECT pg_advisory_lock(7306002)").await.unwrap();
    let names: Vec<Name> = diesel::sql_query("SELECT datname FROM pg_database WHERE datname LIKE 'sb\\_template\\_%'").load(&mut c).await.unwrap();
    if !names.iter().any(|n| n.datname == template) {
        // Templates for older migrations are no use to anyone now.
        for old in &names {
            c.batch_execute(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", old.datname)).await.unwrap();
        }
        c.batch_execute(&format!("CREATE DATABASE {template}")).await.unwrap();
        crate::db::migrate(&format!("{}/{template}", postgres())).await.expect("the migrations apply to an empty database");
    }
    c.batch_execute("SELECT pg_advisory_unlock(7306002)").await.unwrap();

    let name = format!("sb_test_{}", Uuid::new_v4().simple());
    // A copy cannot start while a connection to the template is still closing, as the migration's may be.
    for attempt in 0.. {
        match c.batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {template}")).await {
            Ok(()) => break,
            Err(e) if attempt < 50 && e.to_string().contains("being accessed by other users") => tokio::time::sleep(Duration::from_millis(50)).await,
            Err(e) => panic!("could not copy the template database: {e}"),
        }
    }
    name
}

/// A switchboard on a database of its own. Clones are handles to the same one.
#[derive(Clone)]
pub struct TestServer(Arc<Server>);

struct Server {
    url: String,
    database_url: String,
    database: String,
    limits: crate::limit::Limits,
    accounts: Accounts,
    instances: Mutex<Vec<Instance>>,
}

/// The settings for signing in: the issuer a server trusts, if any, and the web origins it lets call it.
#[derive(Clone, Default)]
struct Accounts {
    oidc: Option<crate::OidcConfig>,
    origins: Vec<String>,
}

/// One running switchboard: how to stop it, and the thread its runtime is on.
struct Instance {
    stop: tokio::sync::oneshot::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        // The servers go first, and with them their connections to the database.
        for instance in self.instances.lock().unwrap().drain(..) {
            let _ = instance.stop.send(());
            let _ = instance.thread.join();
        }
        let database = self.database.clone();
        // Drop cannot await, so the database is dropped from a thread with a runtime of its own. FORCE is for a pool
        // the test itself still holds.
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let _ = admin_connection().await.batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)")).await;
            })
        })
        .join();
    }
}

/// Start a switchboard on this database, on a thread and runtime of its own. Gives its address.
fn instance(database_url: &str, limits: crate::limit::Limits, accounts: Accounts) -> (String, Instance) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let cfg = crate::Config { database_url: database_url.into(), admin_token: ADMIN_TOKEN.into(), pool: 8, limits, oidc: accounts.oidc, allowed_origins: accounts.origins };
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            tokio::select! {
                served = crate::serve(listener, cfg) => served.expect("the switchboard runs"),
                _ = stopped => {}
            }
        });
        runtime.shutdown_timeout(Duration::from_secs(2));
    });
    (url, Instance { stop, thread })
}

impl TestServer {
    /// A server with no rate limits, so that a test that posts quickly is not refused for it.
    pub async fn start() -> Self {
        Self::with_limits(crate::limit::Limits::off()).await
    }

    pub async fn with_limits(limits: crate::limit::Limits) -> Self {
        Self::with(limits, Accounts::default()).await
    }

    /// A server that trusts this issuer's ID tokens for this audience and lets pages at `origins` call it.
    pub async fn with_oidc(issuer: &str, audience: &str, amr: Option<&str>, origins: &[&str]) -> Self {
        let oidc = crate::OidcConfig { issuer: issuer.into(), audience: audience.into(), amr: amr.map(Into::into) };
        Self::with(crate::limit::Limits::off(), Accounts { oidc: Some(oidc), origins: origins.iter().map(|o| (*o).into()).collect() }).await
    }

    async fn with(limits: crate::limit::Limits, accounts: Accounts) -> Self {
        let database = fresh_database().await;
        let database_url = format!("{}/{database}", postgres());
        let (url, first) = instance(&database_url, limits.clone(), accounts.clone());
        Self(Arc::new(Server { url, database_url, database, limits, accounts, instances: Mutex::new(vec![first]) }))
    }

    pub fn url(&self) -> &str {
        &self.0.url
    }

    /// Start another instance on the same database, as a second server behind a load balancer, and give its address.
    pub async fn another(&self) -> String {
        let (url, another) = instance(&self.0.database_url, self.0.limits.clone(), self.0.accounts.clone());
        self.0.instances.lock().unwrap().push(another);
        url
    }

    pub fn admin(&self) -> Client {
        Client::new(self.url(), ADMIN_TOKEN)
    }

    /// A pool on this server's database, for looking at what was stored.
    pub fn pool(&self) -> crate::db::Pool {
        crate::db::pool(&self.0.database_url, 2).unwrap()
    }

    /// An org with one person, `me`, and one runner, `local`.
    pub async fn org(&self, slug: &str) -> Org {
        let id = self.admin().post("/v1/admin/orgs", json!({"slug": slug, "name": slug})).await.ok()["id"].as_str().unwrap().to_owned();
        let none = Client::new(self.url(), "");
        let mut org = Org { server: self.clone(), id, me: none.clone(), me_id: String::new(), runner: none, runner_id: String::new() };
        (org.me, org.me_id) = org.person("me").await;
        (org.runner, org.runner_id) = org.new_runner("local").await;
        org
    }
}

/// An org on a test server: one person, `me`, and one runner, `local`, both signed in.
pub struct Org {
    pub server: TestServer,
    pub id: String,
    pub me: Client,
    pub me_id: String,
    pub runner: Client,
    pub runner_id: String,
}

impl Org {
    /// A server of its own with one org on it. The usual start of a test.
    pub async fn new() -> Self {
        TestServer::start().await.org("acme").await
    }

    pub fn url(&self) -> &str {
        self.server.url()
    }

    /// Another person in the org, signed in, and their id.
    pub async fn person(&self, handle: &str) -> (Client, String) {
        let p = self.server.admin().post(&format!("/v1/admin/orgs/{}/people", self.id), json!({"handle": handle, "name": handle})).await.ok();
        (Client::new(self.url(), p["token"].as_str().unwrap()), p["id"].as_str().unwrap().to_owned())
    }

    /// Another runner in the org, signed in, and its id.
    pub async fn new_runner(&self, name: &str) -> (Client, String) {
        let r = self.server.admin().post(&format!("/v1/admin/orgs/{}/runners", self.id), json!({"name": name})).await.ok();
        (Client::new(self.url(), r["token"].as_str().unwrap()), r["id"].as_str().unwrap().to_owned())
    }

    /// An agent that `me` owns and `local` hosts, named after its handle. Gives its id.
    pub async fn agent(&self, handle: &str) -> String {
        self.agent_with(json!({"handle": handle})).await.ok()["id"].as_str().unwrap().to_owned()
    }

    /// `me` makes an agent from these fields, over the defaults: named after its handle and hosted on `local`.
    pub async fn agent_with(&self, fields: Value) -> Reply {
        let mut body = json!({"name": fields["handle"], "runner": self.runner_id});
        body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        self.me.post("/v1/agents", body).await
    }

    /// `me` says `text` to `to` in their direct conversation. Gives the stored event.
    pub async fn say(&self, to: &str, text: &str) -> Value {
        self.me.post("/v1/messages", json!({"to": [to], "text": text})).await.ok()
    }

    /// `me` asks agent `to` something. Gives the task that opened.
    pub async fn ask(&self, to: &str, text: &str) -> String {
        opened(&self.say(to, text).await)
    }

    /// The whole log, as `me` reads it.
    pub async fn log(&self) -> Vec<Value> {
        self.me.get("/v1/events?after=0&limit=1000").await.ok()["events"].as_array().unwrap().clone()
    }

    /// A task as the switchboard has it now.
    pub async fn task(&self, id: &str) -> Value {
        self.me.get(&format!("/v1/tasks/{id}")).await.ok()
    }
}

/// What the switchboard answered.
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
    /// The Retry-After header, on a 429.
    pub retry_after: Option<String>,
}

impl Reply {
    /// The body of an answer that must have succeeded.
    #[track_caller]
    pub fn ok(self) -> Value {
        assert!((200..300).contains(&self.status), "expected success, got {} {}", self.status, self.body);
        self.body
    }

    /// The reason given by an answer that must have failed with this status.
    #[track_caller]
    pub fn fails(self, status: u16) -> String {
        assert_eq!(self.status, status, "expected {status}, got {} {}", self.status, self.body);
        self.body["error"].as_str().unwrap_or_default().to_owned()
    }
}

/// The API, as whoever holds one token.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    pub url: String,
    pub token: String,
}

impl Client {
    pub fn new(url: &str, token: &str) -> Self {
        Self { http: reqwest::Client::new(), url: url.into(), token: token.into() }
    }

    async fn send(r: reqwest::RequestBuilder) -> Reply {
        let r = r.send().await.expect("the switchboard answers");
        let status = r.status().as_u16();
        let retry_after = r.headers().get("retry-after").map(|v| v.to_str().unwrap().to_owned());
        Reply { status, body: r.json().await.unwrap_or(Value::Null), retry_after }
    }

    pub async fn get(&self, path: &str) -> Reply {
        Self::send(self.http.get(format!("{}{path}", self.url)).bearer_auth(&self.token)).await
    }

    pub async fn post(&self, path: &str, body: Value) -> Reply {
        Self::send(self.http.post(format!("{}{path}", self.url)).bearer_auth(&self.token).json(&body)).await
    }

    pub async fn put(&self, path: &str, body: Value) -> Reply {
        Self::send(self.http.put(format!("{}{path}", self.url)).bearer_auth(&self.token).json(&body)).await
    }

    pub async fn delete(&self, path: &str) -> Reply {
        Self::send(self.http.delete(format!("{}{path}", self.url)).bearer_auth(&self.token)).await
    }

    /// The org's stream from after `after`, or from now, with its hello read.
    pub async fn stream(&self, after: Option<i64>) -> Stream {
        self.try_stream(after).await.unwrap_or_else(|status| panic!("the stream did not open: {status}"))
    }

    /// The stream, or the status it was refused with.
    pub async fn try_stream(&self, after: Option<i64>) -> Result<Stream, u16> {
        let after = after.map(|n| format!("?after={n}")).unwrap_or_default();
        let mut req = format!("{}/v1/stream{after}", self.url.replacen("http", "ws", 1)).into_client_request().unwrap();
        req.headers_mut().insert("authorization", format!("Bearer {}", self.token).parse().unwrap());
        let ws = match tokio_tungstenite::connect_async(req).await {
            Ok((ws, _)) => ws,
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) => return Err(r.status().as_u16()),
            Err(e) => panic!("the stream could not connect: {e}"),
        };
        let mut s = Stream { ws, hello: 0 };
        let hello = s.next().await;
        assert_eq!(hello["kind"], "hello", "a stream starts with hello, got {hello}");
        s.hello = hello["seq"].as_i64().unwrap();
        Ok(s)
    }
}

pub struct Stream {
    ws: tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    /// The org's seq when the stream opened.
    pub hello: i64,
}

impl Stream {
    /// The next frame. The test fails if none comes within `PATIENCE`.
    pub async fn next(&mut self) -> Value {
        self.within(PATIENCE).await.expect("the stream went quiet")
    }

    /// The next frame, if one comes within `wait`.
    pub async fn within(&mut self, wait: Duration) -> Option<Value> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let frame = tokio::time::timeout_at(deadline, self.ws.next()).await.ok()?;
            // Anything else is skipped. A ping is answered by the socket itself, on the next read, as for every client.
            if let Message::Text(t) = frame.expect("the stream stays open").expect("the stream is readable") {
                return Some(serde_json::from_str(&t).expect("every frame is JSON"));
            }
        }
    }

    /// Wait for the server to close the stream, skipping frames until it does. Gives the close code and reason.
    pub async fn closed(&mut self) -> (u16, String) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            match tokio::time::timeout_at(deadline, self.ws.next()).await.expect("the stream stayed open") {
                Some(Ok(Message::Close(Some(f)))) => return (f.code.into(), f.reason.to_string()),
                Some(Ok(Message::Close(None))) | None => return (0, String::new()),
                Some(Ok(_)) => {}
                Some(Err(e)) => panic!("the stream broke instead of closing: {e}"),
            }
        }
    }

    /// The first frame that `want` accepts. Those before it are skipped.
    pub async fn until(&mut self, want: impl Fn(&Value) -> bool) -> Value {
        loop {
            let e = self.next().await;
            if want(&e) {
                return e;
            }
        }
    }

    /// The message that closes this task: the reply to it.
    pub async fn reply_to(&mut self, task: &str) -> Value {
        self.until(|e| e["kind"] == "message" && e["body"]["closes"] == task).await
    }
}

/// The task a message opened for the first agent it was addressed to.
#[track_caller]
pub fn opened(message: &Value) -> String {
    message["body"]["opens"][0]["task"].as_str().unwrap_or_else(|| panic!("the message opened no task: {message}")).to_owned()
}
