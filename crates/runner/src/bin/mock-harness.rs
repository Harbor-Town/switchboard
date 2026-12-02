//! A stand-in harness that speaks the Agent Client Protocol on stdin and stdout, for tests that must not depend on a
//! model. Each prompt gets one tool call (with a permission request), then a reply typed out a word at a time. A
//! session/cancel between words ends the turn there, with stopReason `cancelled`.
//!
//!   MOCK_DELAY_MS          pause between words (default 15)
//!   MOCK_TOOL=0            skip the tool call and the permission request
//!   MOCK_IGNORE_CANCEL=1   go quiet and never answer when cancelled, like a harness that has hung
//!
//! A message that begins with `!` is something to do on the machine, and the reply says how it went: `!cwd`,
//! `!write PATH`, `!read PATH`, and `!spawn`, which starts a child that outlives the turn and gives its pid.

use std::io::{BufRead, Write};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use serde_json::{Value, json};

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
    let delay = Duration::from_millis(std::env::var("MOCK_DELAY_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(15));
    let tool = std::env::var("MOCK_TOOL").map(|v| v != "0").unwrap_or(true);
    let ignore_cancel = std::env::var("MOCK_IGNORE_CANCEL").is_ok_and(|v| v == "1");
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
    while let Ok(msg) = lines.recv() {
        let id = msg["id"].clone();
        let reply = |result: Value| send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
        match msg["method"].as_str() {
            Some("initialize") => reply(json!({
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": false},
                "agentInfo": {"name": "mock-harness", "title": "Mock harness", "version": env!("CARGO_PKG_VERSION")},
                "authMethods": [],
            })),
            Some("session/new") => reply(json!({"sessionId": "mock-session"})),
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
                if tool {
                    update(
                        json!({"sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Look around", "kind": "read", "status": "pending"}),
                    );
                    let options = json!([{"optionId": "yes", "name": "Allow", "kind": "allow_once"}, {"optionId": "no", "name": "Reject", "kind": "reject_once"}]);
                    send(
                        json!({"jsonrpc": "2.0", "id": 9000 + turns, "method": "session/request_permission", "params": {"sessionId": session, "toolCall": {"toolCallId": "call-1"}, "options": options}}),
                    );
                    // The next line in is the answer to the permission request.
                    let answer = lines.recv().unwrap_or(Value::Null);
                    allowed = if answer["result"]["outcome"]["optionId"] == "yes" { "allowed" } else { "refused" };
                    update(
                        json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": if allowed == "allowed" { "completed" } else { "failed" }}),
                    );
                }
                let last = text.lines().last().unwrap_or("");
                let mut cancelled = false;
                let said = last
                    .split_once(" says: ")
                    .and_then(|(_, what)| act(what))
                    .unwrap_or_else(|| format!("Mock turn {turns} (tool {allowed}). You said: {last}"));
                for word in said.split_inclusive(' ') {
                    // The pause between words is where a cancel is heard.
                    match lines.recv_timeout(delay) {
                        Ok(m) if m["method"] == "session/cancel" => {
                            cancelled = true;
                            break;
                        }
                        Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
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
