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
    /// How long the issuer's word is good for. None: it is asked once, when someone signs in, and never again.
    pub sessions: Option<Sessions>,
}

/// How long after the issuer last vouched for someone their tokens work. When the time is up they show a fresh ID
/// token, which the issuer gives only to someone it still signs in, or they are out. So is everyone if the issuer
/// cannot be reached: nobody is let in on the strength of what it said before.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sessions {
    /// A person's own tokens.
    pub people: Duration,
    /// Their runners' tokens. A machine works while its owner is away from theirs, so this may be longer.
    pub runners: Duration,
}

impl Sessions {
    /// A runner's, unless set, or a person's if that is longer.
    pub const RUNNERS: &str = "24h";
    /// The shortest either can be. An ID token is believed for up to `FRESH` and `LEEWAY` after it was made, and a
    /// session is counted from when it was made: any shorter, and one could be over as it began.
    const LEAST: Duration = Duration::from_secs(900);

    /// From `SB_OIDC_SESSION` and `SB_OIDC_RUNNER_SESSION` as they were set. The first unset or `off` means the
    /// issuer is asked only at sign-in: a server that is upgraded goes on as it was, since an app that cannot show a
    /// fresh ID token would be signed out each time a session ended.
    pub fn parse(people: Option<&str>, runners: Option<&str>) -> Result<Option<Self>, String> {
        let Some(people) = people.filter(|p| p.trim() != "off") else {
            return match runners {
                None => Ok(None),
                Some(_) => Err("SB_OIDC_RUNNER_SESSION is set and SB_OIDC_SESSION is not, or is `off`: set the \
                                first to a length of time, or unset the second"
                    .into()),
            };
        };
        let people = span("SB_OIDC_SESSION", people)?;
        let runners = match runners {
            Some(r) => span("SB_OIDC_RUNNER_SESSION", r)?,
            None => span("SB_OIDC_RUNNER_SESSION", Self::RUNNERS)?.max(people),
        };
        if runners < people {
            return Err(
                "SB_OIDC_RUNNER_SESSION is shorter than SB_OIDC_SESSION: a runner lasts at least as long as its owner"
                    .into(),
            );
        }
        Ok(Some(Self { people, runners }))
    }
}

/// A length of time as a setting gives it: a whole number and `m`, `h` or `d`.
fn span(key: &str, s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let (n, unit) = s.split_at_checked(s.len().saturating_sub(1)).unwrap_or_default();
    let each = match unit {
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => 0,
    };
    let d = Duration::from_secs(n.parse::<u64>().unwrap_or(0).saturating_mul(each));
    if d >= Sessions::LEAST && d <= Duration::from_secs(366 * 86_400) {
        Ok(d)
    } else {
        Err(format!("{key}: `{s}` is not a length of time from 15m to 366d, written like 30m, 1h or 7d"))
    }
}

/// The issuer's keys are read again no more often than this, however many tokens name a key that is not among them.
const REREAD: Duration = Duration::from_secs(30);

/// A token made longer ago than this is refused, in date or not: it is shown once, straight after signing in.
const FRESH: i64 = 600;

/// The most bytes of an account's name here: the issuer, a space, and a `sub`. The database holds the same rule.
const SUBJECT_MOST: usize = 2048;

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
    /// Who the issuer says this is, which stays theirs whatever becomes of the email: the issuer, a space, and the
    /// token's `sub`. A `sub` alone is one account only at the issuer that gave it.
    pub subject: String,
    /// When the issuer made it.
    pub at: chrono::DateTime<chrono::Utc>,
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
    sub: Option<String>,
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

    /// Who an account is, as it is kept: a `sub` is one account's at its issuer alone, so the two go together.
    pub fn subject(&self, sub: &str) -> String {
        format!("{} {sub}", self.cfg.issuer)
    }

    /// The `sub` of who is kept so, or none if another issuer said it.
    pub fn sub<'a>(&self, subject: &'a str) -> Option<&'a str> {
        subject.strip_prefix(&self.cfg.issuer)?.strip_prefix(' ')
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
        // Never later than now, whatever the issuer's clock says: this is where a session is counted from.
        let at = chrono::DateTime::from_timestamp(iat, 0)
            .ok_or_else(|| refused("it could not be read"))?
            .min(chrono::Utc::now());
        // Every ID token has one, of at most 255 characters (OpenID Connect Core, 2).
        let Some(sub) = claims.sub.filter(|s| !s.is_empty()) else {
            return Err(refused("it does not say who it is for (`sub`)"));
        };
        if sub.chars().count() > 255 || sub.chars().any(char::is_control) {
            return Err(refused("its `sub` is longer than 255 characters, or has a character that is not text"));
        }
        let subject = self.subject(&sub);
        if subject.len() > SUBJECT_MOST {
            return Err(refused("its `sub` and this server's issuer are too long together to keep"));
        }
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
                Ok(Proved { email: email.trim().to_lowercase(), name: claims.name, subject, hash, at, good_until })
            }
            Some(_) if claims.email_verified.is_none() => Err(refused(
                "it does not say its email is verified. If this issuer is a company's own directory that leaves that out, as Okta does, the server can be told to take its emails as verified (SB_OIDC_EMAIL_VERIFIED=assumed)",
            )),
            Some(_) => Err(refused("its email is not verified")),
            None => Err(refused("it carries no email")),
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn secs(people: u64, runners: u64) -> Result<Option<Sessions>, ()> {
        Ok(Some(Sessions { people: Duration::from_secs(people), runners: Duration::from_secs(runners) }))
    }

    #[rstest]
    #[case::unset(None, None, Ok(None))]
    #[case::unset_with_a_runner(None, Some("1h"), Err(()))]
    #[case::an_hour(Some("1h"), None, secs(3600, 86_400))]
    #[case::off(Some("off"), None, Ok(None))]
    #[case::minutes(Some("30m"), Some("2h"), secs(1800, 7200))]
    #[case::a_runner_lasts_as_long_as_a_person(Some("7d"), None, secs(604_800, 604_800))]
    #[case::the_same(Some(" 8h "), Some("8h"), secs(28_800, 28_800))]
    #[case::runner_shorter(Some("8h"), Some("1h"), Err(()))]
    #[case::off_with_a_runner(Some("off"), Some("1h"), Err(()))]
    #[case::too_short(Some("14m"), None, Err(()))]
    #[case::the_shortest(Some("15m"), Some("15m"), secs(900, 900))]
    #[case::too_long(Some("9999d"), None, Err(()))]
    #[case::no_unit(Some("3600"), None, Err(()))]
    #[case::not_a_number(Some("soon"), None, Err(()))]
    #[case::empty(Some(""), None, Err(()))]
    #[case::not_ascii(Some("1\u{1F550}"), None, Err(()))]
    fn session_lengths(
        #[case] people: Option<&str>,
        #[case] runners: Option<&str>,
        #[case] want: Result<Option<Sessions>, ()>,
    ) {
        assert_eq!(Sessions::parse(people, runners).map_err(|_| ()), want);
    }
}
