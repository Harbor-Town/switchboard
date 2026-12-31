//! Extensions: outside services that work with an org through this API. The server keeps an extension's name, its
//! tokens and which agents it is on for. It does not know what any of them does.
//!
//!   GET  /v1/extensions                      the org's extensions
//!   POST /v1/extensions                      name one, and be given its first token (an org admin)
//!   POST /v1/extensions/{id}/tokens          another token for it (an org admin)
//!   POST /v1/extensions/{id}/remove          remove it: its tokens stop working (an org admin)
//!   POST /v1/tokens/revoke-all               with `extension`: stop every token of one at once (an org admin)
//!   GET  /v1/extensions/agents               for the extension itself: the agents it is on for, with their settings
//!   GET  /v1/agents/{id}/extensions          an agent's switches (its owner)
//!   POST /v1/agents/{id}/extensions/{name}   switch one on or off for an agent, with settings (its owner)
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
}

pub(super) async fn new_extension(State(app): Ctx, p: Principal, Json(b): Json<NewExtension>) -> Reply {
    admin_only(&app, p).await?;
    let name = extension_name(&b.name)?.to_owned();
    let expires_at = expiry(b.days)?;
    // The extension and its token are made even if the caller hangs up, so none is left without a token. One that
    // is, because making the token failed, is given one with `POST /v1/extensions/{id}/tokens`.
    audit::spawn(async move {
        let made = db::create_extension(&app.pool, p.org, &name)
            .await?
            .ok_or(ApiError::new(409, format!("this org already has an extension called {name}")))?;
        let (token, t) = issue(&app, p.org, Who::Service(made.id), "", expires_at, None, Some(&p)).await?;
        let mut v = json!(made);
        v["token"] = issued(token, &t).0;
        Ok(Json(v))
    })
    .await
    .map_err(|e| ApiError::new(500, format!("making the extension stopped: {e}")))?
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

/// The agent, if the caller is the person who owns it.
async fn owned(app: &App, p: Principal, agent: &str) -> Result<(Uuid, Uuid), ApiError> {
    let Who::Person(owner) = p.who else {
        return Err(ApiError::new(403, "an agent's extensions are set by the person who owns it"));
    };
    let agent = id(agent)?;
    match app.actor(p.org, agent).await? {
        Some(a) if a.kind == "agent" && a.owner_id == Some(owner) => Ok((agent, owner)),
        Some(a) if a.kind == "agent" => Err(ApiError::new(403, "only the agent's owner sets its extensions")),
        _ => Err(ApiError::new(404, format!("no agent here has the id {agent}"))),
    }
}

pub(super) async fn agent_extensions(State(app): Ctx, p: Principal, Path(agent): Path<String>) -> Reply {
    let (agent, _) = owned(&app, p, &agent).await?;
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
    let (agent, owner) = owned(&app, p, &agent).await?;
    let name = extension_name(&name)?;
    if let Some(settings) = &b.settings
        && (!settings.is_object() || settings.to_string().len() > SETTINGS_MAX || has_nul(settings))
    {
        return Err(ApiError::new(
            422,
            format!("settings are a JSON object of at most {SETTINGS_MAX} bytes, with no NUL in any string"),
        ));
    }
    match db::set_switch(&app.pool, p.org, agent, owner, name, b.on, b.settings.as_ref()).await? {
        db::Switched::Set(s) => {
            app.directory_changed(p.org);
            Ok(Json(json!(s)))
        }
        db::Switched::NotTheirs => Err(ApiError::new(403, "only the agent's owner sets its extensions")),
        db::Switched::NoExtension => Err(ApiError::new(404, format!("this org has no extension called {name}"))),
    }
}
