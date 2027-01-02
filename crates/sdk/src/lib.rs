//! What every Harbor client does the same way: the runner, harbor-acp and the `harbor` command line.
//!
//! - A request refused with 429 is sent again after the wait the switchboard names, a few times. The switchboard
//!   refuses such a request before it does anything, so sending it again cannot do it twice.
//! - A token the switchboard refuses (401, or a stream closed with 4001) is looked for again in the saved file it
//!   came from, where `harbor rotate` saves the new one. A client that finds a different one there carries on with it.
//!
//! A client acts on the status of an answer, never on its words. The words are kept only to show a person.

pub mod commands;
pub mod keys;
pub mod latest;
pub mod sealed;
pub mod secret;
pub mod service;
pub mod settings;
pub mod shell;
pub mod signin;
#[cfg(feature = "testing")]
pub mod testing;
pub mod tls;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::Value;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{self, Message};

/// The version of the protocol this build speaks: the one PROTOCOL.md describes. A switchboard says its own in
/// `GET /v1/version` and in `hello`. It goes up only when a client written for the one before would stop working.
pub const PROTOCOL: u32 = 1;

/// The version of this build. The switchboard, the runner and the SDK are built together and share it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The stream to a switchboard.
pub type Stream = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// How many times a request is sent before a 429 is given back to the caller.
const TRIES: u32 = 5;
/// The longest a client waits between tries, whatever the switchboard asks for.
const LONGEST_WAIT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub enum Error {
    /// The switchboard refused the token: it is unknown, was revoked, or expired. Holds the switchboard's reason.
    Refused(String),
    /// The token is good, and the switchboard is waiting on its issuer's word for whoever holds it (`"needs":
    /// "proof"`, or close code 4002). Nothing is wrong with the token: it works again when that person's app next
    /// shows the issuer's word, so this is waited out and never a reason to throw the token away.
    Waiting(String),
    /// Any other answer that is not a success: the status, and the switchboard's one line of why.
    Status(u16, String),
    /// The request did not reach the switchboard, or its answer did not come back.
    Transport(reqwest::Error),
    /// The stream could not be opened.
    Stream(Box<tungstenite::Error>),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Refused(why) => write!(f, "the switchboard refused the token: {why}"),
            Error::Waiting(why) => write!(f, "the switchboard is waiting on the issuer: {why}"),
            Error::Status(status, why) => write!(f, "{status} {why}"),
            Error::Transport(e) => write!(f, "could not reach the switchboard (is it running?): {e}"),
            Error::Stream(e) => write!(f, "could not open the stream: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Refused(_) | Error::Waiting(_) => Some(401),
            Error::Status(s, _) => Some(*s),
            _ => None,
        }
    }
}

/// How long to wait before a request refused with 429 is sent again: what `Retry-After` says in seconds, or a
/// second, and never longer than `LONGEST_WAIT`.
fn wait(retry_after: Option<&str>) -> Duration {
    retry_after
        .and_then(|s| s.trim().parse().ok())
        .map_or(Duration::from_secs(1), Duration::from_secs)
        .clamp(Duration::from_millis(100), LONGEST_WAIT)
}

/// Send a request and read its answer. One refused with 429 is sent again after the wait asked for, up to `TRIES`
/// times in all; clients that were refused together are spread out a little so they do not return together.
pub async fn send(r: reqwest::RequestBuilder) -> Result<Value, Error> {
    send_up_to(r, TRIES).await
}

async fn send_up_to(r: reqwest::RequestBuilder, tries: u32) -> Result<Value, Error> {
    let mut next = Some(r);
    let mut sent = 0;
    loop {
        let r = next.take().expect("there is a request to send");
        // A request whose body cannot be copied is sent once.
        next = r.try_clone();
        let answer = r.send().await.map_err(Error::Transport)?;
        sent += 1;
        let status = answer.status().as_u16();
        let retry_after = answer.headers().get("retry-after").and_then(|v| v.to_str().ok()).map(str::to_owned);
        let body: Value = answer.json().await.unwrap_or(Value::Null);
        let why = body["error"].as_str().unwrap_or_default().to_owned();
        match status {
            200..=299 => return Ok(body),
            401 => return Err(refusal(&body)),
            429 if sent < tries && next.is_some() => {
                let spread = Duration::from_millis(
                    u64::from(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.subsec_millis()),
                    ) % 250,
                );
                tokio::time::sleep(wait(retry_after.as_deref()) + spread).await;
            }
            _ => return Err(Error::Status(status, why)),
        }
    }
}

/// Text from a server or an agent, for a terminal: without the characters that would do something to it. An agent
/// repeats what it read, and what it read can be anyone's; an organization is called what its admin likes.
pub fn shown(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

/// Whether this is written as the switchboard writes an id.
pub fn reads_as_id(said: &str) -> bool {
    let dash = |i| matches!(i, 8 | 13 | 18 | 23);
    said.len() == 36 && said.bytes().enumerate().all(|(i, b)| if dash(i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// Whether someone means this one by what they typed: `id`, or what it is called. What reads as an id is one and
/// nothing else, so nothing can be given a name that is another's id and be taken for it.
pub fn means(said: &str, id: &Value, called: &Value) -> bool {
    if reads_as_id(said) { id.as_str().is_some_and(|id| id.eq_ignore_ascii_case(said)) } else { *called == *said }
}

/// The one of these that someone means by what they typed: its id, or what it is called, which is under `alias`.
pub fn meant<'a>(all: impl IntoIterator<Item = &'a Value>, alias: &str, said: &str) -> Option<&'a Value> {
    all.into_iter().find(|it| means(said, &it["id"], &it[alias]))
}

/// The saved file, or nothing if it is missing or not JSON.
pub fn read_saved(file: &Path) -> Value {
    std::fs::read_to_string(file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

/// How long a request may take before its connection is taken to be dead.
const ANSWERS_IN: Duration = Duration::from_secs(60);

/// How long a stream may be quiet: 30 seconds, or the milliseconds in HARBOR_QUIET_MS, which the tests shorten. The
/// switchboard pings every 10, so one that is quiet for longer is dead, and nobody says so after a computer slept or
/// changed networks.
fn quiet() -> Duration {
    std::env::var("HARBOR_QUIET_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(Duration::from_secs(30), Duration::from_millis)
}

fn requests() -> reqwest::Client {
    tls::http().timeout(ANSWERS_IN).build().expect("an HTTP client with a TLS setting already made")
}

/// A switchboard, and the token to call it with. Clones share the token, so one that finds a new token gives it to all.
#[derive(Clone)]
pub struct Client {
    http: Arc<Mutex<reqwest::Client>>,
    url: String,
    token: Arc<Mutex<String>>,
    /// The file the token came from and its key there, read again when the token is refused. None when the token
    /// was given some other way, such as in a variable.
    saved: Option<(PathBuf, &'static str)>,
}

impl Client {
    /// `saved` is the file the token was read from and its key there (`person_token` or `runner_token`), if it was.
    pub fn new(url: &str, token: &str, saved: Option<(PathBuf, &'static str)>) -> Self {
        Self {
            http: Arc::new(Mutex::new(requests())),
            url: url.trim_end_matches('/').to_owned(),
            token: Arc::new(Mutex::new(token.to_owned())),
            saved,
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    fn http(&self) -> reqwest::Client {
        self.http.lock().unwrap().clone()
    }

    /// The next frame of a stream this opened, or why there will be none: another is to be opened then.
    pub async fn heard(&self, stream: &mut Stream) -> Result<Message, String> {
        match tokio::time::timeout(quiet(), stream.next()).await {
            Ok(Some(frame)) => frame.map_err(|e| e.to_string()),
            Ok(None) => Err("the switchboard closed the stream".into()),
            Err(_) => {
                // The connections kept for the next request are as dead as this one.
                *self.http.lock().unwrap() = requests();
                Err("the switchboard went quiet".into())
            }
        }
    }

    pub fn token(&self) -> String {
        self.token.lock().unwrap().clone()
    }

    /// Use this token from now on, in every clone: a new one made to replace one close to expiring.
    pub fn set_token(&self, token: &str) {
        *self.token.lock().unwrap() = token.to_owned();
    }

    /// Whether a refused token could ever be replaced: whether it came from a saved file.
    pub fn can_renew(&self) -> bool {
        self.saved.is_some()
    }

    /// The token `refused` was turned down. True if there is another to try: one a clone already swapped in, or a
    /// different one in the saved file, which then replaces it.
    pub fn renew(&self, refused: &str) -> bool {
        let mut token = self.token.lock().unwrap();
        if *token != refused {
            return true;
        }
        let Some((file, key)) = &self.saved else { return false };
        match read_saved(file)[*key].as_str() {
            Some(new) if new != refused => {
                *token = new.to_owned();
                true
            }
            _ => false,
        }
    }

    /// Send the request `make` builds, with the token. If the token is refused and there is a new one, once more with it.
    async fn call(&self, make: impl Fn() -> reqwest::RequestBuilder, tries: u32) -> Result<Value, Error> {
        let mut renewed = false;
        loop {
            let token = self.token();
            match send_up_to(make().bearer_auth(&token), tries).await {
                Err(Error::Refused(_)) if !renewed && self.renew(&token) => renewed = true,
                answer => return answer,
            }
        }
    }

    pub async fn get(&self, path: &str) -> Result<Value, Error> {
        self.call(|| self.http().get(format!("{}{path}", self.url)), TRIES).await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, Error> {
        self.call(|| self.http().post(format!("{}{path}", self.url)).json(body), TRIES).await
    }

    pub async fn put(&self, path: &str, body: &Value) -> Result<Value, Error> {
        self.call(|| self.http().put(format!("{}{path}", self.url)).json(body), TRIES).await
    }

    pub async fn delete(&self, path: &str) -> Result<Value, Error> {
        self.call(|| self.http().delete(format!("{}{path}", self.url)), TRIES).await
    }

    /// Post without trying again after a 429.
    pub async fn post_once(&self, path: &str, body: &Value) -> Result<Value, Error> {
        self.call(|| self.http().post(format!("{}{path}", self.url)).json(body), 1).await
    }

    /// Open the org's stream, from after this seq, or from now.
    pub async fn stream(&self, after: Option<i64>) -> Result<Stream, Error> {
        self.open(after.map(|n| format!("?after={n}")).unwrap_or_default()).await
    }

    /// Open the org's stream as a runner that, while it is open to the org, starts a harness on an API key alone
    /// (`keys_only` in PROTOCOL.md). Only a runner that does may say so: the switchboard takes its word.
    pub async fn stream_keys_only(&self, after: Option<i64>) -> Result<Stream, Error> {
        self.open(format!("?keys_only=true{}", after.map(|n| format!("&after={n}")).unwrap_or_default())).await
    }

    /// The same, and say what an API key for this runner is sealed to (`sealed::Lock`). A switchboard from before that
    /// passes it over.
    pub async fn stream_with_lock(&self, after: Option<i64>, lock: &str) -> Result<Stream, Error> {
        let after = after.map(|n| format!("&after={n}")).unwrap_or_default();
        self.open(format!("?keys_only=true&lock={lock}{after}")).await
    }

    async fn open(&self, query: String) -> Result<Stream, Error> {
        let stream = |e| Error::Stream(Box::new(e));
        // The token goes in a header. In the address it would be written to the access logs on the way.
        let mut req =
            format!("{}/v1/stream{query}", self.url.replacen("http", "ws", 1)).into_client_request().map_err(stream)?;
        let bearer = format!("Bearer {}", self.token()).parse().map_err(
            |e: tungstenite::http::header::InvalidHeaderValue| stream(tungstenite::Error::HttpFormat(e.into())),
        )?;
        req.headers_mut().insert("authorization", bearer);
        let opened = tokio::time::timeout(ANSWERS_IN, tls::connect(req)).await;
        match opened.unwrap_or_else(|_| Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into())) {
            Ok((ws, _)) => Ok(ws),
            Err(tungstenite::Error::Http(r)) if r.status() == 401 => {
                let body: Value =
                    r.body().as_deref().and_then(|b| serde_json::from_slice(b).ok()).unwrap_or(Value::Null);
                Err(refusal(&body))
            }
            Err(e) => Err(stream(e)),
        }
    }
}

/// What a 401's body says: the token is turned down, or it is good and the issuer's word is what is missing.
fn refusal(body: &Value) -> Error {
    let why = body["error"].as_str().unwrap_or_default().to_owned();
    if body["needs"] == "proof" { Error::Waiting(why) } else { Error::Refused(why) }
}

/// If this frame closes the stream over its token, what it says: `Refused` when the token was revoked or expired
/// (code 4001), `Waiting` when the token is good and the issuer's word for its holder ran out (code 4002).
pub fn refused(frame: &Message) -> Option<Error> {
    let Message::Close(Some(close)) = frame else { return None };
    match u16::from(close.code) {
        4001 => Some(Error::Refused(close.reason.to_string())),
        4002 => Some(Error::Waiting(close.reason.to_string())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    const ONE: &str = "0199f0aa-0000-7000-8000-00000000000a";

    #[rstest]
    #[case::its_name("fox", Some(1))]
    #[case::its_id(ONE, Some(1))]
    #[case::its_id_in_capitals(&ONE.to_uppercase(), Some(1))]
    #[case::an_id_that_is_only_anothers_name("0199f0aa-0000-7000-8000-00000000000b", None)]
    fn an_id_is_never_taken_for_a_name(#[case] said: &str, #[case] want: Option<usize>) {
        let all = [
            json!({"id": "0", "handle": ONE}),
            json!({"id": ONE, "handle": "fox"}),
            json!({"id": "2", "handle": "0199f0aa-0000-7000-8000-00000000000b"}),
        ];
        assert_eq!(meant(&all, "handle", said), want.map(|i| &all[i]));
    }

    #[rstest]
    #[case::what_it_says(Some("3"), 3000)]
    #[case::nothing_said(None, 1000)]
    #[case::not_a_number(Some("soon"), 1000)]
    #[case::a_date_is_not_read(Some("Wed, 21 Oct 2026 07:28:00 GMT"), 1000)]
    #[case::never_longer_than_the_longest(Some("3600"), 10_000)]
    #[case::never_at_once(Some("0"), 100)]
    fn how_long_to_wait_after_a_429(#[case] retry_after: Option<&str>, #[case] ms: u64) {
        assert_eq!(wait(retry_after), Duration::from_millis(ms));
    }

    /// A server that gives these answers in turn, one to a connection, and counts the requests it got.
    async fn server(answers: Vec<&'static str>) -> (String, Arc<Mutex<usize>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let got = Arc::new(Mutex::new(0));
        let count = got.clone();
        tokio::spawn(async move {
            for answer in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                *count.lock().unwrap() += 1;
                let _ = socket.write_all(answer.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (url, got)
    }

    const OK: &str = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{\"ok\":true}";
    const SLOW_DOWN: &str = "HTTP/1.1 429 Too Many Requests\r\nretry-after: 0\r\ncontent-type: application/json\r\ncontent-length: 29\r\nconnection: close\r\n\r\n{\"error\":\"too many requests\"}";
    const NO: &str = "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: 19\r\nconnection: close\r\n\r\n{\"error\":\"revoked\"}";
    const WAIT: &str = "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: 38\r\nconnection: close\r\n\r\n{\"error\":\"not lately\",\"needs\":\"proof\"}";
    const CONFLICT: &str = "HTTP/1.1 409 Conflict\r\ncontent-type: application/json\r\ncontent-length: 18\r\nconnection: close\r\n\r\n{\"error\":\"closed\"}";

    #[tokio::test]
    async fn a_request_refused_with_429_is_sent_again_until_it_is_taken() {
        let (url, got) = server(vec![SLOW_DOWN, SLOW_DOWN, OK]).await;
        let c = Client::new(&url, "t", None);
        assert_eq!(c.post("/v1/messages", &serde_json::json!({"text": "hi"})).await.unwrap()["ok"], true);
        assert_eq!(*got.lock().unwrap(), 3);
    }

    #[tokio::test]
    async fn a_request_is_not_sent_for_ever() {
        let (url, got) = server(vec![SLOW_DOWN; 10]).await;
        let e = Client::new(&url, "t", None).get("/v1/me").await.unwrap_err();
        assert_eq!((e.status(), *got.lock().unwrap()), (Some(429), TRIES as usize));
    }

    #[tokio::test]
    async fn a_request_sent_once_is_sent_once() {
        let (url, got) = server(vec![SLOW_DOWN, OK]).await;
        let e = Client::new(&url, "t", None).post_once("/v1/tasks/t/deltas", &serde_json::json!({})).await.unwrap_err();
        assert_eq!((e.status(), *got.lock().unwrap()), (Some(429), 1));
    }

    /// Only 429 means "not done, send it again". Anything else may have been done, or never will be.
    #[tokio::test]
    async fn no_other_answer_is_sent_again() {
        let (url, got) = server(vec![CONFLICT, OK]).await;
        let e = Client::new(&url, "t", None).post("/v1/messages", &serde_json::json!({})).await.unwrap_err();
        assert_eq!((e.to_string().as_str(), *got.lock().unwrap()), ("409 closed", 1));
    }

    #[tokio::test]
    async fn a_request_that_does_not_arrive_is_not_sent_again() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert!(matches!(Client::new(&url, "t", None).get("/v1/me").await, Err(Error::Transport(_))));
    }

    fn saved_file(name: &str) -> PathBuf {
        let file = std::env::temp_dir().join(format!("harbor-sdk-{name}-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        file
    }

    #[test]
    fn a_refused_token_is_swapped_for_a_new_one_in_the_saved_file() {
        let file = saved_file("renew");
        let c = Client::new("http://x", "old", Some((file.clone(), "runner_token")));
        assert!(!c.renew("old"), "no file yet");
        std::fs::write(&file, r#"{"runner_token": "old", "person_token": "other"}"#).unwrap();
        assert!(!c.renew("old"), "the file still holds the refused one, and another holder's token is not taken");
        std::fs::write(&file, r#"{"runner_token": "new"}"#).unwrap();
        assert!(c.renew("old"));
        assert_eq!(c.token(), "new");
        assert!(c.clone().renew("old"), "a clone refused with the old token tries the one already swapped in");
        assert!(!c.renew("new"), "and the new one refused in turn has nothing after it");
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn a_token_that_came_from_no_file_is_never_swapped() {
        let c = Client::new("http://x", "flag", None);
        assert!(!c.can_renew() && !c.renew("flag"));
        assert_eq!(c.token(), "flag");
    }

    #[tokio::test]
    async fn a_refused_request_is_sent_once_more_with_the_new_token_in_the_file() {
        let file = saved_file("call");
        std::fs::write(&file, r#"{"person_token": "new"}"#).unwrap();
        let (url, got) = server(vec![NO, OK]).await;
        let c = Client::new(&url, "old", Some((file.clone(), "person_token")));
        assert_eq!(c.get("/v1/me").await.unwrap()["ok"], true);
        assert_eq!((c.token().as_str(), *got.lock().unwrap()), ("new", 2));
        std::fs::remove_file(&file).unwrap();
    }

    #[tokio::test]
    async fn a_refused_request_with_no_new_token_is_refused() {
        let (url, got) = server(vec![NO, OK]).await;
        let e = Client::new(&url, "old", None).get("/v1/me").await.unwrap_err();
        assert!(matches!(e, Error::Refused(ref why) if why == "revoked"), "{e}");
        assert_eq!(*got.lock().unwrap(), 1);
    }

    /// A token the issuer has not vouched for lately is good: no new one is looked for, and the caller is told to wait.
    #[tokio::test]
    async fn a_token_waiting_on_the_issuer_is_not_taken_for_a_refused_one() {
        let file = saved_file("waiting");
        std::fs::write(&file, r#"{"person_token": "new"}"#).unwrap();
        let (url, got) = server(vec![WAIT, OK]).await;
        let c = Client::new(&url, "old", Some((file.clone(), "person_token")));
        let e = c.get("/v1/me").await.unwrap_err();
        assert!(matches!(e, Error::Waiting(ref why) if why == "not lately"), "{e}");
        assert_eq!((c.token().as_str(), e.status(), *got.lock().unwrap()), ("old", Some(401), 1));
        std::fs::remove_file(&file).unwrap();
    }

    #[rstest]
    #[case::revoked(4001, true)]
    #[case::waiting(4002, false)]
    fn a_close_over_the_token_says_which(#[case] code: u16, #[case] turned_down: bool) {
        let frame = Message::Close(Some(tungstenite::protocol::CloseFrame { code: code.into(), reason: "why".into() }));
        let e = refused(&frame).unwrap();
        assert_eq!((matches!(e, Error::Refused(_)), matches!(e, Error::Waiting(_))), (turned_down, !turned_down));
        let other = Message::Close(Some(tungstenite::protocol::CloseFrame { code: 1013.into(), reason: "".into() }));
        assert!(refused(&other).is_none());
    }
}
