//! For tests of programs that talk to a switchboard (the runner, the client): a real switchboard, started as a
//! program and spoken to over HTTP and the stream, as those programs speak to one. Only with the `testing` feature.
//!
//! The program is the switchboard's `test-switchboard`, which `just test` in the switchboard's folder builds into its
//! target/debug, or the one HARBOR_TEST_SWITCHBOARD names. Nothing of the switchboard is compiled into a test that
//! uses this. Each server is on an empty database of its own and goes with its last handle; its admin API makes the
//! orgs, people and runners a test starts from.

use futures_util::StreamExt;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

/// How long a test waits for something that should happen.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// The app ID the test issuer's tokens are for.
pub const AUDIENCE: &str = "harbor-test-app";

/// A program the switchboard's workspace built: the one `variable` names, or `name` in its debug build.
fn built(name: &str, variable: &str) -> PathBuf {
    let program = std::env::var_os(variable).map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/debug")
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    });
    assert!(
        program.is_file(),
        "there is no {name} at {}: `just test` in the switchboard's folder builds it, or name one in {variable}",
        program.display()
    );
    program
}

/// A program the tests run as a person would: the one `variable` names, or else `built`, the one cargo built for these
/// tests (`env!("CARGO_BIN_EXE_<name>")`). A release names the files it made (HARBOR_RUNNER, HARBOR_ACP), and its
/// end-to-end tests are then these same tests, run against what people will download.
///
/// A name in `variable` is made absolute, since some tests run it from a folder of their own.
pub fn under_test(variable: &str, built: &str) -> PathBuf {
    let Some(named) = std::env::var_os(variable) else { return built.into() };
    let program = std::path::absolute(&named).unwrap_or_else(|e| panic!("{variable} is not a path: {e}"));
    assert!(program.is_file(), "{variable} names {}, and there is no program there", program.display());
    program
}

/// The `test-switchboard` program: HARBOR_TEST_SWITCHBOARD, or the one in the switchboard's own debug build.
fn program() -> PathBuf {
    built("test-switchboard", "HARBOR_TEST_SWITCHBOARD")
}

/// A turn of the mock harness held open: it types its first word and waits. For a test that must do something while
/// a turn is under way, whatever the speed of the machine. The runner is started with `MOCK_HOLD` set to `path()`,
/// and every turn of its harnesses is held until `release()`; those after it run straight through.
///
/// The file is in the temporary folder, which the harness must see: Seatbelt (a Mac) and `--unrestricted` let it, but
/// bubblewrap gives the harness a /tmp of its own, so a held turn there is never let go.
pub struct Hold(PathBuf);

impl Hold {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let file = std::env::temp_dir().join(format!("harbor-hold-{}-{n}", std::process::id()));
        // One left by an earlier process with this id would let the turn go at once.
        let _ = std::fs::remove_file(&file);
        Self(file)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }

    /// Let the held turn go on, and hold no later one.
    pub fn release(&self) {
        std::fs::write(&self.0, "").expect("the file that lets a held turn go is written");
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The real runner: HARBOR_RUNNER, or the one in the switchboard's own debug build. Its `mock-harness` is beside it,
/// where it looks for it. Building the workspace's tests builds both, since the runner's own tests run them.
pub fn runner_program() -> PathBuf {
    built("runner", "HARBOR_RUNNER")
}

/// A switchboard on a database of its own. Clones are handles to the same one.
#[derive(Clone)]
pub struct TestServer(Arc<Server>);

struct Server {
    url: String,
    admin_token: String,
    issuer: Option<Issuer>,
    /// Held open while the server is wanted: closing it stops the program, which then drops its database.
    input: Mutex<Option<ChildStdin>>,
    child: Mutex<Child>,
}

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.input.lock().unwrap().take());
        let _ = self.child.lock().unwrap().wait();
    }
}

impl TestServer {
    /// A server with no rate limits, so that a test that posts quickly is not refused for it.
    pub async fn start() -> Self {
        Self::with(&[])
    }

    /// A server that trusts a test issuer of its own, for `AUDIENCE`: see `issuer`.
    pub async fn with_oidc() -> Self {
        Self::with(&["--oidc"])
    }

    /// `with_oidc`, on a server that asks for the issuer's word again: every hour for a person, every day for their
    /// runners. See `lapse` and `Org::signed_in`.
    pub async fn with_sessions() -> Self {
        Self::with(&["--sessions"])
    }

    /// Make it as if the issuer last vouched for everyone two days ago. Every open stream is closed for it (code
    /// 4002), which is how a test knows it has happened.
    pub fn lapse(&self) {
        let mut input = self.0.input.lock().unwrap();
        let input = input.as_mut().expect("the server is running");
        input.write_all(b"lapse\n").and_then(|()| input.flush()).expect("the test switchboard is listening");
    }

    /// A server that holds each runner to this rate, written as `<per second>/<burst>`, such as `2/8`.
    pub async fn with_runner_rate(rate: &str) -> Self {
        Self::with(&["--runner-rate", rate])
    }

    /// A server that may call connections at this origin.
    pub async fn calling(origin: &str) -> Self {
        Self::with(&["--calls", origin])
    }

    fn with(args: &[&str]) -> Self {
        let mut child = Command::new(program())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the test switchboard starts");
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let said: Value = serde_json::from_str(&line).unwrap_or_else(|e| {
            panic!("the test switchboard says where it is, not {line:?} ({e}); is `just test-db` up?")
        });
        // Whatever else it prints is read and let go, so that it never waits on a full pipe.
        std::thread::spawn(move || {
            let _ = out.read_to_end(&mut Vec::new());
        });
        let text = |key: &str| said[key].as_str().map(str::to_owned);
        Self(Arc::new(Server {
            url: text("url").unwrap(),
            admin_token: text("admin_token").unwrap(),
            issuer: text("issuer").map(|url| Issuer { url, http: crate::tls::client() }),
            input: Mutex::new(child.stdin.take()),
            child: Mutex::new(child),
        }))
    }

    pub fn url(&self) -> &str {
        &self.0.url
    }

    /// The test issuer this server trusts.
    pub fn issuer(&self) -> &Issuer {
        self.0.issuer.as_ref().expect("this server was started with_oidc")
    }

    pub fn admin(&self) -> Caller {
        Caller::new(self.url(), &self.0.admin_token)
    }

    /// An org on a server started `with_oidc` or `with_sessions`, whose `me` has this email and signed in through
    /// the test issuer. `local` is theirs.
    pub async fn org_signed_in(&self, slug: &str, email: &str) -> Org {
        let id = self.admin().post("/v1/admin/orgs", json!({"slug": slug, "name": slug})).await.ok()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let people = format!("/v1/admin/orgs/{id}/people");
        let made = self.admin().post(&people, json!({"handle": "me", "name": "me", "email": email})).await.ok();
        let none = Caller::new(self.url(), "");
        let id_token = self.issuer().token(email).await;
        let signed_in = none.post("/v1/sign-in", json!({"id_token": id_token})).await.ok();
        let mut org = Org {
            server: self.clone(),
            id,
            me: Caller::new(self.url(), signed_in["token"].as_str().unwrap()),
            me_id: made["id"].as_str().unwrap().to_owned(),
            runner: none,
            runner_id: String::new(),
        };
        (org.runner, org.runner_id) = org.new_runner("local").await;
        org
    }

    /// An org with one person, `me`, and one runner, `local`.
    pub async fn org(&self, slug: &str) -> Org {
        let id = self.admin().post("/v1/admin/orgs", json!({"slug": slug, "name": slug})).await.ok()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let none = Caller::new(self.url(), "");
        let mut org = Org {
            server: self.clone(),
            id,
            me: none.clone(),
            me_id: String::new(),
            runner: none,
            runner_id: String::new(),
        };
        (org.me, org.me_id) = org.person("me").await;
        (org.runner, org.runner_id) = org.new_runner("local").await;
        org
    }
}

/// The test issuer: it signs whatever it is asked to, so a test can sign in as any email. Nothing outside a test may
/// trust it.
pub struct Issuer {
    pub url: String,
    http: reqwest::Client,
}

impl Issuer {
    /// A good ID token for this email.
    pub async fn token(&self, email: &str) -> String {
        let said: Value = self.call("token", json!({"email": email})).await;
        said["id_token"].as_str().unwrap().to_owned()
    }

    /// Play the browser of a sign-in begun from a terminal: `email` signs in and agrees to the code it was shown.
    pub async fn approve(&self, user_code: &str, email: &str) {
        self.call("approve", json!({"user_code": user_code, "email": email})).await;
    }

    /// Have the code of a sign-in begun from a terminal run out, with nobody signed in.
    pub async fn expire(&self, user_code: &str) {
        self.call("expire", json!({"user_code": user_code})).await;
    }

    async fn call(&self, what: &str, body: Value) -> Value {
        let answer = self.http.post(format!("{}/test/{what}", self.url)).json(&body).send().await.unwrap();
        assert!(answer.status().is_success(), "the test issuer refused to {what}: {}", answer.status());
        answer.json().await.unwrap_or(Value::Null)
    }
}

/// The code the test issuer swaps for an ID token for `email`, when shown the verifier of this `code_challenge`. There
/// is no sign-in page: a test that plays the browser makes the code itself.
pub fn code(challenge: &str, email: &str) -> String {
    format!("{challenge}:{email}")
}

/// An org on a test server: one person, `me`, and one runner, `local`, both signed in.
pub struct Org {
    pub server: TestServer,
    pub id: String,
    pub me: Caller,
    pub me_id: String,
    pub runner: Caller,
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
    pub async fn person(&self, handle: &str) -> (Caller, String) {
        let path = format!("/v1/admin/orgs/{}/people", self.id);
        let p = self.server.admin().post(&path, json!({"handle": handle, "name": handle})).await.ok();
        (Caller::new(self.url(), p["token"].as_str().unwrap()), p["id"].as_str().unwrap().to_owned())
    }

    /// Another runner in the org, signed in, and its id. It is `me`'s, as every runner is one person's.
    pub async fn new_runner(&self, name: &str) -> (Caller, String) {
        let r = self
            .server
            .admin()
            .post(&format!("/v1/admin/orgs/{}/runners", self.id), json!({"name": name, "owner": self.me_id}))
            .await
            .ok();
        (Caller::new(self.url(), r["token"].as_str().unwrap()), r["id"].as_str().unwrap().to_owned())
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
        let said = self.say(to, text).await;
        said["body"]["opens"][0]["task"]
            .as_str()
            .unwrap_or_else(|| panic!("the message opened no task: {said}"))
            .to_owned()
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

/// Someone calling the switchboard with a token: every answer as it came, with no retries, for tests that look at
/// the status. Programs call through `crate::Client`.
#[derive(Clone)]
pub struct Caller {
    url: String,
    pub token: String,
    http: reqwest::Client,
}

/// An answer: its status, and its body as JSON (null if it had none).
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

impl Reply {
    /// The body of an answer that must have succeeded.
    #[track_caller]
    pub fn ok(self) -> Value {
        assert!((200..300).contains(&self.status), "expected success, got {} {}", self.status, self.body);
        self.body
    }
}

impl Caller {
    pub fn new(url: &str, token: &str) -> Self {
        Self { url: url.to_owned(), token: token.to_owned(), http: crate::tls::client() }
    }

    pub async fn get(&self, path: &str) -> Reply {
        self.send(self.http.get(format!("{}{path}", self.url))).await
    }

    pub async fn post(&self, path: &str, body: Value) -> Reply {
        self.send(self.http.post(format!("{}{path}", self.url)).json(&body)).await
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Reply {
        let answer = request.bearer_auth(&self.token).send().await.expect("the switchboard answers");
        let status = answer.status().as_u16();
        let text = answer.text().await.unwrap_or_default();
        Reply { status, body: serde_json::from_str(&text).unwrap_or(Value::Null) }
    }

    /// The org's stream from after `after`, or from now, open as this caller for as long as it is held, with its
    /// hello read.
    pub async fn stream(&self, after: Option<i64>) -> Stream {
        let it = crate::Client::new(&self.url, &self.token, None);
        Self::reading(it.stream(after).await.expect("the stream opens")).await
    }

    /// `stream`, opened as a runner that says it starts its harnesses on API keys alone while it is open to the org.
    pub async fn stream_keys_only(&self, after: Option<i64>) -> Stream {
        let it = crate::Client::new(&self.url, &self.token, None);
        Self::reading(it.stream_keys_only(after).await.expect("the stream opens")).await
    }

    /// `stream` from now, opened as a runner that says what an API key for it is sealed to.
    pub async fn stream_with_lock(&self, lock: &crate::sealed::Lock) -> Stream {
        let it = crate::Client::new(&self.url, &self.token, None);
        Self::reading(it.stream_with_lock(None, lock.public()).await.expect("the stream opens")).await
    }

    async fn reading(mut ws: crate::Stream) -> Stream {
        let (tx, frames) = tokio::sync::mpsc::unbounded_channel();
        // Read all the while, not only when the test asks for a frame: the socket answers a ping when it is read, and
        // a test busy elsewhere for longer than the server waits would have its stream closed under it.
        let reader = tokio::spawn(async move {
            while let Some(frame) = ws.next().await {
                let frame = match frame {
                    Ok(Message::Text(t)) => Ok(t.to_string()),
                    Ok(_) => continue,
                    // Passed on, so the test fails saying why rather than only that the stream ended.
                    Err(e) => Err(e.to_string()),
                };
                if tx.send(frame).is_err() {
                    break;
                }
            }
        });
        let mut stream = Stream { frames, reader, hello: 0, protocol: 0 };
        let hello = stream.next().await;
        assert_eq!(hello["kind"], "hello", "a stream starts with hello, got {hello}");
        stream.hello = hello["seq"].as_i64().expect("hello carries the space's seq");
        stream.protocol = hello["protocol"].as_i64().expect("hello carries the protocol's version");
        stream
    }
}

/// The org's stream, read a frame at a time. It is closed when dropped.
pub struct Stream {
    /// The text frames, in order, as a task that reads the socket all the while passes them on.
    frames: tokio::sync::mpsc::UnboundedReceiver<Result<String, String>>,
    reader: tokio::task::JoinHandle<()>,
    /// The org's seq when the stream opened.
    pub hello: i64,
    /// The version of the protocol the server said it speaks.
    pub protocol: i64,
}

impl Stream {
    /// The next frame. The test fails if none comes within `PATIENCE`.
    pub async fn next(&mut self) -> Value {
        self.within(PATIENCE).await.expect("the stream went quiet")
    }

    /// The next frame, if one comes within `wait`.
    pub async fn within(&mut self, wait: Duration) -> Option<Value> {
        let frame = tokio::time::timeout(wait, self.frames.recv()).await.ok()?.expect("the stream stays open");
        let frame = frame.unwrap_or_else(|e| panic!("the stream is readable: {e}"));
        Some(serde_json::from_str(&frame).expect("every frame is JSON"))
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

impl Drop for Stream {
    fn drop(&mut self) {
        // The socket goes with the task that reads it.
        self.reader.abort();
    }
}
