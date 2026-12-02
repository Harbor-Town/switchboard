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
            http: reqwest::Client::new(),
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

    /// The stream, or the status it was refused with.
    pub async fn try_stream(&self, after: Option<i64>) -> Result<Stream, u16> {
        let after = after.map(|n| format!("?after={n}")).unwrap_or_default();
        // http becomes ws, and https becomes wss.
        let mut req = format!("{}/v1/stream{after}", self.url.replacen("http", "ws", 1)).into_client_request().unwrap();
        req.headers_mut().insert("authorization", format!("Bearer {}", self.token).parse().unwrap());
        let ws = match tokio_tungstenite::connect_async(req).await {
            Ok((ws, _)) => ws,
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) => return Err(r.status().as_u16()),
            Err(e) => panic!("the stream could not connect: {e}"),
        };
        let mut s = Stream { ws, hello: 0, protocol: 0 };
        let hello = s.next().await;
        assert_eq!(hello["kind"], "hello", "a stream starts with hello, got {hello}");
        s.hello = hello["seq"].as_i64().expect("hello carries the org's seq");
        s.protocol = hello["protocol"].as_i64().expect("hello carries the protocol's version");
        Ok(s)
    }
}

pub struct Stream {
    ws: tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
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
    message["body"]["opens"][0]["task"]
        .as_str()
        .unwrap_or_else(|| panic!("the message opened no task: {message}"))
        .to_owned()
}
