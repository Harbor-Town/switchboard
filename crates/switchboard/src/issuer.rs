//! For tests: an OpenID Connect issuer that signs whatever it is asked to, so a test can sign in as any email.
//!
//! It serves a discovery document and its public key, as a real issuer does, and signs with a key that is in this
//! repository for everyone to read. Nothing outside a test may trust it.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::{Json, Router, routing::get};
use serde_json::{Value, json};

const KEY: &[u8] = include_bytes!("testing_issuer/key.der");
const MODULUS: &str = include_str!("testing_issuer/modulus.txt");

/// What the tests call the app the tokens are made for.
pub const AUDIENCE: &str = "harbor-test-app";

pub struct Issuer {
    /// What its tokens name in `iss`, and where it is served.
    pub url: String,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Issuer {
    /// Start one on a port of its own, on a thread of its own so that it outlives no test and blocks none.
    pub fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let found = json!({"issuer": url, "jwks_uri": format!("{url}/keys")});
        let keys = json!({"keys": [{"kty": "RSA", "use": "sig", "alg": "RS256", "kid": "test", "n": MODULUS.trim(), "e": "AQAB"}]});
        let app = Router::new().route("/.well-known/openid-configuration", get(move || async move { Json(found) })).route("/keys", get(move || async move { Json(keys) }));
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let thread = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                tokio::select! {
                    _ = axum::serve(listener, app) => {}
                    _ = stopped => {}
                }
            })
        });
        Self { url, stop: Some(stop), thread: Some(thread) }
    }

    /// The claims of a good token for this email: from this issuer, for `AUDIENCE`, made now, verified, by a code.
    pub fn claims(&self, email: &str) -> Value {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        json!({"iss": self.url, "aud": [AUDIENCE, "another-app"], "sub": email, "iat": now, "exp": now + 300, "email": email, "email_verified": true, "amr": ["otp"]})
    }

    /// Sign these claims, whatever they say.
    pub fn sign(&self, claims: &Value) -> String {
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some("test".into());
        jsonwebtoken::encode(&header, claims, &jsonwebtoken::EncodingKey::from_rsa_der(KEY)).expect("the test key signs")
    }

    /// A good ID token for this email.
    pub fn token(&self, email: &str) -> String {
        self.sign(&self.claims(email))
    }
}

impl Drop for Issuer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
