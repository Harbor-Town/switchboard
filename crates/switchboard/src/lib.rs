//! The switchboard: HTTP POST up, WebSocket down, every event numbered per org, one Postgres.

pub mod api;
pub mod audit;
pub mod audit_out;
pub mod body;
pub mod commands;
pub mod db;
pub mod hub;
#[cfg(feature = "testing")]
pub mod issuer;
pub mod limit;
pub mod mcp;
pub mod metrics;
pub mod oidc;
pub mod outside;
pub mod postgres;
pub mod schema;
pub mod screen;
pub mod telemetry;
#[cfg(feature = "testing")]
pub mod testing;

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use db::Heard;
pub use db::Who;
use limit::{Buckets, Limits};
pub use oidc::OidcConfig;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub struct Config {
    pub database_url: String,
    /// Whose certificates are believed when Postgres shows one.
    pub database_tls: postgres::Tls,
    pub admin_token: String,
    pub pool: usize,
    pub limits: Limits,
    /// The issuer whose ID tokens sign people in. Without one, people join and sign in by an invite's code.
    pub oidc: Option<OidcConfig>,
    /// The web origins whose pages may call this server from a browser. None by default.
    pub allowed_origins: Vec<String>,
    /// Where `GET /metrics` is served, for whoever runs this server to watch it (src/metrics.rs). None by default.
    pub metrics: Option<std::net::TcpListener>,
    /// Where the audit log is sent, and how long it is kept (src/audit_out.rs). Nowhere and for good by default.
    pub audit: audit_out::Out,
    /// Whether a usage report goes to the server's makers once a day (src/telemetry.rs). Off by default.
    pub telemetry: telemetry::Usage,
    /// The origins a connection may be asked at (src/outside.rs). None by default: no connection is ever called.
    pub connection_origins: Vec<String>,
}

/// Who is calling. A token belongs to one org, and to either a person or a runner.
#[derive(Clone, Copy, Debug)]
pub struct Principal {
    pub org: Uuid,
    pub who: Who,
    /// The token they signed in with.
    pub token: Uuid,
    pub hash: [u8; 32],
    pub expires_at: DateTime<Utc>,
    /// When the token stops working unless something changes: when it expires, or sooner, when the issuer's word
    /// for its holder runs out (see `oidc::Sessions`). That time moves on each time the issuer vouches again.
    pub good_until: DateTime<Utc>,
}

/// Whether a string or a key anywhere in this holds a NUL, which the database cannot keep.
pub(crate) fn has_nul(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::String(s) => s.contains('\0'),
        serde_json::Value::Array(a) => a.iter().any(has_nul),
        serde_json::Value::Object(o) => o.iter().any(|(k, v)| k.contains('\0') || has_nul(v)),
        _ => false,
    }
}

/// An org's people and agents, by id. Small, read on every post, so it is kept in memory. It is kept until an actor
/// of the org changes: every change is announced to every instance (see `logged` in db.rs), which then drops it.
pub struct Directory {
    pub by_id: HashMap<Uuid, Arc<db::Actor>>,
}

pub struct App {
    pub pool: db::Pool,
    pub hub: Arc<hub::Hub>,
    pub admin_token: String,
    pub limits: Limits,
    /// The issuer this server trusts, if it is set to trust one.
    pub oidc: Option<oidc::Oidc>,
    pub allowed_origins: Vec<String>,
    /// The origins whoever runs this server lets it ask a connection at (src/outside.rs).
    pub connection_origins: Vec<String>,
    /// Whether this server sends usage reports (src/telemetry.rs). Anyone may ask: `GET /v1/version` says.
    pub telemetry: bool,
    /// What is counted for whoever runs this server (src/metrics.rs).
    pub metrics: metrics::Metrics,
    tokens: Mutex<HashMap<[u8; 32], (Principal, Instant)>>,
    /// Counts the times a token was forgotten, so a read that raced a revoke is not kept. Changed only with
    /// `tokens` held.
    forgotten: AtomicU64,
    /// Tokens known to be revoked or expired, and what their holder is told. Neither is ever undone, so these are
    /// refused from here for good, without a read.
    dead: Mutex<HashMap<[u8; 32], String>>,
    /// Tokens found waiting on the issuer's word, what their holder is told, and when. Unlike the dead these work
    /// again, so each is refused from here only for `LAPSED`, or until this instance hears the issuer vouch.
    lapsed: Mutex<HashMap<[u8; 32], (&'static str, Instant)>>,
    /// How many times the issuer's word has been taken here. A token read from before one is not kept as lapsed.
    proofs: AtomicU64,
    /// How many tokens can be looked up in the database at once. See `check`.
    lookups: tokio::sync::Semaphore,
    /// Tells open streams a token was revoked, so one signed in with it closes. Nil means "some may have been".
    pub revoked: tokio::sync::broadcast::Sender<Uuid>,
    /// Requests left, per caller, and wrong admin tokens left, per address.
    people: Buckets<Uuid>,
    runners: Buckets<Uuid>,
    failures: Buckets<IpAddr>,
    /// Codes for adding a machine that were not waiting, left per address. Its own count, so that a mistyped code
    /// never keeps the admin out.
    wrong_codes: Buckets<IpAddr>,
    /// Streams open, per caller.
    streams: Mutex<HashMap<Who, usize>>,
    directories: Mutex<HashMap<Uuid, Arc<Directory>>>,
    /// Counts the directories dropped, so a read that raced a change is not kept.
    dropped: AtomicU64,
    dms: Mutex<HashMap<(Uuid, Uuid), Uuid>>,
    /// Whoever waits here to hear what became of a key they sent, by its id, and the runner it went to.
    keys: Mutex<HashMap<Uuid, (Uuid, tokio::sync::oneshot::Sender<db::KeyDone>)>>,
}

/// See `App::await_key`.
pub struct KeyAwaited {
    pub done: tokio::sync::oneshot::Receiver<db::KeyDone>,
    _over: KeyOver,
}

struct KeyOver {
    app: Arc<App>,
    key: Uuid,
}

impl Drop for KeyOver {
    fn drop(&mut self) {
        self.app.keys.lock().unwrap().remove(&self.key);
    }
}

/// How long a token is trusted before it is read again. Revoking one is announced, so this only matters if the
/// announcement is lost.
const KEEP: Duration = Duration::from_secs(10);

/// How long a token found waiting on the issuer's word is refused without a read. A client that keeps asking with
/// one then costs a read this often, and a word given on another instance takes this long to count here.
const LAPSED: Duration = Duration::from_secs(2);

/// What the holder of a token is told when the issuer's word for them has run out, and for a runner's token, its
/// owner's. Short enough to be the reason a stream closes with.
const NO_PROOF: &str = "the issuer has not vouched for you lately: send a fresh ID token to POST /v1/sign-in/proof";
const NO_OWNERS_PROOF: &str =
    "the issuer has not vouched for this runner's owner lately: it works again when their app renews it";

/// What the holder of a token is told when the time of their org is up. Nothing is wrong with the token: it works
/// again if the org is given more.
const ENDED: &str = "this space's time is up, and it is closed";

/// The same, for a runner, whose token is refused as one that waits on the issuer's word is. A runner then keeps what
/// it was doing and asks again until it is let in, which those of 0.4.2 do for that answer and no other: a 403 has
/// them throw a finished reply away.
const ENDED_FOR_RUNNERS: &str = "this space's time is up, and it is closed: its runners wait until it opens again";

/// Why a good token does not work just now, as its holder is told.
fn not_now(why: &'static str) -> ApiError {
    if why == ENDED { ApiError::new(403, why) } else { ApiError::needing(401, why, "proof") }
}

/// The most dead tokens remembered. Only tokens that were once issued get in, so this is far more than there are.
const DEAD_MAX: usize = 100_000;

/// How long a token lasts, in days, unless its maker says otherwise, and the most it can be made to last.
pub const TOKEN_DAYS: i64 = 90;
pub const TOKEN_DAYS_MAX: i64 = 365;

pub fn hash_token(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// A new token for this holder: 256 random bits after a prefix that says whose it is, `harbor_p_` for a person,
/// `harbor_r_` for a runner and `harbor_s_` for a connection, which is a service. The prefix is for whoever finds one, a person or a secret scanner, to know what it is.
/// The server never reads it: who a token is for is what was stored with its hash.
pub fn new_token(who: Who) -> String {
    let prefix = match who {
        Who::Person(_) => "harbor_p_",
        Who::Runner(_) => "harbor_r_",
        Who::Service(_) => "harbor_s_",
    };
    format!("{prefix}{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// Whether this has a shape `new_token` makes, or the one it made before tokens said whose they were (`harbor_`
/// and nothing more), which still holds until each such token expires. Nothing else was ever issued, so nothing
/// else is looked up.
fn token_shaped(token: &str) -> bool {
    let Some(rest) = token.strip_prefix("harbor_") else { return false };
    let hex =
        rest.strip_prefix("p_").or_else(|| rest.strip_prefix("r_")).or_else(|| rest.strip_prefix("s_")).unwrap_or(rest);
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl App {
    /// Wait for what becomes of a key that is sent to `runner`. Begun before it is sent, so that no answer is missed, and
    /// over when what is returned is dropped.
    pub fn await_key(self: &Arc<Self>, key: Uuid, runner: Uuid) -> KeyAwaited {
        let (tell, done) = tokio::sync::oneshot::channel();
        self.keys.lock().unwrap().insert(key, (runner, tell));
        KeyAwaited { done, _over: KeyOver { app: self.clone(), key } }
    }

    fn key_done(&self, it: db::KeyDone) {
        let mut keys = self.keys.lock().unwrap();
        // Any runner can say this of any key: only the one it went to is believed.
        if keys.get(&it.id).is_some_and(|(runner, _)| *runner == it.runner)
            && let Some((_, tell)) = keys.remove(&it.id)
        {
            let _ = tell.send(it);
        }
    }

    /// Who holds this token. Each request takes one from its caller's allowance.
    ///
    /// A wrong token is refused and nothing more: failures are not counted against the caller's address. Counting
    /// them let anything at an address that kept trying a dead token, such as an editor left open after a rotate,
    /// lock out every good token there. A token is 256 random bits, so no rate of guessing finds one. What wrong
    /// tokens can cost the database is bounded in `check` instead; PROTOCOL.md says how under Limits.
    pub async fn principal(&self, token: &str) -> Result<Principal, ApiError> {
        if !token_shaped(token) {
            return Err(ApiError::new(401, "unknown token"));
        }
        let p = self.check(&hash_token(token)).await?;
        let now = Instant::now();
        let allowed = match p.who {
            Who::Person(id) => self.people.take(id, now),
            // A service is a program, as a runner is, and is given a runner's allowance.
            Who::Runner(id) | Who::Service(id) => self.runners.take(id, now),
        };
        if !allowed {
            return Err(too_many("too many requests"));
        }
        Ok(p)
    }

    /// The admin token is a secret someone chose, so it can be guessed, and wrong ones are counted per address: an
    /// address with none left is refused before its token is read, right or wrong.
    pub fn check_admin(&self, token: Option<&str>, from: IpAddr) -> Result<(), ApiError> {
        let now = Instant::now();
        if !self.failures.has(&from, now) {
            return Err(too_many("too many wrong admin tokens from this address"));
        }
        if token.is_some_and(|t| hash_token(t) == hash_token(&self.admin_token)) {
            return Ok(());
        }
        self.failures.take(from, now);
        Err(ApiError::new(401, "admin token needed"))
    }

    /// Whether this address may still try a code for adding a machine. Nobody can guess a code, but each try is a
    /// read of the database from someone with no token, so codes that are not waiting are counted per address, at
    /// the rate wrong admin tokens are.
    pub fn may_enrol(&self, from: IpAddr) -> Result<(), ApiError> {
        if self.wrong_codes.has(&from, Instant::now()) {
            return Ok(());
        }
        Err(too_many("too many codes from this address that add no machine"))
    }

    /// Count a code that was not waiting against the address it came from.
    pub fn wrong_code(&self, from: IpAddr) {
        self.wrong_codes.take(from, Instant::now());
    }

    /// Whether the token with this hash still holds, and whose it is. Takes nothing from any allowance.
    ///
    /// Three things keep tokens that do not work from costing the callers whose tokens do:
    ///   * A token found revoked or expired is remembered, and refused from then on without a read. So a client
    ///     that keeps trying its old token after a rotate reads the database once.
    ///   * Only a few lookups run at once, so tokens that were never issued can hold a few of the pool's
    ///     connections and no more. The rest are for callers who are already signed in.
    ///   * A caller whose token is due to be read again does not queue behind those lookups: a token this instance
    ///     has seen good is read without one. It is never trusted past `KEEP` without that read.
    pub async fn check(&self, hash: &[u8; 32]) -> Result<Principal, ApiError> {
        let kept = self.tokens.lock().unwrap().get(hash).copied().filter(|(p, _)| p.good_until > Utc::now());
        if let Some((p, at)) = kept
            && at.elapsed() < KEEP
        {
            return Ok(p);
        }
        if let Some(why) = self.dead.lock().unwrap().get(hash) {
            return Err(ApiError::new(401, why.clone()));
        }
        if let Some((why, at)) = self.lapsed.lock().unwrap().get(hash)
            && at.elapsed() < LAPSED
        {
            return Err(not_now(why));
        }
        // Only a token this instance has never seen good takes a lookup. One it has is read again at once.
        let _lookup = match kept {
            Some(_) => None,
            None => Some(self.lookups.acquire().await.map_err(|_| ApiError::new(500, "the server is stopping"))?),
        };
        let before = self.forgotten.load(Ordering::SeqCst);
        let proofs = self.proofs.load(Ordering::SeqCst);
        let t = db::token_by_hash(&self.pool, hash).await?.ok_or(ApiError::new(401, "unknown token"))?;
        let why = match t.revoked_at {
            Some(at) => Some(format!("this token was revoked at {}", at.format("%Y-%m-%d %H:%M UTC"))),
            None if t.expires_at <= Utc::now() => {
                Some(format!("this token expired at {}; ask for a new one", t.expires_at.format("%Y-%m-%d %H:%M UTC")))
            }
            None => None,
        };
        if let Some(why) = why {
            self.tokens.lock().unwrap().remove(hash);
            let mut dead = self.dead.lock().unwrap();
            if dead.len() >= DEAD_MAX {
                dead.clear();
            }
            dead.insert(*hash, why.clone());
            return Err(ApiError::new(401, why));
        }
        let who = t.holder().ok_or(ApiError::new(401, "unknown token"))?;
        // Not remembered as dead: it works again as soon as what is missing is there. It is remembered for a moment,
        // so that a client that keeps asking meanwhile reads the database once in that time.
        let lapse = |why: &'static str| {
            self.tokens.lock().unwrap().remove(hash);
            let mut lapsed = self.lapsed.lock().unwrap();
            if lapsed.len() >= DEAD_MAX {
                lapsed.clear();
            }
            if self.proofs.load(Ordering::SeqCst) == proofs {
                lapsed.insert(*hash, (why, Instant::now()));
            }
            Err(not_now(why))
        };
        let mut good_until = t.expires_at;
        match db::ends_at(&self.pool, t.organization_id).await? {
            Some(at) if at <= Utc::now() => {
                return lapse(match who {
                    Who::Person(_) | Who::Service(_) => ENDED,
                    Who::Runner(_) => ENDED_FOR_RUNNERS,
                });
            }
            Some(at) => good_until = good_until.min(at),
            None => {}
        }
        // A connection's token is not held to the issuer's word: no person answers for it. An org's admin made it,
        // and can revoke it or remove the connection.
        if let Some(sessions) = self.oidc.as_ref().and_then(|o| o.cfg.sessions)
            && !matches!(who, Who::Service(_))
        {
            let length = match who {
                Who::Person(_) => sessions.people,
                Who::Runner(_) | Who::Service(_) => sessions.runners,
            };
            match db::proved_at(&self.pool, who).await?.map(|at| at + length) {
                Some(until) if until > Utc::now() => good_until = good_until.min(until),
                _ => {
                    return lapse(match who {
                        Who::Person(_) => NO_PROOF,
                        Who::Runner(_) | Who::Service(_) => NO_OWNERS_PROOF,
                    });
                }
            }
        }
        let p =
            Principal { org: t.organization_id, who, token: t.id, hash: *hash, expires_at: t.expires_at, good_until };
        // A token revoked while it was being read is not kept as good: the read may be from before the revoke, and
        // the stream that hears of the revoke asks here whether its token still holds. This request alone is let by.
        let mut tokens = self.tokens.lock().unwrap();
        if self.forgotten.load(Ordering::SeqCst) == before {
            tokens.insert(*hash, (p, Instant::now()));
        }
        Ok(p)
    }

    /// The issuer vouched for someone here. Whichever tokens were waiting on that are read again when next shown.
    pub fn proved(&self) {
        let mut lapsed = self.lapsed.lock().unwrap();
        self.proofs.fetch_add(1, Ordering::SeqCst);
        lapsed.clear();
    }

    /// A token was revoked, here or on another instance. Nil means any may have been.
    pub fn forget_token(&self, id: Uuid) {
        {
            let mut tokens = self.tokens.lock().unwrap();
            self.forgotten.fetch_add(1, Ordering::SeqCst);
            tokens.retain(|_, (p, _)| !id.is_nil() && p.token != id);
        }
        let _ = self.revoked.send(id);
    }

    /// The org's tokens are to be read again when next shown to this instance. Its open streams hear from the database.
    pub fn forget_tokens_of(&self, org: Uuid) {
        let mut tokens = self.tokens.lock().unwrap();
        self.forgotten.fetch_add(1, Ordering::SeqCst);
        tokens.retain(|_, (p, _)| p.org != org);
    }

    /// Count a stream as open for as long as the guard lives. Refused if the caller has as many open as allowed.
    pub fn open_stream(self: &Arc<Self>, who: Who) -> Result<StreamGuard, ApiError> {
        let mut open = self.streams.lock().unwrap();
        let n = open.entry(who).or_default();
        if *n >= self.limits.streams {
            return Err(too_many(format!("at most {} streams can be open at once", self.limits.streams)));
        }
        *n += 1;
        self.metrics.streams_opened.fetch_add(1, Ordering::Relaxed);
        Ok(StreamGuard { app: self.clone(), who })
    }

    /// How many streams are open on this instance now: people's, and runners'.
    pub fn streams_open(&self) -> (usize, usize) {
        let open = self.streams.lock().unwrap();
        let of =
            |runner: bool| open.iter().filter(|(who, _)| matches!(who, Who::Runner(_)) == runner).map(|(_, n)| n).sum();
        (of(false), of(true))
    }

    pub async fn directory(&self, org: Uuid) -> Result<Arc<Directory>, ApiError> {
        if let Some(d) = self.directories.lock().unwrap().get(&org) {
            return Ok(d.clone());
        }
        // A change announced while this read is under way must not be lost to it, so the read is kept only if no
        // directory was dropped meanwhile.
        let before = self.dropped.load(Ordering::SeqCst);
        let actors = db::actors(&self.pool, org).await?;
        let d = Arc::new(Directory { by_id: actors.into_iter().map(|a| (a.id, Arc::new(a))).collect() });
        let mut kept = self.directories.lock().unwrap();
        if self.dropped.load(Ordering::SeqCst) == before {
            kept.insert(org, d.clone());
        }
        Ok(d)
    }

    /// The actor with this id. One this instance has not heard of yet may have been made a moment ago on another
    /// instance, so a miss is checked against the database once before it is believed.
    pub async fn actor(&self, org: Uuid, id: Uuid) -> Result<Option<Arc<db::Actor>>, ApiError> {
        if let Some(a) = self.directory(org).await?.by_id.get(&id) {
            return Ok(Some(a.clone()));
        }
        self.forget_directory(org);
        Ok(self.directory(org).await?.by_id.get(&id).cloned())
    }

    pub fn forget_directory(&self, org: Uuid) {
        let mut kept = self.directories.lock().unwrap();
        self.dropped.fetch_add(1, Ordering::SeqCst);
        kept.remove(&org);
    }

    /// An actor of this org was made or changed, here or on another instance: drop the directory, and wake the tail
    /// for the event that says so.
    pub fn directory_changed(&self, org: Uuid) {
        self.forget_directory(org);
        self.hub.poke(org);
    }

    /// The org that everyone the issuer signs in may join, if there is one.
    pub fn everyone_joins(&self) -> Option<db::Said<'_>> {
        self.oidc.as_ref()?.cfg.everyone_joins.as_deref().map(db::Said::of)
    }

    /// The direct-message conversation between two actors. It never changes once made, so it is remembered for good.
    pub async fn dm(&self, org: Uuid, a: Uuid, b: Uuid) -> Result<Uuid, ApiError> {
        let key = if a < b { (a, b) } else { (b, a) };
        if let Some(t) = self.dms.lock().unwrap().get(&key) {
            return Ok(*t);
        }
        let t = db::dm_conversation(&self.pool, org, a, b).await?;
        self.dms.lock().unwrap().insert(key, t);
        Ok(t)
    }
}

/// Counts one open stream; see `App::open_stream`.
pub struct StreamGuard {
    app: Arc<App>,
    who: Who,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let mut open = self.app.streams.lock().unwrap();
        if let Some(n) = open.get_mut(&self.who) {
            *n -= 1;
            if *n == 0 {
                open.remove(&self.who);
            }
        }
    }
}

fn too_many(why: impl Into<String>) -> ApiError {
    ApiError::new(429, why)
}

/// An error as the caller sees it: a status and one line of why, and for one a program can put right, what it
/// `needs` to send.
#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String, pub Option<&'static str>);

impl ApiError {
    /// What is refused under a pause that leaves each person their own computers, and why it is paused.
    pub fn only_own(reason: Option<&str>) -> Self {
        let (status, why) = db::Refusal::OnlyOwn.answer();
        Self::new(status, reason.map_or_else(|| why.to_owned(), |more| format!("{why}: {more}")))
    }

    pub fn new(status: u16, why: impl Into<String>) -> Self {
        Self(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), why.into(), None)
    }

    pub fn needing(status: u16, why: impl Into<String>, needs: &'static str) -> Self {
        Self(Self::new(status, "").0, why.into(), Some(needs))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = serde_json::json!({"error": self.1});
        if let Some(needs) = self.2 {
            body["needs"] = needs.into();
        }
        let mut r = (self.0, axum::Json(body)).into_response();
        if self.0 == StatusCode::TOO_MANY_REQUESTS {
            r.headers_mut().insert("retry-after", axum::http::HeaderValue::from_static("1"));
        }
        r
    }
}

impl From<diesel::result::Error> for ApiError {
    fn from(e: diesel::result::Error) -> Self {
        use diesel::result::{DatabaseErrorKind as K, Error as E};
        if let Some(r) = db::Refusal::of(&e) {
            let (status, why) = r.answer();
            return match db::Refusal::detail(&e) {
                Some(more) if r == db::Refusal::AsksPaused => {
                    Self::new(status, format!("asking agents is paused in this space: {more}"))
                }
                Some(more) if r == db::Refusal::OnlyOwn => Self::only_own(Some(more)),
                Some(most) if r == db::Refusal::OrgFull => Self::new(
                    status,
                    format!("this space is full: it has room for {most} people, and an open invite takes a place"),
                ),
                _ => Self::new(status, why),
            };
        }
        match &e {
            E::NotFound => Self::new(404, "not found"),
            E::DatabaseError(K::UniqueViolation, _) => Self::new(409, "that already exists"),
            E::DatabaseError(K::ForeignKeyViolation, _) => {
                Self::new(422, "that refers to something outside this space or that does not exist")
            }
            _ => {
                tracing::error!("database error: {e}");
                Self::new(500, "database error")
            }
        }
    }
}

impl App {
    /// `pool_size` is how many connections `pool` keeps. A quarter of them, and at least one, can be looking tokens
    /// up at once.
    fn new(pool: db::Pool, pool_size: usize, admin_token: String, limits: Limits) -> App {
        App {
            hub: hub::Hub::new(pool.clone()),
            pool,
            admin_token,
            oidc: None,
            allowed_origins: Vec::new(),
            connection_origins: Vec::new(),
            telemetry: false,
            metrics: metrics::Metrics::default(),
            tokens: Mutex::default(),
            forgotten: AtomicU64::new(0),
            dead: Mutex::default(),
            lapsed: Mutex::default(),
            proofs: AtomicU64::new(0),
            lookups: tokio::sync::Semaphore::new((pool_size / 4).max(1)),
            revoked: tokio::sync::broadcast::channel(64).0,
            people: Buckets::new(limits.person),
            runners: Buckets::new(limits.runner),
            failures: Buckets::new(limits.wrong_admin),
            wrong_codes: Buckets::new(limits.wrong_admin),
            streams: Mutex::default(),
            limits,
            directories: Mutex::default(),
            dropped: AtomicU64::new(0),
            dms: Mutex::default(),
            keys: Mutex::default(),
        }
    }
}

/// How long `serve` waits to hear announcements before it gives up, having answered nobody. Only metrics are served meanwhile.
const LISTEN_WITHIN: Duration = Duration::from_secs(30);

/// How often the connection that hears announcements is asked whether it still does (see `db::Probe`). One that
/// died without a word is made again within twice this.
const LISTEN_PROBE: Duration = Duration::from_secs(10);

pub async fn serve(listener: tokio::net::TcpListener, cfg: Config) -> anyhow::Result<()> {
    db::migrate(&cfg.database_url, &cfg.database_tls).await?;
    let pool = db::pool(&cfg.database_url, &cfg.database_tls, cfg.pool)?;
    match db::over_tls(&pool).await {
        Ok(true) => tracing::info!("Postgres is reached over TLS"),
        Ok(false) => tracing::info!(
            "Postgres is reached without TLS, which is right only where nobody else is on the network between: \
             sslmode=require in DATABASE_URL refuses it"
        ),
        Err(e) => tracing::warn!("could not ask Postgres whether the connection is over TLS: {e}"),
    }
    if let Some(said) = cfg.oidc.as_ref().and_then(|o| o.everyone_joins.as_deref()) {
        api::slug(said).map_err(|e| anyhow::anyhow!("SB_OIDC_JOIN: {}", e.1))?;
        // It may be made later, as an installer does, so this is no reason not to start.
        if db::org_said(&pool, db::Said::of(said)).await?.is_none() {
            tracing::warn!("SB_OIDC_JOIN: there is no org {said} yet, so nobody can join it");
        }
    }
    let about = telemetry::About::of(&cfg);
    let mut app = App::new(pool, cfg.pool, cfg.admin_token, cfg.limits);
    app.oidc = cfg.oidc.map(oidc::Oidc::new);
    app.allowed_origins = cfg.allowed_origins;
    app.connection_origins = cfg.connection_origins;
    app.telemetry = cfg.telemetry.on;
    app.metrics.database = Some((cfg.database_url.clone(), cfg.database_tls.clone()));
    let app = Arc::new(app);

    // What every instance announces arrives here: posts, which wake this instance's tails, and changes to who is
    // in an org, which also drop the directory kept for it.
    let (heard_tx, mut heard_rx) = tokio::sync::mpsc::unbounded_channel();
    let (url, tls) = (cfg.database_url.clone(), cfg.database_tls.clone());
    let listening_app = app.clone();
    tokio::spawn(async move {
        loop {
            let listening = &listening_app.metrics.listening;
            let heard = || listening_app.metrics.heard();
            let probe = db::Probe { pool: &listening_app.pool, every: LISTEN_PROBE, heard: &heard };
            if let Err(e) = db::listen(url.clone(), tls.clone(), heard_tx.clone(), listening, probe).await {
                tracing::warn!("listen: {e}; reconnecting");
            }
            listening.send_replace(false);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    let listener_app = app.clone();
    let (listening_tx, listening) = tokio::sync::oneshot::channel();
    let mut listening_tx = Some(listening_tx);
    tokio::spawn(async move {
        let app = listener_app;
        while let Some(heard) = heard_rx.recv().await {
            match heard {
                Heard::Event(org) => app.hub.poke(org),
                Heard::Directory(org) => app.directory_changed(org),
                // A runner arrived or left. Push it as the listing would show it, so no client needs to ask on a
                // timer; like a delta, it is never stored or replayed.
                Heard::Runner(id) => match db::runner_row(&app.pool, id, app.limits.silent()).await {
                    Ok(Some(it)) => app.hub.passing(
                        it.organization_id,
                        None,
                        None,
                        serde_json::json!({"kind": "runner.changed", "body": it}).to_string(),
                    ),
                    Ok(None) => {}
                    Err(e) => tracing::warn!("could not read runner {id} to announce it: {e}"),
                },
                Heard::Gone(org) => {
                    app.forget_directory(org);
                    app.hub.forget(org);
                }
                Heard::Token(id) => app.forget_token(id),
                Heard::Key(it) => {
                    let said = serde_json::json!({"kind": "runner.key", "body": {"id": it.id, "name": it.name, "sealed": it.sealed}});
                    app.hub.to_runner(it.org, it.runner, said.to_string());
                }
                Heard::KeyDone(it) => app.key_done(it),
                // Anything may have been announced while the connection was down, so nothing kept is trusted.
                Heard::Listening => {
                    app.metrics.listens.fetch_add(1, Ordering::Relaxed);
                    app.forget_token(Uuid::nil());
                    let orgs: Vec<Uuid> = app.directories.lock().unwrap().keys().copied().collect();
                    orgs.into_iter().for_each(|org| app.forget_directory(org));
                    app.hub.poke_all();
                    if let Some(first) = listening_tx.take() {
                        let _ = first.send(());
                    }
                }
            }
        }
    });

    if let Some(listener) = cfg.metrics {
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        tracing::info!("metrics are at http://{}/metrics", listener.local_addr()?);
        let router = metrics::router(app.clone());
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, router).await {
                tracing::error!("metrics are no longer served: {e}");
            }
        });
    }

    // Nobody is answered until this instance hears what is announced. A runner's arrival is pushed only when it is
    // heard, and never again: one that arrived before then would be here and no stream would have been told. Metrics
    // are served already, and say it is not listening yet.
    //
    // It is not waited for without end: a server that holds its port and answers nothing looks up and is not. One
    // that cannot hear would serve tokens that were revoked elsewhere, so it stops and says why instead.
    match tokio::time::timeout(LISTEN_WITHIN, listening).await {
        Ok(heard) => heard.map_err(|_| anyhow::anyhow!("what listens for announcements stopped before it began"))?,
        Err(_) => anyhow::bail!(
            "no connection to the database for hearing announcements within {} seconds (is it out of connections?); no request was answered",
            LISTEN_WITHIN.as_secs()
        ),
    }
    tracing::info!("hearing announcements; serving");
    audit_out::start(&app, cfg.audit);
    telemetry::start(&app, cfg.telemetry, about);
    // The caller's address is kept with each request, for limiting wrong admin tokens.
    axum::serve(listener, api::router(app).into_make_service_with_connect_info::<std::net::SocketAddr>()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use diesel::result::{DatabaseErrorInformation, DatabaseErrorKind as K, Error as E};
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    struct Info(&'static str, Option<&'static str>);
    impl DatabaseErrorInformation for Info {
        fn message(&self) -> &str {
            self.0
        }
        fn details(&self) -> Option<&str> {
            None
        }
        fn hint(&self) -> Option<&str> {
            None
        }
        fn table_name(&self) -> Option<&str> {
            None
        }
        fn column_name(&self) -> Option<&str> {
            None
        }
        fn constraint_name(&self) -> Option<&str> {
            self.1
        }
        fn statement_position(&self) -> Option<i32> {
            None
        }
    }

    fn db(kind: K, message: &'static str, constraint: Option<&'static str>) -> E {
        E::DatabaseError(kind, Box::new(Info(message, constraint)))
    }

    /// Only the reason `sb_append` names is read. Whatever a message says, the caller is never shown it.
    #[rstest]
    #[case::not_found(E::NotFound, 404, "not found")]
    #[case::taken(
        db(K::UniqueViolation, "duplicate key value violates unique constraint", Some("event_idempotency_key")),
        409,
        "that already exists"
    )]
    #[case::other_org(
        db(K::ForeignKeyViolation, "violates foreign key constraint", None),
        422,
        "that refers to something outside this space or that does not exist"
    )]
    #[case::refused(db(K::Unknown, "anything at all", Some("task_closed")), 409, "the task is already closed")]
    #[case::refused_forbidden(
        db(K::Unknown, "", Some("sender_not_in_conversation")),
        403,
        "the sender is not in that conversation"
    )]
    #[case::message_that_looks_like_a_status(db(K::Unknown, "200 fine", None), 500, "database error")]
    #[case::unknown_reason(db(K::Unknown, "409 closed", Some("not_a_reason")), 500, "database error")]
    #[case::reason_on_a_real_constraint(
        db(K::CheckViolation, "violates check constraint", Some("task_closed")),
        500,
        "database error"
    )]
    #[case::rolled_back(E::RollbackTransaction, 500, "database error")]
    fn database_errors(#[case] e: E, #[case] status: u16, #[case] why: &str) {
        let got = ApiError::from(e);
        assert_eq!((got.0.as_u16(), got.1.as_str()), (status, why));
    }

    /// Every reason the schema raises is one the server knows, so none of them becomes a 500.
    #[test]
    fn every_reason_the_schema_raises_is_known() {
        let sql: String = db::MIGRATIONS.iter().map(|(_, sql)| *sql).collect();
        let reasons: Vec<&str> =
            sql.split("USING CONSTRAINT = '").skip(1).map(|rest| rest.split('\'').next().unwrap()).collect();
        // But for what guards the audit log: no request changes or deletes an entry, so that one is a 500 if seen.
        let guards = sql.matches("RAISE EXCEPTION 'the audit log is only added to'").count();
        assert_eq!(reasons.len() + guards, sql.matches("RAISE EXCEPTION").count(), "every RAISE names its reason");
        for r in reasons {
            let e = db(K::Unknown, "", Some(Box::leak(r.to_owned().into_boxed_str())));
            assert!(db::Refusal::of(&e).is_some(), "`{r}` is raised by the schema but is not a Refusal");
        }
    }

    /// An app whose database is not there: anything that reads it is a 500, so a 401 or an Ok was answered from memory.
    fn app_without_a_database() -> App {
        App::new(
            db::pool("postgres://nobody@127.0.0.1:1/nothing", &postgres::Tls::system(), 4).unwrap(),
            4,
            "admin".into(),
            Limits::default(),
        )
    }

    fn someone(hash: [u8; 32]) -> Principal {
        Principal {
            org: Uuid::nil(),
            who: Who::Person(Uuid::nil()),
            token: Uuid::nil(),
            hash,
            expires_at: Utc::now() + chrono::Duration::days(1),
            good_until: Utc::now() + chrono::Duration::days(1),
        }
    }

    fn status<T>(r: Result<T, ApiError>) -> u16 {
        r.map_or_else(|e| e.0.as_u16(), |_| 200)
    }

    #[rstest]
    #[case::a_persons(&new_token(Who::Person(Uuid::nil())), true)]
    #[case::a_runners(&new_token(Who::Runner(Uuid::nil())), true)]
    #[case::one_from_before_the_prefixes(&format!("harbor_{}", "a".repeat(64)), true)]
    #[case::another_prefix(&format!("harbor_x_{}", "a".repeat(64)), false)]
    #[case::a_prefix_twice(&format!("harbor_p_r_{}", "a".repeat(62)), false)]
    #[case::empty("", false)]
    #[case::no_prefix(&"a".repeat(64), false)]
    #[case::short("harbor_abc", false)]
    #[case::long(&format!("harbor_{}", "a".repeat(65)), false)]
    #[case::upper(&format!("harbor_{}", "A".repeat(64)), false)]
    #[case::not_hex(&format!("harbor_{}", "g".repeat(64)), false)]
    fn only_what_new_token_makes_is_token_shaped(#[case] token: &str, #[case] shaped: bool) {
        assert_eq!(token_shaped(token), shaped);
    }

    #[tokio::test]
    async fn a_token_of_the_wrong_shape_is_refused_without_a_read() {
        let app = app_without_a_database();
        assert_eq!(status(app.principal("not a token").await), 401);
        assert_eq!(
            status(app.principal(&new_token(Who::Person(Uuid::nil()))).await),
            500,
            "one of the right shape is looked up"
        );
    }

    #[tokio::test]
    async fn a_token_known_to_be_dead_is_refused_without_a_read() {
        let app = app_without_a_database();
        let token = new_token(Who::Person(Uuid::nil()));
        app.dead.lock().unwrap().insert(hash_token(&token), "this token was revoked".into());
        let refused = app.principal(&token).await.unwrap_err();
        assert_eq!((refused.0.as_u16(), refused.1.as_str()), (401, "this token was revoked"));
    }

    /// A token seen good before is read again without a lookup, and is never trusted past `KEEP` without that read.
    #[tokio::test]
    async fn a_signed_in_caller_does_not_wait_behind_other_lookups() {
        let app = app_without_a_database();
        let _taken = app.lookups.acquire_many(app.lookups.available_permits() as u32).await.unwrap();
        let hash = hash_token(&new_token(Who::Person(Uuid::nil())));
        app.tokens.lock().unwrap().insert(hash, (someone(hash), Instant::now()));
        assert_eq!(status(app.check(&hash).await), 200, "within `KEEP` it is answered from memory");

        let due = Instant::now() - KEEP - Duration::from_secs(1);
        app.tokens.lock().unwrap().insert(hash, (someone(hash), due));
        assert_eq!(status(app.check(&hash).await), 500, "once due it is read again, though every lookup is taken");

        let never_seen = hash_token(&new_token(Who::Person(Uuid::nil())));
        let waits = tokio::time::timeout(Duration::from_millis(50), app.check(&never_seen)).await;
        assert!(waits.is_err(), "one never seen waits for a lookup");
    }

    #[test]
    fn a_429_says_when_to_retry() {
        let r = too_many("slow down").into_response();
        assert_eq!((r.status().as_u16(), r.headers()["retry-after"].to_str().unwrap()), (429, "1"));
        assert!(ApiError::new(401, "no").into_response().headers().get("retry-after").is_none());
    }
}
