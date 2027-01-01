//! Extensions: outside services that work with an org through this API. The server keeps an extension's name, its
//! tokens and which agents it is on for. It does not know what any of them does.
//!
//!   GET  /v1/extensions                      the org's extensions
//!   POST /v1/extensions                      name one, and be given its first token (an org admin)
//!   POST /v1/extensions/{id}/tokens          another token for it (an org admin)
//!   POST /v1/extensions/{id}/address         say where it is asked, or that it is not (an org admin)
//!   POST /v1/extensions/{id}/remove          remove it: its tokens stop working (an org admin)
//!   POST /v1/tokens/revoke-all               with `extension`: stop every token of one at once (an org admin)
//!   GET  /v1/extensions/agents               for the extension itself: the agents it is on for, with their settings
//!   GET  /v1/agents/{id}/extensions          an agent's switches (its owner)
//!   POST /v1/agents/{id}/extensions/{name}   switch one on or off for an agent, with settings (its owner)
//!   POST /v1/readable                        for the extension itself: whether someone may read what it read
//!
//! An extension's token (`harbor_s_`) reads as the agents the extension is on for: `/v1/events`, `/v1/stream` and
//! `/v1/tasks` give it what those agents may read, by the reading rule, and no other conversation or task. It sees
//! the org's directory, as everyone in the org does. It posts nothing.

use super::*;

/// The most an agent's settings for one extension can be, as JSON written with no spaces, in bytes. The database
/// holds them to twice that as it writes them, with a space after each colon and comma, which this can never reach.
const SETTINGS_MAX: usize = 32768;

/// Whether a string or a key anywhere in this holds a NUL, which the database cannot keep.
fn has_nul(v: &Value) -> bool {
    match v {
        Value::String(s) => s.contains('\0'),
        Value::Array(a) => a.iter().any(has_nul),
        Value::Object(o) => o.iter().any(|(k, v)| k.contains('\0') || has_nul(v)),
        _ => false,
    }
}

fn extension_name(s: &str) -> Result<&str, ApiError> {
    let ok = s.len() <= 32
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(s)
    } else {
        Err(ApiError::new(
            422,
            "an extension's name is 1 to 32 characters: lower-case letters, digits and hyphens, a letter first",
        ))
    }
}

async fn admin_only(app: &App, p: Principal) -> Result<(), ApiError> {
    if is_org_admin(app, p).await? {
        Ok(())
    } else {
        Err(ApiError::new(403, "only an admin of the org names and removes extensions"))
    }
}

pub(super) async fn extensions(State(app): Ctx, p: Principal) -> Reply {
    let mut all = db::extensions(&app.pool, p.org).await?;
    // An extension is shown itself. People are shown all of them, to know what can be switched on.
    if let Who::Service(me) = p.who {
        all.retain(|x| x.id == me);
    }
    Ok(Json(json!({"extensions": all})))
}

#[derive(Deserialize)]
pub(super) struct NewExtension {
    name: String,
    /// How long its first token lasts.
    days: Option<i64>,
    /// Where it is asked (src/extend.rs). Without one it only reads.
    url: Option<String>,
}

/// What goes with each question to an extension: 256 random bits after a prefix that says what it is.
fn new_secret() -> String {
    format!("harbor_x_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn address(app: &App, url: &str) -> Result<String, ApiError> {
    extend::address(app, url).map_err(|why| ApiError::new(422, why))
}

pub(super) async fn new_extension(State(app): Ctx, p: Principal, Json(b): Json<NewExtension>) -> Reply {
    admin_only(&app, p).await?;
    let name = extension_name(&b.name)?.to_owned();
    let expires_at = expiry(b.days)?;
    let url = b.url.as_deref().map(|url| address(&app, url)).transpose()?;
    // The extension and its token are made even if the caller hangs up, so none is left without a token. One that
    // is, because making the token failed, is given one with `POST /v1/extensions/{id}/tokens`.
    audit::spawn(async move {
        let made = db::create_extension(&app.pool, p.org, &name)
            .await?
            .ok_or(ApiError::new(409, format!("this org already has an extension called {name}")))?;
        let (token, t) = issue(&app, p.org, Who::Service(made.id), "", expires_at, None, Some(&p)).await?;
        let mut v = json!(made);
        v["token"] = issued(token, &t).0;
        if let Some(url) = url {
            let secret = new_secret();
            db::set_extension_address(&app.pool, p.org, made.id, Some((&url, &secret))).await?;
            (v["url"], v["secret"]) = (json!(url), json!(secret));
        }
        Ok(Json(v))
    })
    .await
    .map_err(|e| ApiError::new(500, format!("making the extension stopped: {e}")))?
}

#[derive(Deserialize)]
pub(super) struct Address {
    /// Where it is asked, or null: it is asked nothing more.
    url: Option<String>,
}

/// Say where an extension is asked. Each time, it is given a new secret, shown here once: the one before stops being
/// sent.
pub(super) async fn set_address(
    State(app): Ctx,
    p: Principal,
    Path(extension): Path<String>,
    Json(b): Json<Address>,
) -> Reply {
    admin_only(&app, p).await?;
    let extension = id(&extension)?;
    let url = b.url.as_deref().map(|url| address(&app, url)).transpose()?;
    let secret = url.as_ref().map(|_| new_secret());
    let set = db::set_extension_address(&app.pool, p.org, extension, url.as_deref().zip(secret.as_deref()))
        .await?
        .ok_or(ApiError::new(404, "no such extension"))?;
    let mut v = json!(set);
    if let Some(secret) = secret {
        v["secret"] = json!(secret);
    }
    Ok(Json(v))
}

#[derive(Deserialize)]
pub(super) struct Readable {
    /// Whose reading is asked about: a person or an agent of the org.
    actor: String,
    /// What was read: a conversation, and the seq of something in it.
    events: Vec<Read>,
}

#[derive(Deserialize)]
pub(super) struct Read {
    conversation: String,
    seq: i64,
}

/// The most that one question to `/v1/readable` asks about.
const READABLE_MAX: usize = 500;

/// For an extension: whether someone may read what it read, by the reading rule, so that the rule is in one place.
/// It is told of nothing it may not read itself: for that the answer is false, whoever is asked about.
pub(super) async fn readable(State(app): Ctx, p: Principal, Json(b): Json<Readable>) -> Reply {
    if !matches!(p.who, Who::Service(_)) {
        return Err(ApiError::new(403, "only an extension asks this"));
    }
    if b.events.len() > READABLE_MAX {
        return Err(ApiError::new(422, format!("at most {READABLE_MAX} at a time")));
    }
    let actor = id(&b.actor)?;
    if !app.directory(p.org).await?.by_id.contains_key(&actor) {
        return Err(no_one(actor));
    }
    let mut asked = Vec::with_capacity(b.events.len());
    for e in &b.events {
        if e.seq < 1 {
            return Err(ApiError::new(422, "a seq is 1 or more"));
        }
        asked.push((id(&e.conversation)?, e.seq));
    }
    let mine = db::scope(&app.pool, p.org, readers(&app, p).await?).await?;
    let theirs = db::scope(&app.pool, p.org, vec![actor]).await?;
    // What is at each seq: only something posted in that conversation can be read there, and a task's owner reads
    // what was part of the task wherever it was.
    let seqs: Vec<i64> = asked.iter().map(|a| a.1).collect();
    let posted = db::posted_at(&app.pool, p.org, &seqs).await?;
    let readable: Vec<bool> = asked
        .into_iter()
        .map(|(c, seq)| match posted.get(&seq) {
            Some((Some(at), owner)) if *at == c => {
                mine.reads(Some(c), seq, *owner) && theirs.reads(Some(c), seq, *owner)
            }
            _ => false,
        })
        .collect();
    Ok(Json(json!({"readable": readable})))
}

#[derive(Deserialize, Default)]
pub(super) struct Days {
    #[serde(default)]
    label: String,
    days: Option<i64>,
}

/// Another token for an extension: for when its own ran out before it made itself the next one, or was lost.
pub(super) async fn new_extension_token(
    State(app): Ctx,
    p: Principal,
    Path(extension): Path<String>,
    b: Option<Json<Days>>,
) -> Reply {
    admin_only(&app, p).await?;
    let b = b.map(|b| b.0).unwrap_or_default();
    let who = Who::Service(id(&extension)?);
    let (token, t) = issue(&app, p.org, who, &b.label, expiry(b.days)?, Some(most_tokens(who)), Some(&p)).await?;
    Ok(issued(token, &t))
}

pub(super) async fn remove_extension(State(app): Ctx, p: Principal, Path(extension): Path<String>) -> Reply {
    admin_only(&app, p).await?;
    let extension = id(&extension)?;
    let (gone, revoked) = db::remove_extension(&app.pool, p.org, extension)
        .await?
        .ok_or(ApiError::new(404, format!("this org has no extension with the id {extension}")))?;
    for t in &revoked {
        app.forget_token(*t);
    }
    Ok(Json(json!(gone)))
}

/// For an extension: the agents it is on for, each with the settings its owner gave.
pub(super) async fn served(State(app): Ctx, p: Principal) -> Reply {
    let Who::Service(me) = p.who else {
        return Err(ApiError::new(403, "only an extension asks which agents it is on for"));
    };
    Ok(Json(json!({"agents": db::switches(&app.pool, p.org, None, Some(me)).await?})))
}

/// The agent and the person calling, if they own it, or are an admin of the org: an admin sees any agent's switches
/// and switches them off, so that one whose owner is away or gone is not left on. Says whether they own it.
async fn owned(app: &App, p: Principal, agent: &str) -> Result<(Uuid, Uuid, bool), ApiError> {
    let Who::Person(person) = p.who else {
        return Err(ApiError::new(403, "an agent's extensions are set by the person who owns it"));
    };
    let agent = id(agent)?;
    match app.actor(p.org, agent).await? {
        Some(a) if a.kind == "agent" && a.owner_id == Some(person) => Ok((agent, person, true)),
        Some(a) if a.kind == "agent" && is_org_admin(app, p).await? => Ok((agent, person, false)),
        Some(a) if a.kind == "agent" => Err(ApiError::new(403, "only the agent's owner sets its extensions")),
        _ => Err(ApiError::new(404, format!("no agent here has the id {agent}"))),
    }
}

pub(super) async fn agent_extensions(State(app): Ctx, p: Principal, Path(agent): Path<String>) -> Reply {
    let (agent, ..) = owned(&app, p, &agent).await?;
    Ok(Json(json!({"extensions": db::switches(&app.pool, p.org, Some(agent), None).await?})))
}

#[derive(Deserialize)]
pub(super) struct SetSwitch {
    on: bool,
    /// What the extension is to make of this agent. Left out, the settings stay as they were.
    settings: Option<Value>,
}

/// Switch an extension on or off for an agent. Its runner hears that the agent changed and starts its next turn in a
/// new session; the extension reads as the agent from then on, or no longer.
pub(super) async fn set_agent_extension(
    State(app): Ctx,
    p: Principal,
    Path((agent, name)): Path<(String, String)>,
    Json(b): Json<SetSwitch>,
) -> Reply {
    let (agent, person, theirs) = owned(&app, p, &agent).await?;
    if !theirs && (b.on || b.settings.is_some()) {
        return Err(ApiError::new(403, "only the agent's owner sets its extensions: an admin switches one off"));
    }
    let name = extension_name(&name)?;
    if let Some(settings) = &b.settings
        && (!settings.is_object() || settings.to_string().len() > SETTINGS_MAX || has_nul(settings))
    {
        return Err(ApiError::new(
            422,
            format!("settings are a JSON object of at most {SETTINGS_MAX} bytes, with no NUL in any string"),
        ));
    }
    let set = db::SetSwitch {
        agent,
        by: person,
        owner: theirs.then_some(person),
        name,
        on: b.on,
        settings: b.settings.as_ref(),
    };
    let set = match db::set_switch(&app.pool, p.org, set).await {
        // The database writes a number out in full, so settings within the limit here can pass its own.
        Err(diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::CheckViolation, info))
            if info.constraint_name() == Some("agent_extension_settings_check") =>
        {
            return Err(ApiError::new(422, "settings are too large as the database writes them: use smaller numbers"));
        }
        set => set?,
    };
    match set {
        db::Switched::Set(s) => {
            app.directory_changed(p.org);
            Ok(Json(json!(s)))
        }
        db::Switched::NotTheirs => Err(ApiError::new(403, "only the agent's owner sets its extensions")),
        db::Switched::NoExtension => Err(ApiError::new(404, format!("this org has no extension called {name}"))),
    }
}
