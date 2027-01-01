//! Asking extensions. An extension with an address is asked two things about an agent it is on for: when one of the
//! agent's turns starts (`POST {url}/v1/before`), and when the agent's runner starts it a new session
//! (`POST {url}/v1/startup`). What it answers is handed to the runner with the reply, which puts it before what the
//! agent reads. The server does not know what the text is for.
//!
//! The server only calls an address whose origin whoever runs it has listed (`SB_EXTENSION_ORIGINS`), since an
//! address an org's admin gives is one this server would otherwise call from inside its own network. It follows no
//! redirect, waits two seconds for all of them together, and reads no more than an answer can be. An extension that
//! is slow, away or wrong adds nothing, and the turn starts as it would without it.

use std::sync::LazyLock;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{App, db};

/// The most an extension's answer to one question can add, in bytes.
pub const TEXT_MAX: usize = 32768;
/// How long a turn's start waits for its extensions.
const WAIT: Duration = Duration::from_secs(2);

/// What one extension added.
#[derive(Serialize, Debug)]
pub struct Added {
    pub extension: String,
    pub text: String,
}

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(1))
        .timeout(WAIT)
        .build()
        .expect("a client with no proxy or certificate of its own is built")
});

/// The address as it is kept, if this server may ask an extension there: https, or http on this machine alone, with
/// no name and password, query or fragment, at an origin its operator listed.
pub fn address(app: &App, url: &str) -> Result<String, String> {
    let parsed = reqwest::Url::parse(url.trim()).map_err(|e| format!("not an address: {e}"))?;
    let local = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if !(parsed.scheme() == "https" || parsed.scheme() == "http" && local) {
        return Err("an extension's address is https".into());
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("an extension's address has no name and password, query or fragment".into());
    }
    let origin = parsed.origin().ascii_serialization();
    if !app.extension_origins.contains(&origin) {
        return Err(format!(
            "this server asks no extension at {origin}: whoever runs it lists the origins it may (SB_EXTENSION_ORIGINS)"
        ));
    }
    let kept = parsed.as_str().trim_end_matches('/').to_owned();
    if kept.len() > 512 { Err("an extension's address is at most 512 characters".into()) } else { Ok(kept) }
}

/// Ask every extension that is on for this agent and has an address. `what` is the question (`before`, `startup`),
/// and `body` what it is about, to which the org and the agent are added. Gives what each added, by name. Never
/// fails: what cannot be asked adds nothing.
pub async fn ask(app: &App, org: Uuid, agent: Uuid, what: &str, mut body: Value) -> Vec<Added> {
    let to = match db::asked(&app.pool, org, agent).await {
        Ok(to) => to,
        Err(e) => {
            tracing::warn!("the extensions of agent {agent} were not read, so none is asked: {e}");
            return Vec::new();
        }
    };
    if to.is_empty() {
        return Vec::new();
    }
    body["org"] = json!(org);
    body["agent"] = json!(agent);
    let body = &body;
    let all = to.into_iter().map(|(name, url, secret)| async move {
        if let Err(why) = address(app, &url) {
            tracing::warn!("extension {name} of org {org} is not asked: {why}");
            return None;
        }
        match tokio::time::timeout(WAIT, one(&format!("{url}/v1/{what}"), &secret, body)).await {
            Ok(Ok(text)) => text.map(|text| Added { extension: name, text }),
            Ok(Err(why)) => {
                tracing::warn!("extension {name} of org {org} added nothing to {what}: {why}");
                None
            }
            Err(_) => {
                tracing::warn!("extension {name} of org {org} did not answer {what} in time");
                None
            }
        }
    });
    futures_util::future::join_all(all).await.into_iter().flatten().collect()
}

/// One question. The answer is `{"text": "…"}`; no text, or an empty one, adds nothing.
async fn one(url: &str, secret: &str, body: &Value) -> Result<Option<String>, String> {
    let mut answer = CLIENT.post(url).bearer_auth(secret).json(body).send().await.map_err(|e| e.to_string())?;
    if !answer.status().is_success() {
        return Err(format!("it answered {}", answer.status()));
    }
    // JSON can write a character as six, so an answer within the limit can be this long and no longer.
    let most = TEXT_MAX * 6 + 64;
    let mut read = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(|e| e.to_string())? {
        if read.len() + chunk.len() > most {
            return Err("its answer is too long".into());
        }
        read.extend_from_slice(&chunk);
    }
    let answer: Value = serde_json::from_slice(&read).map_err(|e| format!("its answer is not JSON: {e}"))?;
    match answer["text"].as_str().map(str::trim) {
        None | Some("") => Ok(None),
        Some(text) if text.len() > TEXT_MAX => Err(format!("its text is over {TEXT_MAX} bytes")),
        Some(text) => Ok(Some(text.to_owned())),
    }
}
