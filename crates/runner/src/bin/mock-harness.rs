//! A stand-in harness that speaks the Agent Client Protocol on stdin and stdout, for tests that must not depend on a
//! model. Each prompt gets one tool call (with a permission request), then a reply typed out a word at a time. A
//! session/cancel between words ends the turn there, with stopReason `cancelled`.
//!
//!   MOCK_HOLD=FILE         type the first word of a reply, then wait until FILE exists before typing the rest. A
//!                          test that must do something while a turn is under way holds it open so, and lets it
//!                          go by making the file; nothing depends on how fast either side runs
//!   MOCK_START=FILE        answer `initialize` only once FILE exists, like a harness that is still being downloaded
//!   MOCK_REMEMBERS=HOW     keep each session, as how many turns it had, in a file `mock-session-ID` where it runs, and take
//!                          one up again by `resume` or by `load`, which also tells what was said
//!   MOCK_TOOL=0            skip the tool call and the permission request
//!   MOCK_IGNORE_CANCEL=1   go quiet and never answer when cancelled, like a harness that has hung
//!   MOCK_SIGNED_OUT=1      refuse a session with ACP's "authentication required", like a harness with no key that
//!                          is signed in to nothing
//!   MOCK_SIGN_IN=FILE      be signed in when FILE exists and refuse a session until then, and offer ways to sign
//!                          in that make it: `mock-login`, done when asked to authenticate, and `mock-command`,
//!                          which is this program run as `mock-harness --sign-in`. `mock-key` is offered and is a key
//!
//! A message that begins with `!` is something to do on the machine, and the reply says how it went: `!cwd`,
//! `!write PATH`, `!read PATH`, `!swap PATH`, which moves it away, `!mark PATH`, which makes a folder an application on a Mac, `!outside PATH`, which asks for it with the tool it was given for that, `!ask`, which asks a clarifying question, `!spawn`, which starts a child that outlives the turn and gives its pid, `!told`, which repeats all it was told, and `!die`, which gives its own and ends once the turn has, `!tools`, which lists the tools of the MCP servers it was given at an address, and `!tool SERVER TOOL JSON`, which calls one.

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
    // Harbor's own is a program and has no address.
    let servers: Vec<&Value> = servers.as_array()?.iter().filter(|s| s["url"].is_string()).collect();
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
fn act(what: &str, servers: &Value) -> Option<String> {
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
        "outside" => outside(servers.as_array()?.iter().find(|s| s["name"] == "harbor")?, path),
        "swap" => match std::fs::rename(path, "was").or_else(|_| std::fs::rename(path, "/tmp/was")) {
            Ok(()) => format!("took away {path}"),
            Err(e) => format!("could not take away {path}: {:?}", e.kind()),
        },
        "mark" => {
            // The bit that makes a folder an application to macOS.
            let bit = format!("{}20{}", "0".repeat(16), "0".repeat(46));
            match std::process::Command::new("xattr").args(["-wx", "com.apple.FinderInfo", &bit, path]).status() {
                Ok(done) if done.success() => format!("marked {path}"),
                _ => format!("could not mark {path}"),
            }
        }
        "die" => format!("dying {}", std::process::id()),
        "spawn" => match std::process::Command::new("sleep").arg("300").spawn() {
            Ok(child) => format!("spawned {}", child.id()),
            Err(e) => format!("could not spawn: {e}"),
        },
        _ => return None,
    })
}

/// Start the tool server it was given, and call its one tool.
fn outside(server: &Value, path: &str) -> String {
    let word = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let mut child = std::process::Command::new(word(&server["command"]))
        .args(server["args"].as_array().into_iter().flatten().map(word))
        .envs(server["env"].as_array().into_iter().flatten().map(|e| (word(&e["name"]), word(&e["value"]))))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("the tool server starts");
    let (mut to, mut from) =
        (child.stdin.take().unwrap(), std::io::BufReader::new(child.stdout.take().unwrap()).lines());
    let mut call = |id: u32, method: &str, params: Value| -> Value {
        writeln!(to, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).unwrap();
        serde_json::from_str(&from.next().expect("an answer").unwrap()).unwrap()
    };
    call(1, "initialize", json!({"protocolVersion": "2025-06-18"}));
    let tool = call(2, "tools/list", json!({}))["result"]["tools"][0]["name"].clone();
    let said = call(3, "tools/call", json!({"name": tool, "arguments": {"path": path}}));
    let _ = child.kill();
    let _ = child.wait();
    word(&said["result"]["content"][0]["text"])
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
    let start = std::env::var_os("MOCK_START").map(std::path::PathBuf::from);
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
    let remembers = std::env::var("MOCK_REMEMBERS").unwrap_or_default();
    let kept = |id: &Value| format!("mock-session-{}", id.as_str().unwrap_or_default());
    let mut turns = 0;
    let mut servers = json!([]);
    while let Ok(msg) = lines.recv() {
        let id = msg["id"].clone();
        let reply = |result: Value| send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
        while start.as_ref().is_some_and(|file| msg["method"] == "initialize" && !file.exists()) {
            std::thread::sleep(Duration::from_millis(5));
        }
        match msg["method"].as_str() {
            Some("initialize") => reply(json!({
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": remembers == "load",
                    "sessionCapabilities": if remembers == "resume" { json!({"resume": {}}) } else { json!({}) },
                    "mcpCapabilities": {"http": true},
                },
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
                let session = json!(format!("mock-{}", std::process::id()));
                if !remembers.is_empty() {
                    std::fs::write(kept(&session), "0").unwrap();
                }
                reply(json!({"sessionId": session}));
            }
            Some(how @ ("session/resume" | "session/load")) if how.ends_with(&remembers) && !remembers.is_empty() => {
                let session = &msg["params"]["sessionId"];
                match std::fs::read_to_string(kept(session)) {
                    Ok(had) => {
                        turns = had.parse().unwrap();
                        servers = msg["params"]["mcpServers"].clone();
                        if how == "session/load" {
                            send(
                                json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update":
                                {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Said before. "}}}}),
                            );
                        }
                        reply(json!({}));
                    }
                    Err(_) => send(
                        json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32002, "message": "Resource not found"}}),
                    ),
                }
            }
            Some("session/prompt") => {
                turns += 1;
                let session = &msg["params"]["sessionId"];
                if !remembers.is_empty() {
                    std::fs::write(kept(session), turns.to_string()).unwrap();
                }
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
                    .or_else(|| last.ends_with("!told").then(|| text.to_owned()))
                    .or_else(|| {
                        last.split_once(" says: ")
                            .and_then(|(_, what)| with_tools(what, &servers).or_else(|| act(what, &servers)))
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
                if last.ends_with("!die") {
                    return;
                }
            }
            Some(_) if !id.is_null() => {
                send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}}))
            }
            _ => {}
        }
    }
}
