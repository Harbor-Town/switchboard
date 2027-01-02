//! A client of the protocol as small as a test can use: HTTP up, the stream down, and nothing else.

use std::time::Duration;

use futures_util::StreamExt;
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// How long a case waits for anything before it fails.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// How many times a patient client sends a request again after a 429.
const RETRIES: u32 = 60;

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

    /// The reason given by an answer that must have failed with this status. Every error is `{"error": "<text>"}`.
    #[track_caller]
    pub fn fails(self, status: u16) -> String {
        assert_eq!(self.status, status, "expected {status}, got {} {}", self.status, self.body);
        self.body["error"]
            .as_str()
            .unwrap_or_else(|| panic!("an error is {{\"error\": \"<text>\"}}, got {}", self.body))
            .to_owned()
    }
}

/// The API, as whoever holds one token.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    pub url: String,
    pub token: String,
    /// Waits the time a 429 names and sends again, as PROTOCOL.md tells a client to.
    patient: bool,
}

impl Client {
    /// A client that gives back every answer as it came, 429s included.
    pub fn new(url: &str, token: &str) -> Self {
        Self {
            http: harbor_sdk::tls::client(),
            url: url.trim_end_matches('/').into(),
            token: token.into(),
            patient: false,
        }
    }

    /// The same client, but one that waits out a 429 and sends again, so a server with limits on can be checked.
    pub fn patient(mut self) -> Self {
        self.patient = true;
        self
    }

    async fn send(&self, r: reqwest::RequestBuilder) -> Reply {
        for _ in 0..RETRIES {
            let reply = Self::once(r.try_clone().expect("a request with a JSON body can be sent again")).await;
            if !(self.patient && reply.status == 429) {
                return reply;
            }
            // A 429 was refused before it was read, so sending it again cannot do it twice.
            let wait = reply.retry_after.as_deref().and_then(|s| s.parse().ok()).unwrap_or(1);
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
        Self::once(r).await
    }

    async fn once(r: reqwest::RequestBuilder) -> Reply {
        let r = r.send().await.expect("the switchboard answers");
        let status = r.status().as_u16();
        let retry_after = r.headers().get("retry-after").map(|v| v.to_str().unwrap().to_owned());
        Reply { status, body: r.json().await.unwrap_or(Value::Null), retry_after }
    }

    pub async fn get(&self, path: &str) -> Reply {
        self.send(self.http.get(format!("{}{path}", self.url)).bearer_auth(&self.token)).await
    }

    pub async fn post(&self, path: &str, body: Value) -> Reply {
        self.send(self.http.post(format!("{}{path}", self.url)).bearer_auth(&self.token).json(&body)).await
    }

    pub async fn put(&self, path: &str, body: Value) -> Reply {
        self.send(self.http.put(format!("{}{path}", self.url)).bearer_auth(&self.token).json(&body)).await
    }

    pub async fn delete(&self, path: &str) -> Reply {
        self.send(self.http.delete(format!("{}{path}", self.url)).bearer_auth(&self.token)).await
    }

    /// The org's stream from after `after`, or from now, with its hello read.
    pub async fn stream(&self, after: Option<i64>) -> Stream {
        self.try_stream(after).await.unwrap_or_else(|status| panic!("the stream did not open: {status}"))
    }

    /// The stream, opened as a runner that says it starts its harnesses on API keys alone (`keys_only`).
    pub async fn stream_keys_only(&self, after: Option<i64>) -> Stream {
        let query = format!("?keys_only=true{}", after.map(|n| format!("&after={n}")).unwrap_or_default());
        self.open(&query).await.unwrap_or_else(|status| panic!("the stream did not open: {status}"))
    }

    /// `stream` from now, opened as a runner that says what an API key for it is sealed to.
    pub async fn stream_with_lock(&self, lock: &str) -> Stream {
        let query = format!("?lock={lock}");
        self.open(&query).await.unwrap_or_else(|status| panic!("the stream did not open: {status}"))
    }

    /// The stream, or the status it was refused with.
    pub async fn try_stream(&self, after: Option<i64>) -> Result<Stream, u16> {
        self.open(&after.map(|n| format!("?after={n}")).unwrap_or_default()).await
    }

    async fn open(&self, query: &str) -> Result<Stream, u16> {
        // http becomes ws, and https becomes wss.
        let mut req = format!("{}/v1/stream{query}", self.url.replacen("http", "ws", 1)).into_client_request().unwrap();
        req.headers_mut().insert("authorization", format!("Bearer {}", self.token).parse().unwrap());
        let mut ws = match harbor_sdk::tls::connect(req).await {
            Ok((ws, _)) => ws,
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) => return Err(r.status().as_u16()),
            Err(e) => panic!("the stream could not connect: {e}"),
        };
        let (tx, frames) = tokio::sync::mpsc::unbounded_channel();
        let unread = std::sync::Arc::new(tokio::sync::Notify::new());
        let stop = unread.clone();
        // Read all the while, not only when the case asks for a frame: the socket answers a ping when it is read, as
        // for every client, and a case busy elsewhere for longer than the server waits would have its stream closed
        // under it.
        let reader = tokio::spawn(async move {
            loop {
                let frame = tokio::select! {
                    biased;
                    // Told to read no more: the socket is kept, open and unanswering, until the stream is dropped.
                    () = stop.notified() => return std::future::pending().await,
                    frame = ws.next() => frame,
                };
                let (frame, last) = match frame {
                    Some(Ok(Message::Text(t))) => (Frame::Text(t.to_string()), false),
                    Some(Ok(Message::Close(Some(f)))) => (Frame::Closed(f.code.into(), f.reason.to_string()), true),
                    Some(Ok(Message::Close(None))) | None => (Frame::Closed(0, String::new()), true),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => (Frame::Broke(e.to_string()), true),
                };
                if tx.send(frame).is_err() || last {
                    return;
                }
            }
        });
        let mut s = Stream { frames, reader, unread, hello: 0, protocol: 0 };
        let hello = s.next().await;
        assert_eq!(hello["kind"], "hello", "a stream starts with hello, got {hello}");
        s.hello = hello["seq"].as_i64().expect("hello carries the space's seq");
        s.protocol = hello["protocol"].as_i64().expect("hello carries the protocol's version");
        Ok(s)
    }
}

/// What the task that reads the socket passes on.
enum Frame {
    Text(String),
    /// The server closed the stream, with this code and reason.
    Closed(u16, String),
    Broke(String),
}

/// The org's stream, read a frame at a time. It is closed when dropped.
pub struct Stream {
    /// The frames, in order, as a task that reads the socket all the while passes them on.
    frames: tokio::sync::mpsc::UnboundedReceiver<Frame>,
    reader: tokio::task::JoinHandle<()>,
    unread: std::sync::Arc<tokio::sync::Notify>,
    /// The org's seq when the stream opened.
    pub hello: i64,
    /// The version of the protocol the server said it speaks.
    pub protocol: i64,
}

impl Stream {
    /// The next frame. The case fails if none comes within `PATIENCE`.
    pub async fn next(&mut self) -> Value {
        self.within(PATIENCE).await.expect("the stream went quiet")
    }

    /// The next frame, if one comes within `wait`.
    pub async fn within(&mut self, wait: Duration) -> Option<Value> {
        match tokio::time::timeout(wait, self.frames.recv()).await.ok()? {
            Some(Frame::Text(t)) => Some(serde_json::from_str(&t).expect("every frame is JSON")),
            Some(Frame::Broke(e)) => panic!("the stream is readable: {e}"),
            Some(Frame::Closed(..)) | None => panic!("the stream stays open"),
        }
    }

    /// Keep the stream open but read nothing more from it, so that nothing on it is answered: a machine that lost
    /// power, as the server sees it.
    pub fn stop_reading(&self) {
        self.unread.notify_one();
    }

    /// Wait for the server to close the stream, skipping frames until it does. Gives the close code and reason.
    pub async fn closed(&mut self) -> (u16, String) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            match tokio::time::timeout_at(deadline, self.frames.recv()).await.expect("the stream stayed open") {
                Some(Frame::Closed(code, reason)) => return (code, reason),
                None => return (0, String::new()),
                Some(Frame::Text(_)) => {}
                Some(Frame::Broke(e)) => panic!("the stream broke instead of closing: {e}"),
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

impl Drop for Stream {
    fn drop(&mut self) {
        // The socket goes with the task that reads it.
        self.reader.abort();
    }
}

/// The task a message opened for the first agent it was addressed to.
#[track_caller]
pub fn opened(message: &Value) -> String {
    message["body"]["opens"][0]["task"]
        .as_str()
        .unwrap_or_else(|| panic!("the message opened no task: {message}"))
        .to_owned()
}
