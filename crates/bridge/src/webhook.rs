//! An app reached by plain signed HTTP: the adapter for anything that can send and take a POST, and the pattern for
//! one written for a named app.
//!
//! Both ways the body is JSON, and two headers prove who sent it and when:
//!
//!   x-harbor-timestamp: <seconds since 1970>
//!   x-harbor-signature: v1=<hex of HMAC-SHA256(secret, "<timestamp>." + body)>
//!
//! In, to `POST /said` here: `{"from": <account id>, "id": <message id>, "text": ...}`. 200 once Harbor has it (or
//! has told the account why not); 401 for a signature that is wrong or a timestamp more than five minutes off; 503
//! when Harbor could not take it, and the sender sends it again with the same id.
//!
//! Out, to the address the bridge is given: `{"to": <account id>, "agent": {"handle", "name"} or null, "text": ...}`
//! for a message, and `{"to", "agent", "working": true, "id": <message id> or null}` when an agent has begun on what
//! the message with that id asked (null when it was asked in Harbor). Any 2xx takes it. 429 and 5xx are sent again,
//! after `Retry-After` seconds if the answer says; any other answer is a refusal and is not.
//!
//! A message that is replayed inside the five minutes is stored once, since it carries its id.

use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::hmac;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use serde_json::{Value, json};

use crate::{Adapter, Agent, Bridge, Failed, Said};

/// How many seconds a timestamp may be from now, either way.
pub const WINDOW: u64 = 300;

/// What time it is, in seconds since 1970. A test gives its own.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

/// The secret the bridge and the app share, and the clock signatures are dated by.
#[derive(Clone)]
pub struct Signer {
    key: hmac::Key,
    clock: Clock,
}

impl Signer {
    pub fn new(secret: &[u8], clock: Clock) -> Self {
        Self { key: hmac::Key::new(hmac::HMAC_SHA256, secret), clock }
    }

    fn signed(timestamp: &str, body: &[u8]) -> Vec<u8> {
        [timestamp.as_bytes(), b".", body].concat()
    }

    /// The two headers for `body`, sent now.
    pub fn sign(&self, body: &[u8]) -> (String, String) {
        let timestamp = (self.clock)().to_string();
        let tag = hmac::sign(&self.key, &Self::signed(&timestamp, body));
        let signature = format!("v1={}", hex::encode(tag));
        (timestamp, signature)
    }

    /// Whether these two headers prove `body` was sent by a holder of the secret within the last five minutes.
    pub fn proves(&self, timestamp: &str, signature: &str, body: &[u8]) -> bool {
        let Ok(at) = timestamp.parse::<u64>() else { return false };
        if (self.clock)().abs_diff(at) > WINDOW {
            return false;
        }
        let Some(Ok(tag)) = signature.strip_prefix("v1=").map(hex::decode) else { return false };
        hmac::verify(&self.key, &Self::signed(timestamp, body), &tag).is_ok()
    }
}

/// The app, as an address that takes signed POSTs.
pub struct Webhook {
    http: reqwest::Client,
    url: String,
    signer: Signer,
    limit: usize,
}

impl Webhook {
    /// An app at `url` that takes messages of up to `limit` characters.
    pub fn new(url: &str, signer: Signer, limit: usize) -> Self {
        let http = harbor_sdk::tls::http().timeout(Duration::from_secs(30)).build().expect("an HTTP client");
        Self { http, url: url.to_owned(), signer, limit }
    }

    async fn post(&self, body: Value) -> Result<(), Failed> {
        let body = body.to_string();
        let (timestamp, signature) = self.signer.sign(body.as_bytes());
        let answer = self
            .http
            .post(&self.url)
            .header("content-type", "application/json")
            .header("x-harbor-timestamp", timestamp)
            .header("x-harbor-signature", signature)
            .body(body)
            .send()
            .await
            .map_err(|e| Failed::Later { after: None, why: e.to_string() })?;
        let status = answer.status().as_u16();
        match status {
            200..=299 => Ok(()),
            429 | 500..=599 => {
                let after = answer.headers().get("retry-after").and_then(|v| v.to_str().ok()?.trim().parse().ok());
                Err(Failed::Later { after: after.map(Duration::from_secs), why: format!("the app answered {status}") })
            }
            _ => Err(Failed::Never(format!("the app answered {status}"))),
        }
    }
}

fn shown(agent: &Agent) -> Value {
    json!({"handle": agent.handle, "name": agent.name})
}

impl Adapter for Webhook {
    fn limit(&self) -> usize {
        self.limit
    }

    async fn send(&self, to: &str, agent: Option<&Agent>, text: &str) -> Result<(), Failed> {
        self.post(json!({"to": to, "agent": agent.map(shown), "text": text})).await
    }

    async fn working(&self, to: &str, agent: &Agent, asked_in: Option<&str>) -> Result<(), Failed> {
        self.post(json!({"to": to, "agent": shown(agent), "working": true, "id": asked_in})).await
    }
}

/// The door the app's messages come in by: `POST /said`, for a bridge of any adapter.
pub fn router<A: Adapter>(bridge: Arc<Bridge<A>>, signer: Signer) -> Router {
    Router::new().route("/said", post(said::<A>)).with_state((bridge, signer))
}

async fn said<A: Adapter>(
    State((bridge, signer)): State<(Arc<Bridge<A>>, Signer)>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !signer.proves(header("x-harbor-timestamp"), header("x-harbor-signature"), &body) {
        return StatusCode::UNAUTHORIZED;
    }
    let Ok(said) = serde_json::from_slice::<Said>(&body) else { return StatusCode::UNPROCESSABLE_ENTITY };
    // A message with no id of its own would be taken for the one before it, and never said.
    if said.from.is_empty() || said.from.len() > 200 || said.id.is_empty() {
        return StatusCode::UNPROCESSABLE_ENTITY;
    }
    match bridge.heard(&said).await {
        Ok(()) => StatusCode::OK,
        Err(e) => {
            eprintln!("harbor-bridge: {e}");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(now: u64) -> Signer {
        Signer::new(b"a secret the two share", Arc::new(move || now))
    }

    #[test]
    fn a_signature_proves_the_body_the_secret_and_the_time() {
        let (timestamp, signature) = at(1_000_000).sign(b"{}");
        assert_eq!(timestamp, "1000000");
        assert!(signature.starts_with("v1=") && signature.len() == 3 + 64, "{signature}");
        assert!(at(1_000_000).proves(&timestamp, &signature, b"{}"));
        assert!(at(1_000_000 + WINDOW).proves(&timestamp, &signature, b"{}"));
        assert!(at(1_000_000 - WINDOW).proves(&timestamp, &signature, b"{}"));
        assert!(!at(1_000_001 + WINDOW).proves(&timestamp, &signature, b"{}"), "too old");
        assert!(!at(999_999 - WINDOW).proves(&timestamp, &signature, b"{}"), "from too far ahead");
        assert!(!at(1_000_000).proves(&timestamp, &signature, b"{ }"), "another body");
        assert!(!at(1_000_000).proves("1000001", &signature, b"{}"), "another time");
        let other = Signer::new(b"another secret", Arc::new(|| 1_000_000));
        assert!(!other.proves(&timestamp, &signature, b"{}"), "another secret");
        for bad in ["", "v1=", "v1=zz", &signature[3..], &signature.replace("v1", "v2")] {
            assert!(!at(1_000_000).proves(&timestamp, bad, b"{}"), "{bad}");
        }
        assert!(!at(1_000_000).proves("", &signature, b"{}"));
    }
}
