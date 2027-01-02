//! A stand-in harness that speaks the Agent Client Protocol on stdin and stdout, for tests that must not depend on a
//! model. Each prompt gets one tool call (with a permission request), then a reply typed out a word at a time. A
//! session/cancel between words ends the turn there, with stopReason `cancelled`.
//!
//!   MOCK_HOLD=FILE         type the first word of a reply, then wait until FILE exists before typing the rest. A
//!                          test that must do something while a turn is under way holds it open so, and lets it
//!                          go by making the file; nothing depends on how fast either side runs
//!   MOCK_TOOL=0            skip the tool call and the permission request
//!   MOCK_IGNORE_CANCEL=1   go quiet and never answer when cancelled, like a harness that has hung
//!   MOCK_SIGNED_OUT=1      refuse a session with ACP's "authentication required", like a harness with no key that
//!                          is signed in to nothing
//!   MOCK_SIGN_IN=FILE      be signed in when FILE exists and refuse a session until then, and offer ways to sign
//!                          in that make it: `mock-login`, done when asked to authenticate, and `mock-command`,
//!                          which is this program run as `mock-harness --sign-in`. `mock-key` is offered and is a key
//!
//! A message that begins with `!` is something to do on the machine, and the reply says how it went: `!cwd`,
//! `!write PATH`, `!read PATH`, `!ask`, which asks a clarifying question, `!spawn`, which starts a child that outlives
//! the turn and gives its pid, `!tools`, which lists the tools of the MCP servers the session was given, and
//! `!tool SERVER TOOL JSON`, which calls one.

use std::io::{BufRead, Write};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use serde_json::{Value, json};

/// Ask one of the session's MCP servers.
fn mcp(server: &Value, method: &str, params: Value) -> Value {
    let asked = async {
        let mut ask = reqwest::Client::new().post(server["url"].as_str().unwrap());
        for h in server["headers"].as_array().into_iter().flatten() {
            ask = ask.header(h["name"].as_str().unwrap(), h["value"].as_str().unwrap());
        }
        let said = ask.json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})).send().await;
        said.unwrap().json::<Value>().await.unwrap()
    };
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(asked)["result"].clone()
}

/// What `!tools` and `!tool` ask of the MCP servers.
fn with_tools(what: &str, servers: &Value) -> Option<String> {
    let servers = servers.as_array()?;
    if what == "!tools" {
        let all = servers.iter().flat_map(|s| {
            let tools = mcp(s, "tools/list", json!({}))["tools"].as_array().cloned().unwrap_or_default();
            tools.into_iter().map(|t| format!("{}.{}", s["name"].as_str().unwrap(), t["name"].as_str().unwrap()))
        });
        return Some(format!("tools: {}", all.collect::<Vec<_>>().join(" ")));
    }
    let mut words = what.strip_prefix("!tool ")?.splitn(3, ' ');
    let (server, tool, arguments) = (words.next()?, words.next()?, words.next().unwrap_or("{}"));
    let server = servers.iter().find(|s| s["name"] == server)?;
    let arguments: Value = serde_json::from_str(arguments).ok()?;
    let said = mcp(server, "tools/call", json!({"name": tool, "arguments": arguments}));
    Some(format!("it said {}", said["content"][0]["text"].as_str()?))
}

/// Do what a `!` message asks, and say how it went.
fn act(what: &str) -> Option<String> {
    let (verb, path) = what.strip_prefix('!')?.split_once(' ').unwrap_or((&what[1..], ""));
    Some(match verb {
        "cwd" => format!("cwd {}", std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default()),
        "write" => match std::fs::write(path, "written by the mock harness") {
            Ok(()) => format!("wrote {path}"),
            Err(e) => format!("could not write {path}: {:?}", e.kind()),
        },
        "read" => match std::fs::read(path) {
            Ok(_) => format!("read {path}"),
            Err(e) => format!("could not read {path}: {:?}", e.kind()),
        },
        "spawn" => match std::process::Command::new("sleep").arg("300").spawn() {
            Ok(child) => format!("spawned {}", child.id()),
            Err(e) => format!("could not spawn: {e}"),
        },
        _ => return None,
    })
}

fn send(v: Value) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{v}").unwrap();
    out.flush().unwrap();
}

fn main() {
    let sign_in = std::env::var_os("MOCK_SIGN_IN").map(std::path::PathBuf::from);
    if std::env::args().nth(1).as_deref() == Some("--sign-in") {
        std::fs::write(sign_in.expect("MOCK_SIGN_IN"), "by its command").unwrap();
        return;
    }
    let hold = std::env::var_os("MOCK_HOLD").map(std::path::PathBuf::from);
    let tool = std::env::var("MOCK_TOOL").map(|v| v != "0").unwrap_or(true);
    let ignore_cancel = std::env::var("MOCK_IGNORE_CANCEL").is_ok_and(|v| v == "1");
    let signed_out = std::env::var("MOCK_SIGNED_OUT").is_ok_and(|v| v == "1");
    // Stdin is read on its own thread, so a cancel can be heard in the middle of a turn.
    let (tx, lines) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if let Ok(v) = serde_json::from_str(&line)
                && tx.send(v).is_err()
            {
                break;
            }
        }
    });
    let mut turns = 0;
    let mut servers = json!([]);
    while let Ok(msg) = lines.recv() {
        let id = msg["id"].clone();
        let reply = |result: Value| send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
        match msg["method"].as_str() {
            Some("initialize") => reply(json!({
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": false, "mcpCapabilities": {"http": true}},
                "agentInfo": {"name": "mock-harness", "title": "Mock harness", "version": env!("CARGO_PKG_VERSION")},
                "authMethods": if sign_in.is_some() { json!([
                    {"id": "mock-login", "name": "Mock account", "description": "Sign in with a mock account"},
                    {"id": "mock-key", "name": "API key", "description": "Use a key", "_meta": {"api-key": {"provider": "mock"}}},
                    {"id": "mock-command", "name": "Mock login", "description": "Run the mock's login", "_meta": {"terminal-auth":
                        {"command": std::env::current_exe().unwrap(), "args": ["--sign-in"]}}},
                ]) } else { json!([]) },
            })),
            Some("authenticate") if msg["params"]["methodId"] == "mock-login" && sign_in.is_some() => {
                std::fs::write(sign_in.as_ref().unwrap(), "by itself").unwrap();
                reply(json!({}));
            }
            Some("authenticate") => send(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": "No such way to sign in"}}),
            ),
            Some("session/new") if signed_out || sign_in.as_ref().is_some_and(|file| !file.exists()) => send(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "Authentication required"}}),
            ),
            Some("session/new") => {
                servers = msg["params"]["mcpServers"].clone();
                reply(json!({"sessionId": "mock-session"}));
            }
            Some("session/prompt") => {
                turns += 1;
                let session = &msg["params"]["sessionId"];
                let update = |u: Value| {
                    send(
                        json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": u}}),
                    )
                };
                let text = msg["params"]["prompt"][0]["text"].as_str().unwrap_or("");
                let mut allowed = "skipped";
                let mut cancelled = false;
                if tool {
                    update(
                        json!({"sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Look around", "kind": "read", "status": "pending"}),
                    );
                    let options = json!([{"optionId": "yes", "name": "Allow", "kind": "allow_once"}, {"optionId": "no", "name": "Reject", "kind": "reject_once"}]);
                    send(
                        json!({"jsonrpc": "2.0", "id": 9000 + turns, "method": "session/request_permission", "params": {"sessionId": session, "toolCall": {"toolCallId": "call-1", "title": "Look around", "kind": "read", "locations": [{"path": "/work/notes"}]}, "options": options}}),
                    );
                    // A cancel that comes first is kept for the reply; the answer comes after it.
                    let answer = loop {
                        let line = lines.recv().unwrap_or(Value::Null);
                        if line["method"] != "session/cancel" {
                            break line;
                        }
                        cancelled = true;
                    };
                    allowed = if answer["result"]["outcome"]["optionId"] == "yes" { "allowed" } else { "refused" };
                    update(
                        json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": if allowed == "allowed" { "completed" } else { "failed" }}),
                    );
                }
                let last = text.lines().last().unwrap_or("");
                let mut answered = None;
                if last.ends_with("!ask") {
                    send(
                        json!({"jsonrpc": "2.0", "id": 8000 + turns, "method": "elicitation/create", "params": {"sessionId": session, "toolCallId": "call-2", "mode": "form", "message": "Which one?", "requestedSchema": {"type": "object", "properties": {"question_0": {"type": "string", "oneOf": [{"const": "Red", "title": "Red"}, {"const": "Blue", "title": "Blue"}]}}}}}),
                    );
                    answered = loop {
                        let line = lines.recv().unwrap_or(Value::Null);
                        if line["method"] != "session/cancel" {
                            break Some(line);
                        }
                        cancelled = true;
                    };
                }
                let said = answered
                    .map(|a| format!("told {}", a.get("result").unwrap_or(&a["error"]["code"])))
                    .or_else(|| {
                        last.split_once(" says: ")
                            .and_then(|(_, what)| with_tools(what, &servers).or_else(|| act(what)))
                    })
                    .unwrap_or_else(|| format!("Mock turn {turns} (tool {allowed}). You said: {last}"));
                'words: for (n, word) in said.split_inclusive(' ').enumerate() {
                    if cancelled {
                        break;
                    }
                    // A cancel is heard before each word. Before the second, a held turn waits to be let go, and
                    // listens while it does.
                    loop {
                        let held = n == 1 && hold.as_ref().is_some_and(|file| !file.exists());
                        match lines.recv_timeout(Duration::from_millis(if held { 5 } else { 0 })) {
                            Ok(m) if m["method"] == "session/cancel" => {
                                cancelled = true;
                                break 'words;
                            }
                            Ok(_) => {}
                            Err(RecvTimeoutError::Timeout) if held => {}
                            Err(RecvTimeoutError::Timeout) => break,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": word}}));
                }
                if cancelled && ignore_cancel {
                    std::thread::sleep(Duration::from_secs(3600));
                }
                reply(json!({"stopReason": if cancelled { "cancelled" } else { "end_turn" }}));
            }
            Some(_) if !id.is_null() => {
                send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}}))
            }
            _ => {}
        }
    }
}
