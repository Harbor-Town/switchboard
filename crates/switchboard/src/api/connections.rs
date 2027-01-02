//! Connections: what an org's agents can be given from outside. An extension is an MCP server: a list of tools, which
//! this server calls for an agent. A module is a service that works with the org through this API, as far as an admin
//! gave it leave to. The server does not know what any of them does (src/outside.rs is how they are asked).
//!
//!   GET  /v1/connections                            the org's connections, and the agents each is on for
//!   POST /v1/connections/look                       what is at an address, before it is added (an org admin)
//!   POST /v1/connections                            add one (an org admin)
//!   POST /v1/connections/{id}/refresh               read its tools again (an org admin)
//!   POST /v1/connections/{id}/tokens                another token for a module (an org admin)
//!   POST /v1/connections/{id}/address               say where a module is asked, or that it is not (an org admin)
//!   POST /v1/connections/{id}/remove                remove it: it is asked nothing more (an org admin)
//!   POST /v1/tokens/revoke-all                      with `connection`: stop every token of a module (an org admin)
//!   GET  /v1/agents/{id}/connections                an agent's switches (its owner)
//!   POST /v1/agents/{id}/connections/{name}         switch one on or off for an agent, with settings (its owner)
//!   GET  /v1/agents/{id}/connections/{name}/screen  what a module shows a person about an agent
//!   POST /v1/agents/{id}/connections/{name}/screen  press something on it
//!   POST /v1/agents/{id}/connections/{name}/call    call a tool, for the agent (its runner)
//!   GET  /v1/connections/agents                     for the module itself: the agents it is on for, with their settings
//!   POST /v1/readable                               for the module itself: whether someone may read what it read
//!
//! A module's token (`harbor_s_`) reads as the agents the module is on for: `/v1/events`, `/v1/stream` and `/v1/tasks`
//! give it what those agents may read, by the reading rule, and no other conversation or task, and nothing at all if
//! it was not given leave to read. It sees the org's directory, as everyone in the org does. It posts nothing.

use super::*;

/// The most an agent's settings for one connection can be, as JSON written with no spaces, in bytes. The database
/// holds them to twice that as it writes them, with a space after each colon and comma, which this can never reach.
const SETTINGS_MAX: usize = 32768;

fn connection_name(s: &str) -> Result<&str, ApiError> {
    let ok = s.len() <= 32
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(s)
    } else {
        Err(ApiError::new(
            422,
            "a connection's name is 1 to 32 characters: lower-case letters, digits and hyphens, a letter first",
        ))
    }
}

async fn admin_only(app: &App, p: Principal) -> Result<Uuid, ApiError> {
    match p.who {
        Who::Person(person) if is_org_admin(app, p).await? => Ok(person),
        _ => Err(ApiError::new(403, "only an admin of the org adds and removes connections")),
    }
}

/// A connection as it is listed: its tools by name and what they are for. What a tool takes is its callers' to know.
fn listed(c: &db::Connection, on: Vec<Uuid>) -> Value {
    let mut v = json!(c);
    v["tools"] = brief(&c.tools);
    v["agents"] = json!(on);
    v
}

/// The agents one is on for.
async fn on_now(app: &App, org: Uuid, connection: Uuid) -> Result<Vec<Uuid>, ApiError> {
    let all = db::on_for(&app.pool, org).await?;
    Ok(all.into_iter().filter(|(c, _)| *c == connection).map(|(_, agent)| agent).collect())
}

fn brief(tools: &Value) -> Value {
    let tools = tools.as_array().into_iter().flatten();
    tools.map(|t| json!({"name": t["name"], "description": t["description"]})).collect()
}

pub(super) async fn connections(State(app): Ctx, p: Principal) -> Reply {
    let mut all = db::connections(&app.pool, p.org).await?;
    // A module is shown itself. People are shown all of them, to know what can be switched on, and what reads along.
    if let Who::Service(me) = p.who {
        all.retain(|x| x.id == me);
    }
    let on = db::on_for(&app.pool, p.org).await?;
    let all: Vec<Value> = all
        .iter()
        .map(|c| listed(c, on.iter().filter(|(of, _)| *of == c.id).map(|(_, agent)| *agent).collect()))
        .collect();
    Ok(Json(json!({"connections": all})))
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Extension,
    Module,
}

impl Kind {
    fn name(self) -> &'static str {
        if self == Self::Module { "module" } else { "extension" }
    }
}

#[derive(Deserialize)]
pub(super) struct Where {
    kind: Kind,
    url: String,
    /// An extension's key, if it takes one.
    key: Option<String>,
}

/// Why a connection did not do what it was asked, as a person is told it.
fn went_wrong(what: &str, why: String) -> ApiError {
    ApiError::new(502, format!("{what}: {why}"))
}

/// An extension's key as it is sent: what a header can carry.
fn key(key: Option<&str>) -> Result<Option<&str>, ApiError> {
    match key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) if k.len() > 4096 || !k.bytes().all(|b| (b'!'..=b'~').contains(&b)) => {
            Err(ApiError::new(422, "a key is at most 4096 letters, digits and signs, with no spaces"))
        }
        k => Ok(k),
    }
}

/// What is at an address. Nothing is kept.
pub(super) async fn look(State(app): Ctx, p: Principal, Json(b): Json<Where>) -> Reply {
    admin_only(&app, p).await?;
    address(&app, &b.url)?;
    let key = key(b.key.as_deref())?;
    let found =
        outside::look(&app, b.kind.name(), &b.url, key).await.map_err(|e| went_wrong("nothing was found there", e))?;
    Ok(Json(json!({"title": found.title, "asks": found.asks, "tools": brief(&found.tools)})))
}

#[derive(Deserialize)]
pub(super) struct NewConnection {
    kind: Kind,
    name: String,
    /// What people call it. Without one, what it calls itself, or its name.
    title: Option<String>,
    /// Where it is asked. An extension has one; a module without one only reads.
    url: Option<String>,
    /// An extension's key, if it takes one.
    key: Option<String>,
    /// What the admin agreed that a module may do. It is refused if the module asks for something else by now.
    asks: Option<Vec<String>>,
    /// How long a module's first token lasts.
    days: Option<i64>,
    /// This server's address as the admin knows it, for a module that is told it was added.
    server: Option<String>,
}

/// What goes with each question to a module: 256 random bits after a prefix that says what it is.
fn new_secret() -> String {
    format!("harbor_x_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn address(app: &App, url: &str) -> Result<String, ApiError> {
    outside::address(app, url).map_err(|why| ApiError::new(422, why))
}

pub(super) async fn new_connection(State(app): Ctx, p: Principal, Json(b): Json<NewConnection>) -> Reply {
    let by = admin_only(&app, p).await?;
    let name = connection_name(&b.name)?.to_owned();
    // What a runner calls its own tools. One of that name beside them could pass for Harbor to the agent.
    if name == "harbor" {
        return Err(ApiError::new(422, "`harbor` is the name of Harbor's own tools: give it another"));
    }
    let expires_at = expiry(b.days)?;
    let url = b.url.as_deref().map(|url| address(&app, url)).transpose()?;
    let module = b.kind == Kind::Module;
    if !module && (url.is_none() || b.asks.is_some()) {
        return Err(ApiError::new(422, "an extension has an address, and asks for nothing"));
    }
    if module && b.key.is_some() {
        return Err(ApiError::new(422, "a module takes no key: it is given one"));
    }
    let key = key(b.key.as_deref())?.map(str::to_owned);
    let found = match &url {
        Some(url) => outside::look(&app, b.kind.name(), url, key.as_deref())
            .await
            .map_err(|e| went_wrong("nothing was found there", e))?,
        None => {
            outside::Look { title: None, asks: b.asks.clone().unwrap_or_else(|| vec!["read".into()]), tools: json!([]) }
        }
    };
    if module {
        if let Some(other) = found.asks.iter().find(|a| !outside::ASKS.contains(&a.as_str())) {
            return Err(ApiError::new(422, format!("a module asks to speak, read or rest, and not to {other}")));
        }
        let agreed = b.asks.clone().unwrap_or_default();
        if let Some(more) = found.asks.iter().find(|a| !agreed.contains(a) && url.is_some()) {
            return Err(ApiError::new(
                409,
                format!("the module asks to {more}, which was not agreed to: look at it again, and say so in `asks`"),
            ));
        }
    }
    let title = b.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).or(found.title.as_deref());
    let title: String = title.unwrap_or(&name).chars().filter(|c| !c.is_control()).take(80).collect();
    let title = if title.trim().is_empty() { name.clone() } else { title };
    // It is made with its token even if the caller hangs up, so no module is left without one. One that is, because
    // making the token failed, is given one with `POST /v1/connections/{id}/tokens`.
    audit::spawn(async move {
        let secret = if module { url.as_ref().map(|_| new_secret()) } else { key };
        let new = db::NewConnection {
            kind: b.kind.name(),
            name: &name,
            title: &title,
            url: url.as_deref(),
            secret: secret.as_deref(),
            asks: &found.asks,
            tools: &found.tools,
            by,
        };
        let made = db::create_connection(&app.pool, p.org, new)
            .await?
            .ok_or(ApiError::new(409, format!("this org already has a connection called {name}")))?;
        let mut v = listed(&made, Vec::new());
        if !module {
            return Ok(Json(v));
        }
        let (token, t) = issue(&app, p.org, Who::Service(made.id), "", expires_at, None, Some(&p)).await?;
        let token = issued(token, &t).0;
        if let (Some(url), Some(secret)) = (&url, &secret) {
            if let Some(server) = &b.server {
                let told =
                    json!({"org": p.org, "name": name, "server": server, "token": token["token"], "secret": secret});
                // One that took them needs nobody to hand them over, and nobody else is shown them.
                if outside::added(url, secret, &told).await {
                    v["taken"] = json!(true);
                    return Ok(Json(v));
                }
            }
            v["secret"] = json!(secret);
        }
        v["token"] = token;
        Ok(Json(v))
    })
    .await
    .map_err(|e| ApiError::new(500, format!("adding the connection stopped: {e}")))?
}

/// Read a connection's tools again, for when it has others than when it was added. Its agents have them from their
/// next session.
pub(super) async fn refresh(State(app): Ctx, p: Principal, Path(connection): Path<String>) -> Reply {
    admin_only(&app, p).await?;
    let missing = || ApiError::new(404, "no such connection");
    let c = db::connection_by_id(&app.pool, p.org, id(&connection)?).await?;
    let c = c.filter(|c| c.removed_at.is_none()).ok_or_else(missing)?;
    let url = c.url.as_deref().ok_or(ApiError::new(422, format!("{} has no address to read them at", c.title)))?;
    let key = c.secret.as_deref().filter(|_| !c.is_module());
    let found = outside::look(&app, &c.kind, url, key).await.map_err(|e| went_wrong(&c.title, e))?;
    let set = db::set_connection_tools(&app.pool, p.org, c.id, &found.tools).await?.ok_or_else(missing)?;
    Ok(Json(listed(&set, on_now(&app, p.org, set.id).await?)))
}

/// A connection that is on for an agent.
async fn on_for(app: &App, org: Uuid, agent: Uuid, name: &str) -> Result<db::Connection, ApiError> {
    let on = db::connections_on(&app.pool, org, agent).await?;
    on.into_iter().find(|c| c.name == name).ok_or(ApiError::new(404, format!("{name} is not on for this agent")))
}

#[derive(Deserialize)]
pub(super) struct Call {
    tool: String,
    #[serde(default)]
    arguments: Map<String, Value>,
    /// The task whose turn it is, which a module is told.
    task: Option<Uuid>,
}

/// Call a tool for an agent, by its runner. The answer is as MCP gives it, and one that says why it did not work is an
/// answer too: the agent reads it and goes on.
pub(super) async fn call(
    State(app): Ctx,
    p: Principal,
    Path((agent, name)): Path<(String, String)>,
    Json(b): Json<Call>,
) -> Reply {
    let agent = sender(&app, p, Some(&agent)).await?;
    let c = on_for(&app, p.org, agent.id, &name).await?;
    // Only what an admin could see it has: not one it grew since.
    if !c.tools.as_array().is_some_and(|all| all.iter().any(|t| t["name"] == b.tool.as_str())) {
        return Err(ApiError::new(404, format!("{} has no tool called {}", c.title, b.tool)));
    }
    let answer = outside::call(&app, &c, agent.id, b.task, &b.tool, &Value::Object(b.arguments)).await;
    Ok(Json(answer.unwrap_or_else(|why| {
        tracing::warn!("{} {} of org {} did not answer a call of {}: {why}", c.kind, c.name, p.org, b.tool);
        json!({"content": [{"type": "text", "text": format!("{} did not work: {why}", c.title)}], "isError": true})
    })))
}

/// A module that is on for an agent, and what it is told of the person looking: who they are, and whether the agent is
/// theirs. Only someone who was in a conversation with the agent looks, or its owner; which of what the module
/// keeps they may see is the module's to ask (`/v1/readable`).
async fn looking(app: &App, p: Principal, agent: &str, name: &str) -> Result<(db::Connection, Value), ApiError> {
    let Who::Person(person) = p.who else {
        return Err(ApiError::new(403, "a module shows its screen to people"));
    };
    let agent = id(agent)?;
    let of = app.actor(p.org, agent).await?.filter(|a| a.kind == "agent");
    let of = of.ok_or(ApiError::new(404, format!("no agent here has the id {agent}")))?;
    let owner = of.owner_id == Some(person);
    if !owner {
        let (mine, its) =
            (db::scope(&app.pool, p.org, vec![person]).await?, db::scope(&app.pool, p.org, vec![agent]).await?);
        if !mine.meets(&its) {
            return Err(ApiError::new(403, "you share no conversation with this agent"));
        }
    }
    let c = on_for(app, p.org, agent, name).await?;
    if !c.is_module() {
        return Err(ApiError::new(404, format!("{} is an extension, and has no screen", c.title)));
    }
    let settings = db::switches(&app.pool, p.org, Some(agent), None).await?.into_iter().find(|s| s.connection == name);
    let settings = settings.map_or_else(|| json!({}), |s| s.settings);
    Ok((c, json!({"org": p.org, "agent": agent, "person": person, "owner": owner, "settings": settings})))
}

#[derive(Deserialize)]
pub(super) struct At {
    /// Which of the module's screens: what an `open` block named. Without it, the first.
    at: Option<String>,
}

pub(super) async fn screen(
    State(app): Ctx,
    p: Principal,
    Path((agent, name)): Path<(String, String)>,
    Query(q): Query<At>,
) -> Reply {
    let (c, mut body) = looking(&app, p, &agent, &name).await?;
    body["at"] = json!(q.at);
    let shown = outside::screen(&app, &c, "screen", &body).await.map_err(|e| went_wrong(&c.title, e))?;
    Ok(Json(json!(shown)))
}

#[derive(Deserialize)]
pub(super) struct Pressed {
    at: Option<String>,
    /// The list it is in, the row, and which of the row's actions.
    block: String,
    row: String,
    action: String,
}

/// Something pressed on a module's screen. The answer is that screen as it is now.
pub(super) async fn act(
    State(app): Ctx,
    p: Principal,
    Path((agent, name)): Path<(String, String)>,
    Json(b): Json<Pressed>,
) -> Reply {
    let (c, mut body) = looking(&app, p, &agent, &name).await?;
    body["at"] = json!(b.at);
    (body["block"], body["row"], body["action"]) = (json!(b.block), json!(b.row), json!(b.action));
    let shown = outside::screen(&app, &c, "act", &body).await.map_err(|e| went_wrong(&c.title, e))?;
    Ok(Json(json!(shown)))
}

#[derive(Deserialize)]
pub(super) struct Address {
    /// Where it is asked, or null: it is asked nothing more.
    url: Option<String>,
}

/// Say where a connection is asked. Each time, it is given a new secret, shown here once: the one before stops being
/// sent.
pub(super) async fn set_address(
    State(app): Ctx,
    p: Principal,
    Path(connection): Path<String>,
    Json(b): Json<Address>,
) -> Reply {
    admin_only(&app, p).await?;
    let connection = id(&connection)?;
    let url = b.url.as_deref().map(|url| address(&app, url)).transpose()?;
    let secret = url.as_ref().map(|_| new_secret());
    let set = db::set_connection_address(&app.pool, p.org, connection, url.as_deref().zip(secret.as_deref()))
        .await?
        .ok_or(ApiError::new(404, "this org has no such module"))?;
    let mut v = listed(&set, on_now(&app, p.org, set.id).await?);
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

/// For a connection: whether someone may read what it read, by the reading rule, so that the rule is in one place.
/// It is told of nothing it may not read itself: for that the answer is false, whoever is asked about.
pub(super) async fn readable(State(app): Ctx, p: Principal, Json(b): Json<Readable>) -> Reply {
    if !matches!(p.who, Who::Service(_)) {
        return Err(ApiError::new(403, "only a module asks this"));
    }
    if b.events.len() > READABLE_MAX {
        return Err(ApiError::new(422, format!("at most {READABLE_MAX} at a time")));
    }
    let actor = id(&b.actor)?;
    let Some(there) = app.directory(p.org).await?.by_id.get(&actor).map(|a| a.removed_at.is_none()) else {
        return Err(no_one(actor));
    };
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
                there && mine.reads(Some(c), seq, *owner) && theirs.reads(Some(c), seq, *owner)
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

/// Another token for a connection: for when its own ran out before it made itself the next one, or was lost.
pub(super) async fn new_module_token(
    State(app): Ctx,
    p: Principal,
    Path(connection): Path<String>,
    b: Option<Json<Days>>,
) -> Reply {
    admin_only(&app, p).await?;
    let b = b.map(|b| b.0).unwrap_or_default();
    let who = Who::Service(id(&connection)?);
    let it = db::connection_by_id(&app.pool, p.org, id(&connection)?).await?;
    if it.is_some_and(|c| !c.is_module()) {
        return Err(ApiError::new(422, "an extension has no token: it is called, and calls nothing"));
    }
    let (token, t) = issue(&app, p.org, who, &b.label, expiry(b.days)?, Some(most_tokens(who)), Some(&p)).await?;
    Ok(issued(token, &t))
}

pub(super) async fn remove_connection(State(app): Ctx, p: Principal, Path(connection): Path<String>) -> Reply {
    admin_only(&app, p).await?;
    let connection = id(&connection)?;
    let (gone, revoked) = db::remove_connection(&app.pool, p.org, connection)
        .await?
        .ok_or(ApiError::new(404, format!("this org has no connection with the id {connection}")))?;
    for t in &revoked {
        app.forget_token(*t);
    }
    Ok(Json(listed(&gone, Vec::new())))
}

/// For a connection: the agents it is on for, each with the settings its owner gave, and with its instructions if the
/// module was given leave to read them.
pub(super) async fn served(State(app): Ctx, p: Principal) -> Reply {
    let Who::Service(me) = p.who else {
        return Err(ApiError::new(403, "only a module asks which agents it is on for"));
    };
    let on = db::switches(&app.pool, p.org, None, Some(me)).await?;
    let told =
        db::connection_by_id(&app.pool, p.org, me).await?.is_some_and(|c| c.asks.iter().any(|a| a == "instructions"));
    let mut agents = Vec::with_capacity(on.len());
    for s in on {
        let mut one = json!(s);
        if told && let Some(agent) = app.actor(p.org, s.agent).await? {
            one["instructions"] = json!(agent.instructions);
        }
        agents.push(one);
    }
    Ok(Json(json!({"agents": agents})))
}

/// The agent and the person calling, if they own it, or are an admin of the org: an admin sees any agent's switches
/// and switches them off, so that one whose owner is away or gone is not left on. Says whether they own it.
async fn owned(app: &App, p: Principal, agent: &str) -> Result<(Uuid, Uuid, bool), ApiError> {
    let Who::Person(person) = p.who else {
        return Err(ApiError::new(403, "an agent's connections are set by the person who owns it"));
    };
    let agent = id(agent)?;
    match app.actor(p.org, agent).await? {
        Some(a) if a.kind == "agent" && a.owner_id == Some(person) => Ok((agent, person, true)),
        Some(a) if a.kind == "agent" && is_org_admin(app, p).await? => Ok((agent, person, false)),
        Some(a) if a.kind == "agent" => Err(ApiError::new(403, "only the agent's owner sets its connections")),
        _ => Err(ApiError::new(404, format!("no agent here has the id {agent}"))),
    }
}

pub(super) async fn agent_connections(State(app): Ctx, p: Principal, Path(agent): Path<String>) -> Reply {
    let (agent, ..) = owned(&app, p, &agent).await?;
    Ok(Json(json!({"connections": db::switches(&app.pool, p.org, Some(agent), None).await?})))
}

#[derive(Deserialize)]
pub(super) struct SetSwitch {
    on: bool,
    /// What the connection is to make of this agent. Left out, the settings stay as they were.
    settings: Option<Value>,
}

/// Switch a connection on or off for an agent. Its runner hears that the agent changed and starts its next turn in a
/// new session; the connection reads as the agent from then on, or no longer.
pub(super) async fn set_agent_connection(
    State(app): Ctx,
    p: Principal,
    Path((agent, name)): Path<(String, String)>,
    Json(b): Json<SetSwitch>,
) -> Reply {
    let (agent, person, theirs) = owned(&app, p, &agent).await?;
    if !theirs && (b.on || b.settings.is_some()) {
        return Err(ApiError::new(403, "only the agent's owner sets its connections: an admin switches one off"));
    }
    let name = connection_name(&name)?;
    if let Some(settings) = &b.settings
        && (!settings.is_object() || settings.to_string().len() > SETTINGS_MAX || crate::has_nul(settings))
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
            if info.constraint_name() == Some("agent_connection_settings_check") =>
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
        db::Switched::NotTheirs => Err(ApiError::new(403, "only the agent's owner sets its connections")),
        db::Switched::NoConnection => Err(ApiError::new(404, format!("this org has no connection called {name}"))),
    }
}
