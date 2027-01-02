//! Asking what an org's admins connected (src/api/connections.rs): extensions, which are MCP servers (src/mcp.rs), and
//! modules, which answer these:
//!
//!   GET  {url}/v1/about     what it is called, what it asks to do and its tools, before it is added
//!   POST {url}/v1/added     it was added to an org: here are its token and the secret each question carries
//!   POST {url}/v1/before    one of an agent's turns starts: has it anything to add? (`speak`)
//!   POST {url}/v1/startup   an agent is given a new session: has it anything to add? (`speak`)
//!   POST {url}/v1/call      an agent calls one of its tools
//!   POST {url}/v1/screen    what it shows a person about an agent (src/screen.rs)
//!   POST {url}/v1/act       a person pressed something on that screen
//!
//! The server does not know what any of it is for.
//!
//! It only calls an address whose origin whoever runs it has listed (`SB_CONNECTION_ORIGINS`), since an address an
//! org's admin gives is one this server would otherwise call from inside its own network. It follows no redirect,
//! waits only so long, and reads no more than an answer can be. What a turn waits for it waits two seconds for, all
//! modules together: one that is slow, away or wrong adds nothing, and the turn starts as it would without it.

use std::sync::LazyLock;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::db::Connection;
use crate::{App, db, has_nul, mcp};

/// The most a module's answer to one question can add, in bytes.
pub const TEXT_MAX: usize = 32768;
/// How long a turn's start waits for its modules.
const WAIT: Duration = Duration::from_secs(2);
/// How long a person waits for a screen, or for a connection to be looked at.
const LOOK: Duration = Duration::from_secs(10);
/// How long an agent waits for a tool.
const CALL: Duration = Duration::from_secs(60);
/// The most a screen or a list of tools can be, in bytes.
const ANSWER_MAX: usize = 1 << 20;
/// The most tools of one connection, and what they can come to as JSON.
const TOOLS_MAX: usize = 200;
const TOOLS_BYTES: usize = 512 * 1024;

/// What a module can ask to do. An app says each in its own words, so a module cannot word its own request.
pub const ASKS: [&str; 4] = ["speak", "read", "instructions", "rest"];

/// What one module added.
#[derive(Serialize, Debug)]
pub struct Added {
    pub connection: String,
    pub text: String,
}

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    harbor_sdk::tls::http()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(CALL)
        .build()
        .expect("a client with no proxy or certificate of its own is built")
});

pub fn client() -> &'static reqwest::Client {
    &CLIENT
}

/// The address as it is kept, if this server may ask there: https, or http on this machine alone, with no name and
/// password, query or fragment, at an origin its operator listed.
pub fn address(app: &App, url: &str) -> Result<String, String> {
    let parsed = reqwest::Url::parse(url.trim()).map_err(|e| format!("not an address: {e}"))?;
    let local = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if !(parsed.scheme() == "https" || parsed.scheme() == "http" && local) {
        return Err("a connection's address is https".into());
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("a connection's address has no name and password, query or fragment".into());
    }
    let origin = parsed.origin().ascii_serialization();
    if !app.connection_origins.contains(&origin) {
        return Err(format!(
            "this server calls nothing at {origin}: whoever runs it lists the origins it may (SB_CONNECTION_ORIGINS)"
        ));
    }
    // An extension may answer at `/mcp/` and not at `/mcp`, so the path stays as it was given.
    let kept = if parsed.path() == "/" { origin } else { parsed.into() };
    if kept.len() > 512 { Err("a connection's address is at most 512 characters".into()) } else { Ok(kept) }
}

/// Where a module answers this.
fn route(url: &str, what: &str) -> String {
    format!("{}/v1/{what}", url.trim_end_matches('/'))
}

/// An answer's bytes, if there are no more than this.
pub async fn read_up_to(mut answer: reqwest::Response, most: usize) -> Result<Vec<u8>, String> {
    let mut read = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(|_| "its answer broke off")? {
        if read.len() + chunk.len() > most {
            return Err("its answer is too long".into());
        }
        read.extend_from_slice(&chunk);
    }
    Ok(read)
}

/// One question to a module, and its answer.
async fn one(ask: reqwest::RequestBuilder, most: usize, wait: Duration) -> Result<Value, String> {
    let asked = async {
        let answer = ask.send().await.map_err(|_| "it could not be reached".to_owned())?;
        if !answer.status().is_success() {
            return Err(format!("it answered {}", answer.status()));
        }
        serde_json::from_slice(&read_up_to(answer, most).await?).map_err(|_| "its answer is not JSON".to_owned())
    };
    tokio::time::timeout(wait, asked).await.unwrap_or(Err("it did not answer in time".into()))
}

/// What is at an address, before it is added.
#[derive(Serialize, Debug)]
pub struct Look {
    pub title: Option<String>,
    pub asks: Vec<String>,
    pub tools: Value,
}

/// Look at an extension's or a module's address: what it is called, what it asks to do and its tools.
pub async fn look(app: &App, kind: &str, url: &str, key: Option<&str>) -> Result<Look, String> {
    let url = address(app, url)?;
    if kind == "extension" {
        let (title, tools) = tokio::time::timeout(LOOK, mcp::look(&url, key))
            .await
            .unwrap_or(Err("it did not answer in time".into()))?;
        return Ok(Look { title, asks: Vec::new(), tools: tidy(&tools)? });
    }
    let about = one(CLIENT.get(route(&url, "about")), ANSWER_MAX, LOOK).await?;
    let asks = about["asks"].as_array().ok_or("there is no module at that address")?;
    let asks: Vec<String> = asks.iter().filter_map(|a| a.as_str().map(str::to_owned)).collect();
    if let Some(other) = asks.iter().find(|a| !ASKS.contains(&a.as_str())) {
        return Err(format!("it asks for something this switchboard does not know: {other}"));
    }
    let tools = tidy(about["tools"].as_array().map_or(&[], Vec::as_slice))?;
    Ok(Look { title: about["title"].as_str().map(str::to_owned), asks, tools })
}

/// Tools as they are kept: the parts an agent's program needs, of those whose names every one of them takes.
fn tidy(tools: &[Value]) -> Result<Value, String> {
    let fits = |n: &str| {
        (1..=64).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    };
    let mut names = std::collections::HashSet::new();
    let kept: Vec<Value> = tools
        .iter()
        // One of a name: a program refuses two.
        .filter(|t| t["name"].as_str().is_some_and(|n| fits(n) && names.insert(n)))
        .map(|t| {
            let schema = Some(&t["inputSchema"]).filter(|s| s.is_object());
            let mut kept = json!({
                "name": t["name"],
                "description": t["description"].as_str().unwrap_or_default(),
                "inputSchema": schema.cloned().unwrap_or_else(|| json!({"type": "object"})),
            });
            if t["annotations"].is_object() {
                kept["annotations"] = t["annotations"].clone();
            }
            kept
        })
        .collect();
    let kept = json!(kept);
    if kept.as_array().map_or(0, Vec::len) > TOOLS_MAX || kept.to_string().len() > TOOLS_BYTES {
        return Err(format!("it has more tools than fit: at most {TOOLS_MAX}"));
    }
    // The database keeps no NUL.
    if has_nul(&kept) { Err("its tools are not text".into()) } else { Ok(kept) }
}

/// Tell a module that it was added. Whether it took it: one that does not is handed its token by a person.
pub async fn added(url: &str, secret: &str, body: &Value) -> bool {
    let told = CLIENT.post(route(url, "added")).bearer_auth(secret).json(body).timeout(LOOK).send().await;
    told.is_ok_and(|a| a.status().is_success())
}

/// Ask every module that is on for this agent, may speak and has an address. `what` is the question (`before`,
/// `startup`), and `body` what it is about, to which the org and the agent are added. Gives what each added, by
/// name. Never fails: what cannot be asked adds nothing.
pub async fn ask(app: &App, org: Uuid, agent: Uuid, on: &[Connection], what: &str, mut body: Value) -> Vec<Added> {
    body["org"] = json!(org);
    body["agent"] = json!(agent);
    let body = &body;
    let all = on.iter().filter(|c| c.is_module() && c.asks.iter().any(|a| a == "speak")).map(|c| async move {
        let (url, secret) = (c.url.as_deref()?, c.secret.as_deref()?);
        let said = async {
            address(app, url)?;
            // JSON can write a character as six, so an answer within the limit can be this long and no longer.
            let ask = CLIENT.post(route(url, what)).bearer_auth(secret).json(body);
            let answer = one(ask, TEXT_MAX * 6 + 64, WAIT).await?;
            match answer["text"].as_str().map(str::trim) {
                None | Some("") => Ok(None),
                Some(text) if text.len() > TEXT_MAX => Err(format!("its text is over {TEXT_MAX} bytes")),
                Some(text) => Ok(Some(Added { connection: c.name.clone(), text: text.to_owned() })),
            }
        };
        said.await.unwrap_or_else(|why: String| {
            tracing::warn!("module {} of org {org} added nothing to {what}: {why}", c.name);
            None
        })
    });
    futures_util::future::join_all(all).await.into_iter().flatten().collect()
}

/// The connections that are on for an agent. Never fails: if they cannot be read there are none, and the turn starts.
pub async fn on(app: &App, org: Uuid, agent: Uuid) -> Vec<Connection> {
    db::connections_on(&app.pool, org, agent).await.unwrap_or_else(|e| {
        tracing::warn!("the connections of agent {agent} were not read, so none is used: {e}");
        Vec::new()
    })
}

/// Call a tool of a connection for an agent. An extension is told the tool and its arguments and nothing else; a
/// module is told whose turn it is too. The answer is as MCP gives it: `{"content": [...], "isError"?}`.
pub async fn call(
    app: &App,
    c: &Connection,
    agent: Uuid,
    task: Option<Uuid>,
    tool: &str,
    arguments: &Value,
) -> Result<Value, String> {
    let url = address(app, c.url.as_deref().ok_or("it has no address")?)?;
    if !c.is_module() {
        let asked = mcp::call(&url, c.secret.as_deref(), tool, arguments);
        return tokio::time::timeout(CALL, asked).await.unwrap_or(Err("it did not answer in time".into()));
    }
    let body = json!({"org": c.organization_id, "agent": agent, "task": task, "tool": tool, "arguments": arguments});
    let answer = question(&url, c, "call", &body, CALL).await?;
    let failed = answer["error"].as_str();
    let text = failed.or(answer["text"].as_str()).ok_or("it answered with no text")?;
    Ok(json!({"content": [{"type": "text", "text": text}], "isError": failed.is_some()}))
}

/// What a module shows a person about an agent, or what became of something they pressed (`what`: `screen`, `act`).
pub async fn screen(app: &App, c: &Connection, what: &str, body: &Value) -> Result<crate::screen::Screen, String> {
    let url = address(app, c.url.as_deref().ok_or("it has no address")?)?;
    crate::screen::read(&question(&url, c, what, body, LOOK).await?)
}

async fn question(url: &str, c: &Connection, what: &str, body: &Value, wait: Duration) -> Result<Value, String> {
    let secret = c.secret.as_deref().ok_or("it has no secret")?;
    one(CLIENT.post(route(url, what)).bearer_auth(secret).json(body), ANSWER_MAX, wait).await
}
