//! The tools of an agent's connections, as its program takes them: an MCP server for each connection, on this machine
//! and for one session. A call goes to the switchboard, which makes it, so the program is told no address and no key.
//!
//! Others on this machine can reach the port, so each session has a word of its own that every request carries. The
//! program is the only one told it, and it ends with the session.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use harbor_sdk::Client;
use serde_json::{Value, json};

/// The MCP servers of one session. They stop when this is dropped.
pub struct Tools {
    at: String,
    word: String,
    names: Vec<String>,
    /// The task whose turn is under way, which a call is made for.
    task: Arc<Mutex<Option<String>>>,
    serving: tokio::task::JoinHandle<()>,
    over: Arc<AtomicBool>,
}

impl Drop for Tools {
    fn drop(&mut self) {
        // A connection still open outlives the port, so the word stops counting too.
        self.over.store(true, Ordering::SeqCst);
        self.serving.abort();
    }
}

struct Served {
    api: Client,
    agent: String,
    word: String,
    /// The tools of each connection, by its name.
    tools: HashMap<String, Value>,
    task: Arc<Mutex<Option<String>>>,
    over: Arc<AtomicBool>,
}

/// The tools of each connection, by its name. One called `harbor` is left out, whatever switchboard let it be: that is
/// the name of what the runner gives an agent itself (`outside`), and it could pass for it.
fn offered(startup: &Value) -> HashMap<String, Value> {
    (startup["tools"].as_array().into_iter().flatten())
        .filter(|c| c["tools"].is_array())
        .filter_map(|c| Some((c["connection"].as_str()?.to_owned(), c["tools"].clone())))
        .filter(|(name, _)| !name.trim().eq_ignore_ascii_case("harbor"))
        .collect()
}

impl Tools {
    /// Serve what an agent's startup offers (`tools`). None if that is nothing, as from a switchboard with none or from
    /// before there were any.
    pub async fn of(startup: &Value, api: &Client, agent: &str) -> Result<Option<Self>> {
        let tools = offered(startup);
        if tools.is_empty() {
            return Ok(None);
        }
        let mut names: Vec<String> = tools.keys().cloned().collect();
        names.sort();
        let (word, task) = (harbor_sdk::secret::word(), Arc::new(Mutex::new(None)));
        let over = Arc::new(AtomicBool::new(false));
        let served = Served {
            api: api.clone(),
            agent: agent.to_owned(),
            word: word.clone(),
            tools,
            task: task.clone(),
            over: over.clone(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .context("could not open a port for the agent's tools")?;
        let at = format!("http://{}", listener.local_addr()?);
        let app = Router::new().route("/{connection}", post(asked)).with_state(Arc::new(served));
        let serving = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Some(Self { at, word, names, task, serving, over }))
    }

    /// As ACP's `session/new` takes them.
    pub fn servers(&self) -> Value {
        let headers = json!([{"name": "Authorization", "value": format!("Bearer {}", self.word)}]);
        self.names
            .iter()
            .map(|n| json!({"type": "http", "name": n, "url": format!("{}/{n}", self.at), "headers": headers}))
            .collect()
    }

    pub fn names(&self) -> String {
        self.names.join(", ")
    }

    /// Say whose turn it is.
    pub fn turn(&self, task: &str) {
        *self.task.lock().unwrap() = Some(task.to_owned());
    }
}

/// One message from the agent's program.
async fn asked(
    State(s): State<Arc<Served>>,
    Path(connection): Path<String>,
    headers: HeaderMap,
    Json(b): Json<Value>,
) -> Response {
    let given = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    if given != Some(&s.word) || s.over.load(Ordering::SeqCst) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(tools) = s.tools.get(&connection) else { return StatusCode::NOT_FOUND.into_response() };
    // A notification, or an answer to something never asked: nothing is said back.
    let (Some(method), Some(id)) = (b["method"].as_str(), b.get("id").filter(|id| !id.is_null())) else {
        return StatusCode::ACCEPTED.into_response();
    };
    let said = match method {
        "initialize" => Ok(json!({
            "protocolVersion": b["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": connection, "version": env!("CARGO_PKG_VERSION")},
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools})),
        "tools/call" => {
            let task = s.task.lock().unwrap().clone();
            let arguments = Some(&b["params"]["arguments"]).filter(|a| a.is_object());
            let call = json!({"tool": b["params"]["name"], "arguments": arguments.unwrap_or(&json!({})), "task": task});
            match s.api.post(&format!("/v1/agents/{}/connections/{connection}/call", s.agent), &call).await {
                Ok(answer) => Ok(answer),
                // The agent reads why, and goes on.
                Err(e) => Ok(json!({"content": [{"type": "text", "text": format!("{e}")}], "isError": true})),
            }
        }
        other => Err(json!({"code": -32601, "message": format!("{other} is not offered here")})),
    };
    let (key, said) = match said {
        Ok(said) => ("result", said),
        Err(e) => ("error", e),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, key: said})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_cannot_pass_for_harbors_own_tools() {
        let one = |name: &str| json!({"connection": name, "tools": [{"name": "read_outside"}]});
        let startup = json!({"tools": [one("harbor"), one(" Harbor "), one("HARBOR"), one("harbor-2"), one("stock")]});
        let mut names: Vec<String> = offered(&startup).into_keys().collect();
        names.sort();
        assert_eq!(names, ["harbor-2", "stock"]);
    }
}
