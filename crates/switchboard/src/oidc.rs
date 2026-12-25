//! Checking an ID token from the one OpenID Connect issuer this server is set to trust.
//!
//! This is plain OIDC and nothing about any one provider: the issuer's keys are found through its discovery document,
//! and a token is believed if one of them signed it, it was made for this server's audience, it is in date, and it
//! says the email was verified. An issuer that leaves that word out of its ID tokens, as Okta does when it gives an
//! access token as well, can be believed without it, if this server is told to (`OidcConfig::email_assumed`): that
//! is for a company's own directory, where the company gives each person their email. What is taken from it is the email, and nothing else decides who someone is.

use std::time::{Duration, Instant};

use jsonwebtoken::jwk::Jwk;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use serde_json::Value;
use sha2::Digest;

use crate::ApiError;

/// Which issuer to trust, from the settings.
#[derive(Clone, Debug)]
pub struct OidcConfig {
    /// The issuer, exactly as its tokens name it in `iss`.
    pub issuer: String,
    /// What a token's `aud` must contain: the client id the issuer knows this deployment's apps by.
    pub audience: String,
    /// If set, a token's `amr` must contain it. It names how the person proved themself, such as `otp`.
    pub amr: Option<String>,
    /// Whether an email the token says nothing about is taken as verified. One it says is not verified never is.
    pub email_assumed: bool,
    /// The slug of the org that everyone this issuer signs in may join, as a member, with no invite. The issuer then
    /// says who is let in: for a company's own directory, where the company chooses who may use Harbor.
    pub everyone_joins: Option<String>,
}

/// The issuer's keys are read again no more often than this, however many tokens name a key that is not among them.
const REREAD: Duration = Duration::from_secs(30);

/// A token made longer ago than this is refused, in date or not: it is shown once, straight after signing in.
const FRESH: i64 = 600;

/// The clocks of the issuer and this server may differ by this many seconds.
const LEEWAY: u64 = 30;

pub struct Oidc {
    pub cfg: OidcConfig,
    http: reqwest::Client,
    keys: tokio::sync::Mutex<(Vec<Jwk>, Option<Instant>)>,
}

/// What a good token says.
#[derive(Debug)]
pub struct Proved {
    /// Lower case.
    pub email: String,
    pub name: Option<String>,
    /// What tells this token from every other: the SHA-256 of the part its signature covers.
    pub hash: Vec<u8>,
    /// When it becomes too old to be believed.
    pub good_until: chrono::DateTime<chrono::Utc>,
}

/// A claim that is there, whatever it holds: a `null` too, which serde would otherwise read as a claim left out.
fn said<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(from).map(Some)
}

#[derive(Deserialize)]
struct Claims {
    email: Option<String>,
    /// A boolean, though some issuers send it as text. A `null` is something said, and is not `true`: only a token
    /// with no such claim at all says nothing.
    #[serde(default, deserialize_with = "said")]
    email_verified: Option<Value>,
    #[serde(default)]
    amr: Vec<String>,
    name: Option<String>,
    iat: Option<i64>,
}

fn refused(why: impl std::fmt::Display) -> ApiError {
    ApiError::new(401, format!("that ID token was not accepted: {why}"))
}

impl Oidc {
    pub fn new(cfg: OidcConfig) -> Self {
        let http =
            harbor_sdk::tls::http().timeout(Duration::from_secs(10)).build().expect("an HTTP client can be made");
        Self { cfg, http, keys: Default::default() }
    }

    async fn read_keys(&self) -> anyhow::Result<Vec<Jwk>> {
        let found: Value = self
            .http
            .get(format!("{}/.well-known/openid-configuration", self.cfg.issuer.trim_end_matches('/')))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let uri =
            found["jwks_uri"].as_str().ok_or_else(|| anyhow::anyhow!("the discovery document names no jwks_uri"))?;
        let set: Value = self.http.get(uri).send().await?.error_for_status()?.json().await?;
        // One at a time, so a key of a kind this server does not know does not cost it the ones it does.
        Ok(set["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|k| serde_json::from_value(k.clone()).ok())
            .collect())
    }

    /// The issuer's key with this id, or its only key if the token names none. Keys are kept; a key that is not
    /// among them may be new, so the issuer is asked again, but not more often than `REREAD`.
    async fn key(&self, kid: Option<&str>) -> Result<DecodingKey, ApiError> {
        let mut kept = self.keys.lock().await;
        let find = |keys: &[Jwk]| match kid {
            Some(kid) => keys.iter().find(|k| k.common.key_id.as_deref() == Some(kid)).cloned(),
            None if keys.len() == 1 => keys.first().cloned(),
            None => None,
        };
        let mut found = find(&kept.0);
        if found.is_none() && kept.1.is_none_or(|at| at.elapsed() >= REREAD) {
            match self.read_keys().await {
                Ok(keys) => *kept = (keys, Some(Instant::now())),
                Err(e) => {
                    tracing::warn!("could not read the keys of {}: {e}", self.cfg.issuer);
                    return Err(ApiError::new(503, "the issuer's keys could not be read; try again"));
                }
            }
            found = find(&kept.0);
        }
        let jwk = found.ok_or_else(|| refused("no key of the issuer signed it"))?;
        DecodingKey::from_jwk(&jwk).map_err(|_| refused("the issuer's key is of a kind this server cannot use"))
    }

    /// Check an ID token and give the email it proves.
    pub async fn prove(&self, id_token: &str) -> Result<Proved, ApiError> {
        let header = jsonwebtoken::decode_header(id_token).map_err(|_| refused("it is not a signed token"))?;
        // Only signatures made with a private key. A shared-secret signature could be made by anyone who has read
        // the public key and passed it off as the secret.
        if matches!(header.alg, Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512) {
            return Err(refused("it is not signed with a key pair"));
        }
        let key = self.key(header.kid.as_deref()).await?;
        let mut v = Validation::new(header.alg);
        v.set_issuer(&[&self.cfg.issuer]);
        v.set_audience(&[&self.cfg.audience]);
        v.set_required_spec_claims(&["exp", "iss", "aud"]);
        v.leeway = LEEWAY;
        let claims = jsonwebtoken::decode::<Claims>(id_token, &key, &v)
            .map_err(|e| {
                use jsonwebtoken::errors::ErrorKind as K;
                refused(match e.kind() {
                    K::ExpiredSignature => "it has expired",
                    K::InvalidIssuer => "it is from another issuer",
                    K::InvalidAudience => "it was made for another app",
                    K::InvalidSignature => "its signature is wrong",
                    _ => "it could not be read",
                })
            })?
            .claims;
        let old = FRESH + LEEWAY as i64;
        let Some(iat) = claims.iat.filter(|iat| chrono::Utc::now().timestamp() - iat <= old) else {
            return Err(refused("it is too old; sign in again"));
        };
        // A minute more than it is believed for, so that it is never forgotten while it could still be shown.
        let good_until = chrono::DateTime::from_timestamp(iat.saturating_add(old + 60), 0)
            .ok_or_else(|| refused("it could not be read"))?;
        // The signature itself can be written in more than one way; what it covers cannot.
        let signed = id_token.rsplit_once('.').map_or(id_token, |(signed, _)| signed);
        let hash = sha2::Sha256::digest(signed).to_vec();
        if let Some(amr) = &self.cfg.amr
            && !claims.amr.contains(amr)
        {
            return Err(refused(format!("it does not say the sign-in was by `{amr}`")));
        }
        let verified = match &claims.email_verified {
            Some(Value::Bool(v)) => *v,
            Some(Value::String(v)) => v == "true",
            Some(_) => false,
            None => self.cfg.email_assumed,
        };
        match claims.email {
            Some(email) if verified => {
                Ok(Proved { email: email.trim().to_lowercase(), name: claims.name, hash, good_until })
            }
            Some(_) if claims.email_verified.is_none() => Err(refused(
                "it does not say its email is verified. If this issuer is a company's own directory that leaves that out, as Okta does, the server can be told to take its emails as verified (SB_OIDC_EMAIL_VERIFIED=assumed)",
            )),
            Some(_) => Err(refused("its email is not verified")),
            None => Err(refused("it carries no email")),
        }
    }
}
