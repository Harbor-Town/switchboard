//! For tests: an OpenID Connect issuer that signs whatever it is asked to, so a test can sign in as any email.
//!
//! It serves a discovery document and its public key, as a real issuer does, and signs with a key that is in this
//! repository for everyone to read. Nothing outside a test may trust it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use axum::{
    Form, Json, Router,
    routing::{get, post},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const KEY: &[u8] = include_bytes!("testing_issuer/key.der");
const MODULUS: &str = include_str!("testing_issuer/modulus.txt");

/// What the tests call the app the tokens are made for.
pub const AUDIENCE: &str = "harbor-test-app";

type Devices = Arc<Mutex<HashMap<String, Option<String>>>>;

pub struct Issuer {
    /// What its tokens name in `iss`, and where it is served.
    pub url: String,
    /// The sign-ins begun from a terminal, by the code each shows, and the email that approved each, if one has.
    devices: Devices,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Issuer {
    /// Start one on a port of its own, on a thread of its own so that it outlives no test and blocks none.
    pub fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let found = json!({"issuer": url, "jwks_uri": format!("{url}/keys"), "authorization_endpoint": format!("{url}/authorize"), "token_endpoint": format!("{url}/token"), "device_authorization_endpoint": format!("{url}/device")});
        let keys = json!({"keys": [{"kty": "RSA", "use": "sig", "alg": "RS256", "kid": "test", "n": MODULUS.trim(), "e": "AQAB"}]});
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(move || async move { Json(found) }))
            .route("/keys", get(move || async move { Json(keys) }));
        // The code flow's last step, for a test that plays the browser: see `code`.
        let named = url.clone();
        let devices = Devices::default();
        // A sign-in begun from a terminal. There is no page to type the code into: a test approves it, see `approve`.
        let (begun, at) = (devices.clone(), url.clone());
        let app = app.route("/device", post(move |Form(form): Form<HashMap<String, String>>| async move {
            if form.get("client_id").map(String::as_str) != Some(AUDIENCE) {
                return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_client"})));
            }
            let mut begun = begun.lock().unwrap();
            let code = format!("TEST-{}", begun.len() + 1);
            begun.insert(code.clone(), None);
            (StatusCode::OK, Json(json!({"device_code": format!("device-{code}"), "user_code": code, "verification_uri": format!("{at}/activate"), "verification_uri_complete": format!("{at}/activate?user_code={code}"), "expires_in": 300, "interval": 1})))
        }));
        let approved = devices.clone();
        let app = app.route(
            "/token",
            post(move |Form(form): Form<HashMap<String, String>>| async move {
                let me = Self { url: named, devices: Devices::default(), stop: None, thread: None };
                let field = |name: &str| form.get(name).cloned().unwrap_or_default();
                if field("grant_type") == "urn:ietf:params:oauth:grant-type:device_code" {
                    let state =
                        approved.lock().unwrap().get(field("device_code").trim_start_matches("device-")).cloned();
                    return match state {
                        None => (StatusCode::BAD_REQUEST, Json(json!({"error": "expired_token"}))),
                        Some(None) => (StatusCode::BAD_REQUEST, Json(json!({"error": "authorization_pending"}))),
                        Some(Some(email)) => {
                            (StatusCode::OK, Json(json!({"id_token": me.token(&email), "token_type": "Bearer"})))
                        }
                    };
                }
                let code = field("code");
                let (challenge, email) = code.split_once(':').unwrap_or_default();
                if field("grant_type") != "authorization_code"
                    || email.is_empty()
                    || challenged(&field("code_verifier")) != challenge
                {
                    return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"})));
                }
                (StatusCode::OK, Json(json!({"id_token": me.token(email), "token_type": "Bearer"})))
            }),
        );
        // The same for a test in another process, which has only this issuer's address (see bin/test-switchboard).
        let (signer, approver, expirer) = (url.clone(), devices.clone(), devices.clone());
        let app = app
            .route(
                "/test/token",
                post(move |Json(body): Json<Value>| async move {
                    let me = Self { url: signer, devices: Devices::default(), stop: None, thread: None };
                    Json(json!({"id_token": me.token(body["email"].as_str().unwrap_or_default())}))
                }),
            )
            .route(
                "/test/approve",
                post(move |Json(body): Json<Value>| async move {
                    let field = |name: &str| body[name].as_str().unwrap_or_default().to_owned();
                    match approver.lock().unwrap().get_mut(&field("user_code")) {
                        Some(state) => {
                            *state = Some(field("email"));
                            StatusCode::NO_CONTENT
                        }
                        None => StatusCode::NOT_FOUND,
                    }
                }),
            )
            .route(
                "/test/expire",
                post(move |Json(body): Json<Value>| async move {
                    match expirer.lock().unwrap().remove(body["user_code"].as_str().unwrap_or_default()) {
                        Some(_) => StatusCode::NO_CONTENT,
                        None => StatusCode::NOT_FOUND,
                    }
                }),
            );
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
        Self { url, devices, stop: Some(stop), thread: Some(thread) }
    }

    /// Play the browser of a sign-in begun from a terminal: `email` signs in and agrees to the code it was shown.
    pub fn approve(&self, user_code: &str, email: &str) {
        *self.devices.lock().unwrap().get_mut(user_code).expect("a sign-in was begun with that code") =
            Some(email.to_owned());
    }

    /// The claims of a good token for this email: from this issuer, for `AUDIENCE`, made now, verified, by a code.
    /// The account is the email in small letters: one account, however its email is written.
    pub fn claims(&self, email: &str) -> Value {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        json!({"iss": self.url, "aud": [AUDIENCE, "another-app"], "sub": email.to_lowercase(), "jti": uuid::Uuid::now_v7(), "iat": now, "exp": now + 300, "email": email, "email_verified": true, "amr": ["otp"]})
    }

    /// Sign these claims, whatever they say.
    pub fn sign(&self, claims: &Value) -> String {
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some("test".into());
        jsonwebtoken::encode(&header, claims, &jsonwebtoken::EncodingKey::from_rsa_der(KEY))
            .expect("the test key signs")
    }

    /// A good ID token for this email.
    pub fn token(&self, email: &str) -> String {
        self.sign(&self.claims(email))
    }
}

/// What a code flow with PKCE sends as `code_challenge` for this verifier.
fn challenged(verifier: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier))
}

/// The code this issuer's `/token` swaps for an ID token for `email`, when it is shown the verifier of this
/// `code_challenge`. There is no sign-in page: a test that plays the browser makes the code itself.
pub fn code(challenge: &str, email: &str) -> String {
    format!("{challenge}:{email}")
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
