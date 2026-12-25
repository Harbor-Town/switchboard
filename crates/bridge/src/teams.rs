//! Microsoft Teams, as a bot people write to in a personal chat.
//!
//! In, Microsoft's Bot Connector posts each message to `POST /teams/messages` here, with a token it signed. The token
//! is believed as Microsoft documents: signed by a key it publishes, one endorsed for Teams; issued by the Bot
//! Framework, for this bot, and in date; and naming the same service address as the message. That address is where
//! the bot writes back, with a token of its own, so it is never taken from anything unsigned.
//!
//! One kind of activity is heard: a message a person of the bot's own tenant wrote in their personal chat with it.
//! The account is their Entra object id, which is the same whatever happens to the bot, and the message's id is its
//! conversation and its own id. Microsoft does not say that it sends again what was not taken, so a message is
//! answered at once and given to `Bridge::take`, which holds it until Harbor has it.
//!
//! Out, the bot writes to the chat the person last wrote in, which the bridge's state keeps: Teams has no way to
//! ask for it. What an agent said begins with its handle in bold, since one bot speaks for all of a person's agents,
//! and is sent as the markdown agents write, with tables and blocks of code. An agent that has begun is shown as the
//! bot typing.
//!
//! The bot is of one tenant. Microsoft has not let one of many be made since July 2025.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State as Given;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use jsonwebtoken::jwk::Jwk;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::webhook::{Clock, WINDOW};
use crate::{Adapter, Agent, Bridge, Failed, Place, Said, State, in_a_query};

/// Where a bot signs in.
pub const LOGIN: &str = "https://login.microsoftonline.com";

/// Where the Bot Connector says which keys it signs with.
pub const OPENID: &str = "https://login.botframework.com/v1/.well-known/openidconfiguration";

/// Who the Bot Connector's tokens are from.
const ISSUER: &str = "https://api.botframework.com";

/// What Teams is called by the Bot Connector.
const TEAMS: &str = "msteams";

/// The most characters sent as one message. Teams takes about 80 KB, and a character is at most 4 bytes.
const LIMIT: usize = 15_000;

/// The Bot Connector's keys are read again after this long, as Microsoft asks.
const KEYS_KEPT: Duration = Duration::from_secs(24 * 60 * 60);

/// And no more often than this, however many tokens name a key that is not among them.
const REREAD: Duration = Duration::from_secs(60);

/// The bot's own token is replaced this long before it runs out.
const EARLY: Duration = Duration::from_secs(300);

/// A Teams bot: an app of one Entra tenant.
pub struct Teams {
    http: reqwest::Client,
    login: String,
    app: String,
    password: String,
    tenant: String,
    /// The bot's token, and when to get another.
    token: Mutex<Option<(String, Instant)>>,
    state: State,
}

impl Teams {
    /// The bot with the id `app` in `tenant`. `state` is the one its bridge has: where to write to each person is
    /// kept there.
    pub fn new(app: &str, password: &str, tenant: &str, state: State) -> Self {
        Self::at(LOGIN, app, password, tenant, state)
    }

    /// The same, signing in at another address: a test's.
    pub fn at(login: &str, app: &str, password: &str, tenant: &str, state: State) -> Self {
        Self {
            http: harbor_sdk::tls::http().timeout(Duration::from_secs(30)).build().expect("an HTTP client"),
            login: login.trim_end_matches('/').to_owned(),
            app: app.to_owned(),
            password: password.to_owned(),
            tenant: tenant.to_owned(),
            token: Mutex::default(),
            state,
        }
    }

    /// Whether Microsoft takes the bot's id and password: a program asks this once as it starts, to find out then.
    /// `Never` is that it does not; `Later` is that it could not say.
    pub async fn sign_in(&self) -> Result<(), Failed> {
        self.signed_in().await.map(|_| ())
    }

    /// The bot's token, got again when the one it has is about to run out.
    async fn signed_in(&self) -> Result<String, Failed> {
        let mut kept = self.token.lock().await;
        if let Some((token, until)) = kept.as_ref()
            && Instant::now() < *until
        {
            return Ok(token.clone());
        }
        let later = |after, why| Failed::Later { after, why };
        let answer = self
            .http
            .post(format!("{}/{}/oauth2/v2.0/token", self.login, in_a_query(&self.tenant)))
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", &self.app),
                ("client_secret", &self.password),
                ("scope", "https://api.botframework.com/.default"),
            ])
            .send()
            .await
            .map_err(|e| later(None, format!("Microsoft could not be reached to sign in: {}", e.without_url())))?;
        let (status, after) = (answer.status().as_u16(), retry_after(&answer));
        let said: Value = answer.json().await.unwrap_or_default();
        let (Some(token), Some(seconds)) = (said["access_token"].as_str(), said["expires_in"].as_u64()) else {
            // `error` is a code; what describes it may hold more than belongs in a log.
            let why = format!("Microsoft answered {status} to signing in: {}", said["error"].as_str().unwrap_or("?"));
            return Err(match status {
                400 | 401 | 403 => Failed::Never(why),
                _ => later(after, why),
            });
        };
        let until = Instant::now() + Duration::from_secs(seconds).saturating_sub(EARLY);
        *kept = Some((token.to_owned(), until));
        Ok(token.to_owned())
    }

    /// Add an activity to the chat with `to`.
    async fn add(&self, to: &str, what: &str, activity: Value) -> Result<(), Failed> {
        let Some(place) = self.state.place(to) else {
            return Err(Failed::Never("they have not written to the bot since this bridge's state was made".into()));
        };
        let token = self.signed_in().await.map_err(|failed| match failed {
            // What is wrong with signing in can be put right while the message waits.
            Failed::Never(why) => Failed::Later { after: None, why },
            later => later,
        })?;
        let service = place.service.trim_end_matches('/');
        let answer = self
            .http
            .post(format!("{service}/v3/conversations/{}/activities", in_a_query(&place.conversation)))
            .bearer_auth(&token)
            .json(&activity)
            .send()
            .await
            .map_err(|e| Failed::Later {
                after: None,
                why: format!("Teams could not be reached to {what}: {}", e.without_url()),
            })?;
        let (status, after) = (answer.status().as_u16(), retry_after(&answer));
        if (200..300).contains(&status) {
            return Ok(());
        }
        let said: Value = answer.json().await.unwrap_or_default();
        let why = format!("Teams answered {status} to {what}: {}", said["error"]["code"].as_str().unwrap_or("?"));
        match status {
            401 => {
                // The next try signs in afresh, unless another already has.
                let mut kept = self.token.lock().await;
                if kept.as_ref().is_some_and(|(kept, _)| *kept == token) {
                    *kept = None;
                }
                Err(Failed::Later { after, why })
            }
            412 | 429 | 500..=599 => Err(Failed::Later { after, why }),
            _ => Err(Failed::Never(why)),
        }
    }
}

fn retry_after(answer: &reqwest::Response) -> Option<Duration> {
    answer.headers().get("retry-after").and_then(|v| v.to_str().ok()?.trim().parse().ok()).map(Duration::from_secs)
}

impl Adapter for Teams {
    fn limit(&self) -> usize {
        LIMIT
    }

    async fn send(&self, to: &str, agent: Option<&Agent>, text: &str) -> Result<(), Failed> {
        let message = match agent {
            Some(agent) => {
                let text = format!("**@{}**\n\n{text}", agent.handle);
                json!({"type": "message", "textFormat": "extendedmarkdown", "text": text})
            }
            // The bridge's own words are plain, and are sent as that: nothing in them is markup.
            None => json!({"type": "message", "textFormat": "plain", "text": text}),
        };
        self.add(to, "send a message", message).await
    }

    async fn working(&self, to: &str, _agent: &Agent, _asked_in: Option<&str>) -> Result<(), Failed> {
        self.add(to, "show the bot typing", json!({"type": "typing"})).await
    }
}

/// The keys the Bot Connector signs with, as it publishes them.
#[derive(Default)]
struct Keys {
    keys: Vec<Key>,
    /// The ways it signs.
    ways: Vec<Algorithm>,
    /// When it was last asked for them, whatever came of it.
    asked: Option<Instant>,
    /// When it last gave them.
    read: Option<Instant>,
}

/// A key, and the channels it may sign for.
#[derive(Clone, Deserialize)]
struct Key {
    #[serde(flatten)]
    jwk: Jwk,
    #[serde(default)]
    endorsements: Vec<String>,
}

/// What tells the Bot Connector's messages from anyone else's.
pub struct Proof {
    http: reqwest::Client,
    openid: String,
    app: String,
    clock: Clock,
    keys: Mutex<Keys>,
}

/// What a token says that is looked at here. Its issuer and audience are checked as it is read.
#[derive(Deserialize)]
struct Claims {
    exp: u64,
    #[serde(default)]
    nbf: u64,
    /// Written both ways: one is in the documentation and the other in the tokens.
    #[serde(alias = "serviceUrl")]
    serviceurl: String,
}

impl Proof {
    /// For messages to the bot with the id `app`.
    pub fn new(app: &str, clock: Clock) -> Self {
        Self::at(OPENID, app, clock)
    }

    /// The same, with the Bot Connector's keys at another address: a test's.
    pub fn at(openid: &str, app: &str, clock: Clock) -> Self {
        let http = harbor_sdk::tls::http().timeout(Duration::from_secs(8)).build().expect("an HTTP client");
        Self { http, openid: openid.to_owned(), app: app.to_owned(), clock, keys: Mutex::default() }
    }

    async fn read(&self) -> Result<(Vec<Key>, Vec<Algorithm>), String> {
        let get = async |url: &str| {
            let got = self.http.get(url).send().await?.error_for_status()?;
            got.json::<Value>().await
        };
        let found = get(&self.openid).await.map_err(|e| e.to_string())?;
        let uri = found["jwks_uri"].as_str().ok_or("it does not say where its keys are")?;
        let set = get(uri).await.map_err(|e| e.to_string())?;
        // One at a time, so a key or a way of a kind not known here does not cost the ones that are.
        fn known<T: serde::de::DeserializeOwned>(list: &Value) -> Vec<T> {
            let list = list.as_array().into_iter().flatten();
            list.filter_map(|one| serde_json::from_value(one.clone()).ok()).collect()
        }
        let mut ways: Vec<Algorithm> = known(&found["id_token_signing_alg_values_supported"]);
        // Only signatures made with a private key: a public key passed off as a shared secret proves nothing.
        ways.retain(|way| !matches!(way, Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512));
        Ok((known(&set["keys"]), ways))
    }

    /// The key with this id, if the Bot Connector signs with it in the way `way`.
    async fn key(&self, kid: &str, way: Algorithm) -> Result<Key, StatusCode> {
        let mut kept = self.keys.lock().await;
        let find = |kept: &Keys| {
            let key = kept.keys.iter().find(|k| k.jwk.common.key_id.as_deref() == Some(kid));
            key.filter(|_| kept.ways.contains(&way)).cloned()
        };
        let old = kept.read.is_none_or(|at| at.elapsed() >= KEYS_KEPT);
        if (old || find(&kept).is_none()) && kept.asked.is_none_or(|at| at.elapsed() >= REREAD) {
            kept.asked = Some(Instant::now());
            match self.read().await {
                Ok((keys, ways)) => {
                    let now = Some(Instant::now());
                    *kept = Keys { keys, ways, asked: now, read: now };
                }
                Err(e) => eprintln!("harbor-bridge: the Bot Connector's keys could not be read: {e}"),
            }
        }
        match (find(&kept), kept.read) {
            (Some(key), _) => Ok(key),
            (None, Some(_)) => Err(StatusCode::UNAUTHORIZED),
            (None, None) => Err(StatusCode::SERVICE_UNAVAILABLE),
        }
    }

    /// Whether `authorization` proves the Bot Connector sent `activity`, or else what to answer.
    async fn proves(&self, authorization: &str, activity: &Value) -> Result<(), StatusCode> {
        let refused = StatusCode::UNAUTHORIZED;
        let token = authorization.strip_prefix("Bearer ").ok_or(refused)?;
        let header = jsonwebtoken::decode_header(token).map_err(|_| refused)?;
        let key = self.key(header.kid.as_deref().ok_or(refused)?, header.alg).await?;
        let mut rules = Validation::new(header.alg);
        rules.set_issuer(&[ISSUER]);
        rules.set_audience(&[&self.app]);
        rules.set_required_spec_claims(&["exp", "iss", "aud"]);
        // By this program's clock, below.
        rules.validate_exp = false;
        let by = DecodingKey::from_jwk(&key.jwk).map_err(|_| refused)?;
        let claims = jsonwebtoken::decode::<Claims>(token, &by, &rules).map_err(|_| refused)?.claims;
        let now = (self.clock)();
        if now > claims.exp.saturating_add(WINDOW) || claims.nbf > now.saturating_add(WINDOW) {
            return Err(refused);
        }
        let service = activity["serviceUrl"].as_str().unwrap_or_default();
        if service.is_empty() || service.trim_end_matches('/') != claims.serviceurl.trim_end_matches('/') {
            return Err(refused);
        }
        // The key must be one that may speak for where the message says it is from.
        let channel = activity["channelId"].as_str().unwrap_or_default();
        if !key.endorsements.iter().any(|endorsed| endorsed == channel) {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }
}

/// The door the Bot Connector's messages come in by: `POST /teams/messages`.
pub fn router(bridge: Arc<Bridge<Teams>>, proof: Proof) -> Router {
    Router::new().route("/teams/messages", post(messages)).with_state((bridge, Arc::new(proof)))
}

/// A message a person of `tenant` wrote in their personal chat with the bot, and where to answer it. None for
/// anything else.
fn written(activity: &Value, tenant: &str) -> Option<(Said, Place)> {
    let field = |of: &Value, name: &str| of[name].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    let chat = &activity["conversation"];
    if activity["type"] != "message" || activity["channelId"] != TEAMS || chat["conversationType"] != "personal" {
        return None;
    }
    let of = field(&activity["channelData"]["tenant"], "id").or_else(|| field(chat, "tenantId"))?;
    if !of.eq_ignore_ascii_case(tenant) {
        return None;
    }
    let (conversation, id) = (field(chat, "id")?, field(activity, "id")?);
    let said = Said {
        from: field(&activity["from"], "aadObjectId")?,
        id: format!("{conversation}:{id}"),
        text: field(activity, "text")?,
    };
    Some((said, Place { service: field(activity, "serviceUrl")?, conversation }))
}

async fn messages(
    Given((bridge, proof)): Given<(Arc<Bridge<Teams>>, Arc<Proof>)>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let authorization = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default();
    // Nothing in it is believed until the token is.
    let activity = serde_json::from_slice::<Value>(&body).unwrap_or_default();
    if let Err(status) = proof.proves(authorization, &activity).await {
        return status;
    }
    let teams = bridge.adapter();
    if let Some((said, place)) = written(&activity, &teams.tenant) {
        teams.state.set_place(&said.from, place);
        bridge.take(said);
    }
    StatusCode::OK
}
