//! harbor-acp as an editor uses it: ACP on its stdin and stdout, against a test switchboard where a runner on the mock
//! harness hosts the agents.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use harbor_sdk::testing::{Caller, Org, PATIENCE};
use pretty_assertions::assert_eq;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// The runner and its mock harness. They are another package's binaries, which Cargo does not build for these tests,
/// so they are built here, into a target directory of their own: built into the shared one, with this package's
/// dev-dependencies' features they would differ, and each build would replace the other's binaries under running tests.
fn runner_exe() -> PathBuf {
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("runner");
    let built = std::process::Command::new(env!("CARGO"))
        .args(["build", "-q", "-p", "runner", "--bins", "--target-dir"])
        .arg(&target)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .status()
        .expect("cargo runs");
    assert!(built.success(), "the runner builds");
    target.join("debug/runner")
}

/// A runner for `org`'s runner `local`, connected, its mock harness typing a word every `delay_ms`. It is killed when
/// dropped.
async fn runner(org: &Org, delay_ms: u64) -> Child {
    let child = Command::new(runner_exe())
        // Every tool the mock harness asks for is refused, so a turn shows a tool that failed. The settings it keeps
        // go in a folder of the test's own, never the one on this machine.
        .args(["run", "--url", org.url(), "--no-tools"])
        // A Mac always has a sandbox. Elsewhere there may be none, and a runner with none runs no turn until told it may.
        .args(if cfg!(target_os = "macos") { &[][..] } else { &["--unrestricted"][..] })
        .env("HARBOR_HOME", std::env::temp_dir().join(format!("harbor-acp-home-{}", std::process::id())))
        .env("HARBOR_RUNNER_TOKEN", &org.runner.token)
        .current_dir(std::env::temp_dir())
        .env("MOCK_DELAY_MS", delay_ms.to_string())
        .kill_on_drop(true)
        .spawn()
        .expect("the runner starts");
    tokio::time::timeout(PATIENCE, async {
        while org.me.get("/v1/runners").await.ok()["runners"][0]["here"] != true {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the runner connects");
    child
}

/// The editor's side: harbor-acp started with these flags, and JSON-RPC over its stdin and stdout.
struct Editor {
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next: u64,
}

impl Editor {
    /// harbor-acp with these flags and, when given, this token in `HARBOR_TOKEN`.
    fn start(flags: &[&str], token: Option<&str>) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_harbor-acp"))
            .args(flags)
            // Nothing from the machine running the tests: no .harbor.json, no HARBOR_ variables.
            .current_dir(std::env::temp_dir())
            .env("HARBOR_CONFIG", "/nonexistent/.harbor.json")
            .env_remove("HARBOR_URL")
            .env_remove("HARBOR_AGENT")
            .env("HARBOR_TOKEN", token.unwrap_or_default())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("harbor-acp starts");
        let (stdin, lines) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()).lines());
        Self { _child: child, stdin, lines, next: 0 }
    }

    /// harbor-acp signed in to `org` as `me`.
    fn signed_in(org: &Org, flags: &[&str]) -> Self {
        Self::start(&[&["--url", org.url()], flags].concat(), Some(&org.me.token))
    }

    async fn send(&mut self, v: Value) {
        self.stdin.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }

    async fn read(&mut self) -> Value {
        let line = tokio::time::timeout(PATIENCE, self.lines.next_line())
            .await
            .expect("harbor-acp went quiet")
            .unwrap()
            .expect("harbor-acp exited");
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("stdout carries only JSON-RPC, got {line:?}"))
    }

    /// Send a request and read until its answer. Gives the session/update notifications that came first, and the
    /// answer: its result, or its error.
    async fn request(&mut self, method: &str, params: Value) -> (Vec<Value>, Result<Value, Value>) {
        let id = self.begin(method, params).await;
        self.answer(id, |_| false).await
    }

    async fn begin(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params})).await;
        self.next
    }

    /// Read until the answer to `id`, collecting updates. `then` is told each update, and returns true once to have
    /// the turn cancelled there.
    async fn answer(&mut self, id: u64, mut then: impl FnMut(&Value) -> bool) -> (Vec<Value>, Result<Value, Value>) {
        let mut updates = Vec::new();
        loop {
            let m = self.read().await;
            if m["id"] == id {
                return (updates, m.get("result").cloned().ok_or(m["error"].clone()));
            }
            assert_eq!(m["method"], "session/update", "harbor-acp asks the editor for nothing: {m}");
            if then(&m["params"]["update"]) {
                let session = m["params"]["sessionId"].clone();
                self.send(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}))
                    .await;
            }
            updates.push(m["params"]["update"].clone());
        }
    }

    /// initialize and session/new. Gives the session's id and what session/new answered.
    async fn session(&mut self) -> (String, Value) {
        let (_, init) = self.request("initialize", json!({"protocolVersion": 1, "clientCapabilities": {}})).await;
        assert_eq!(init.unwrap()["protocolVersion"], 1);
        let (_, new) = self.request("session/new", json!({"cwd": "/tmp", "mcpServers": []})).await;
        let new = new.unwrap();
        (new["sessionId"].as_str().unwrap().to_owned(), new)
    }

    async fn prompt(&mut self, session: &str, text: &str) -> (Vec<Value>, Result<Value, Value>) {
        self.request("session/prompt", json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]})).await
    }
}

fn typed(updates: &[Value]) -> String {
    updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
        .map(|u| u["content"]["text"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_prompt_comes_back_as_the_agents_turn() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let _runner = runner(&org, 20).await;
    let mut editor = Editor::signed_in(&org, &["--agent", "fox"]);
    let (session, new) = editor.session().await;
    assert_eq!(
        (&new["configOptions"][0]["currentValue"], offered(&new["configOptions"])),
        (&json!(fox), vec![json!(fox)]),
        "with --agent, the chat is with that agent from the start"
    );

    let (updates, done) = editor.prompt(&session, "hello").await;
    assert_eq!(done.unwrap(), json!({"stopReason": "end_turn"}));
    assert_eq!(typed(&updates), "Mock turn 1 (tool refused). You said: @me says: hello");
    let steps: Vec<&Value> = updates.iter().filter(|u| u["sessionUpdate"] != "agent_message_chunk").collect();
    assert_eq!(
        steps,
        vec![
            &json!({"sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Look around", "kind": "read", "status": "pending"}),
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "failed"}),
        ]
    );
    let (updates, _) = editor.prompt(&session, "again").await;
    assert!(typed(&updates).starts_with("Mock turn 2 "), "the session's prompts are one conversation with the agent");
}

/// Started with --agent, every chat is with that agent, and the picker offers no other.
#[tokio::test]
async fn a_chat_started_with_an_agent_cannot_be_moved_to_another() {
    let org = Org::new().await;
    let (_fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let mut editor = Editor::signed_in(&org, &["--agent", "fox"]);
    let (session, _) = editor.session().await;
    let (_, picked) = editor
        .request("session/set_config_option", json!({"sessionId": session, "configId": "agent", "value": owl}))
        .await;
    assert_eq!(picked.unwrap_err()["message"], "this chat is with @fox; open a new chat to talk to @owl");
}

/// No agent is picked for a chat. A prompt sent before one is picked is refused, and nothing is posted.
#[tokio::test]
async fn a_chat_with_no_agent_picked_takes_no_prompt() {
    let org = Org::new().await;
    org.agent("fox").await;
    let mut editor = Editor::signed_in(&org, &[]);
    let (session, _) = editor.session().await;
    let (updates, done) = editor.prompt(&session, "hello").await;
    assert_eq!(
        done.unwrap_err()["message"],
        "this chat has no agent yet: pick one with the Agent option, then send the prompt again"
    );
    assert_eq!((updates, org.log().await.into_iter().filter(|e| e["kind"] == "message").count()), (vec![], 0));
}

/// The agent's runner is not running. The editor is told what the turn is waiting for, and the turn begins when the
/// runner arrives.
#[tokio::test]
async fn a_prompt_to_an_agent_whose_runner_is_away_says_what_it_waits_for() {
    let org = Org::new().await;
    org.agent("fox").await;
    let mut editor = Editor::signed_in(&org, &["--agent", "fox"]);
    let (session, _) = editor.session().await;
    let id = editor
        .begin("session/prompt", json!({"sessionId": session, "prompt": [{"type": "text", "text": "hello"}]}))
        .await;
    let waiting = editor.read().await["params"]["update"].clone();
    assert_eq!(
        waiting,
        json!({"sessionUpdate": "tool_call", "toolCallId": "harbor-waiting-for-runner", "title": "Waiting for @fox's runner `local`, which has never connected. Your message is kept, and answered when the runner returns.", "kind": "other", "status": "in_progress"})
    );
    let _runner = runner(&org, 1).await;
    let (updates, done) = editor.answer(id, |_| false).await;
    assert_eq!(
        updates[0],
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "harbor-waiting-for-runner", "status": "completed"})
    );
    assert_eq!(
        (done.unwrap(), typed(&updates)),
        (json!({"stopReason": "end_turn"}), "Mock turn 1 (tool refused). You said: @me says: hello".to_owned())
    );
}

/// A reply marked `failed` is not the agent's answer. The editor shows it as the prompt's error.
#[tokio::test]
async fn a_failed_turn_is_the_prompts_error() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let _here = org.runner.stream(None).await;
    let mut editor = Editor::signed_in(&org, &["--agent", "fox"]);
    let (session, _) = editor.session().await;
    let id = editor
        .begin("session/prompt", json!({"sessionId": session, "prompt": [{"type": "text", "text": "hello"}]}))
        .await;
    let task = loop {
        if let Some(t) = org.runner.get(&format!("/v1/tasks?assignee={fox}")).await.ok()["tasks"][0]["id"].as_str() {
            break t.to_owned();
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "failed": true, "text": "My harness failed on this turn: it would not start"})).await.ok();
    let (updates, done) = editor.answer(id, |_| false).await;
    assert_eq!(
        (updates, done.unwrap_err()["message"].as_str()),
        (vec![], Some("My harness failed on this turn: it would not start")),
        "the runner is here, so nothing is waited for"
    );
}

/// The values the `agent` option offers.
fn offered(options: &Value) -> Vec<Value> {
    options[0]["options"].as_array().unwrap().iter().map(|o| o["value"].clone()).collect()
}

#[tokio::test]
async fn a_chat_is_with_the_agent_picked_before_its_first_prompt() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let _runner = runner(&org, 1).await;
    let mut editor = Editor::signed_in(&org, &[]);
    let (session, new) = editor.session().await;
    assert_eq!(
        (&new["configOptions"][0]["currentValue"], offered(&new["configOptions"])),
        (&json!("none"), vec![json!("none"), json!(fox), json!(owl)]),
        "no agent is picked for the chat"
    );
    let pick = |agent: &str| json!({"sessionId": session, "configId": "agent", "value": agent});

    let (_, picked) = editor.request("session/set_config_option", pick(&owl)).await;
    assert_eq!(picked.unwrap()["configOptions"][0]["currentValue"], owl, "no prompt yet, so the agent can be picked");
    let (updates, _) = editor.prompt(&session, "@fox what do you see").await;
    assert_eq!(
        typed(&updates),
        "Mock turn 1 (tool refused). You said: @me says: @fox what do you see",
        "a handle in a prompt is only text"
    );
    assert_eq!(offered(&updates[0]["configOptions"]), vec![json!(owl)], "the picker is left with the one agent");

    let (_, picked) = editor.request("session/set_config_option", pick(&fox)).await;
    assert_eq!(picked.unwrap_err()["message"], "this chat is with @owl; open a new chat to talk to @fox");
    let (_, picked) = editor.request("session/set_config_option", pick(&owl)).await;
    assert_eq!(
        offered(&picked.unwrap()["configOptions"]),
        vec![json!(owl)],
        "picking the agent it already has changes nothing"
    );
    editor.prompt(&session, "and now").await.1.unwrap();
    let asked: Vec<Value> = org
        .log()
        .await
        .into_iter()
        .filter(|e| e["kind"] == "message" && e["actor"] == org.me_id)
        .map(|e| e["body"]["opens"][0]["assignee"].clone())
        .collect();
    assert_eq!(asked, vec![json!(owl), json!(owl)]);
}

#[tokio::test]
async fn a_new_chat_with_an_agent_carries_on_its_one_conversation() {
    let org = Org::new().await;
    org.agent("fox").await;
    let _runner = runner(&org, 1).await;
    let mut editor = Editor::signed_in(&org, &["--agent", "fox"]);
    let (first, _) = editor.session().await;
    editor.prompt(&first, "hello").await.1.unwrap();
    let (_, new) = editor.request("session/new", json!({"cwd": "/tmp", "mcpServers": []})).await;
    let second = new.unwrap()["sessionId"].as_str().unwrap().to_owned();
    assert_ne!(first, second);
    let (updates, _) = editor.prompt(&second, "hello again").await;
    assert!(typed(&updates).starts_with("Mock turn 2 "), "the agent remembers the first chat: {}", typed(&updates));
}

/// `harbor rotate` while the editor is waiting on a turn: the new token is saved, then the old one is revoked, which
/// closes the stream. harbor-acp reads the file again and the turn carries on.
#[tokio::test]
async fn a_token_rotated_during_a_turn_is_read_again_from_its_file() {
    let org = Org::new().await;
    org.agent("fox").await;
    let _runner = runner(&org, 100).await;
    let file = std::env::temp_dir().join(format!("harbor-acp-rotated-{}.json", std::process::id()));
    std::fs::write(&file, json!({"url": org.url(), "person_token": org.me.token}).to_string()).unwrap();
    let mut editor = Editor::start(&["--config", file.to_str().unwrap(), "--agent", "fox"], None);
    let (session, _) = editor.session().await;

    let id = editor
        .begin("session/prompt", json!({"sessionId": session, "prompt": [{"type": "text", "text": "hello"}]}))
        .await;
    while editor.read().await["params"]["update"]["sessionUpdate"] != "agent_message_chunk" {}
    let old = org.me.get("/v1/me").await.ok()["token"]["id"].as_str().unwrap().to_owned();
    let new =
        org.me.post("/v1/tokens", json!({"label": "harbor rotate"})).await.ok()["token"].as_str().unwrap().to_owned();
    std::fs::write(&file, json!({"url": org.url(), "person_token": new}).to_string()).unwrap();
    Caller::new(org.url(), &new).post(&format!("/v1/tokens/{old}/revoke"), json!({})).await.ok();

    let (updates, done) = editor.answer(id, |_| false).await;
    assert_eq!(done.unwrap(), json!({"stopReason": "end_turn"}));
    assert!(
        typed(&updates).ends_with("You said: @me says: hello"),
        "the rest of the reply arrives: {:?}",
        typed(&updates)
    );
    let (updates, done) = editor.prompt(&session, "again").await;
    assert_eq!((done.unwrap(), typed(&updates).starts_with("Mock turn 2 ")), (json!({"stopReason": "end_turn"}), true));
    std::fs::remove_file(&file).unwrap();
}

/// A token given in the variable has no file to be read again from, so the editor is told what to do.
#[tokio::test]
async fn a_revoked_token_given_in_the_variable_is_an_error_that_says_what_to_do() {
    let org = Org::new().await;
    org.agent("fox").await;
    let _runner = runner(&org, 1).await;
    let mut editor = Editor::signed_in(&org, &["--agent", "fox"]);
    let (session, _) = editor.session().await;
    editor.prompt(&session, "hello").await.1.unwrap();
    let mine = org.me.get("/v1/me").await.ok()["token"]["id"].as_str().unwrap().to_owned();
    org.me.post(&format!("/v1/tokens/{mine}/revoke"), json!({})).await.ok();
    let (_, done) = editor.prompt(&session, "again").await;
    let message = done.unwrap_err()["message"].as_str().unwrap().to_owned();
    assert!(
        message.starts_with("the switchboard refused the token: ")
            && message.ends_with(". Give harbor-acp a new one and start it again."),
        "{message}"
    );
}

#[tokio::test]
async fn a_cancelled_prompt_stops_the_agents_turn() {
    let org = Org::new().await;
    org.agent("fox").await;
    let _runner = runner(&org, 200).await;
    let mut editor = Editor::signed_in(&org, &["--agent", "fox"]);
    let (session, _) = editor.session().await;

    let id = editor
        .begin(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "write a long answer"}]}),
        )
        .await;
    let mut once = true;
    let (updates, done) =
        editor.answer(id, |u| u["sessionUpdate"] == "agent_message_chunk" && std::mem::take(&mut once)).await;
    assert_eq!(done.unwrap(), json!({"stopReason": "cancelled"}));
    assert!(!typed(&updates).contains("You said"), "the turn ended partway: {:?}", typed(&updates));
    let reply = org.log().await.into_iter().rfind(|e| e["kind"] == "message").unwrap();
    assert_eq!(reply["body"]["stopped"], true, "the agent was asked to stop, and did");
}

#[rstest]
#[case::no_settings(false, &[], "no switchboard address")]
#[case::no_such_agent(true, &["--agent", "nobody"], "no agent here is called nobody")]
#[case::a_person_named_as_the_agent(true, &["--agent", "me"], "no agent here is called me")]
#[tokio::test]
async fn a_session_that_cannot_open_is_an_error_the_editor_shows(
    #[case] signed_in: bool,
    #[case] flags: &[&str],
    #[case] want: &str,
) {
    let org = Org::new().await;
    org.agent("fox").await;
    let mut editor = if signed_in { Editor::signed_in(&org, flags) } else { Editor::start(flags, None) };
    let (_, init) = editor.request("initialize", json!({"protocolVersion": 1})).await;
    assert!(init.is_ok(), "the handshake needs no switchboard");
    let (_, new) = editor.request("session/new", json!({"cwd": "/tmp", "mcpServers": []})).await;
    let message = new.unwrap_err()["message"].as_str().unwrap().to_owned();
    assert!(message.contains(want), "{message}");
}

#[tokio::test]
async fn a_runners_token_is_refused() {
    let org = Org::new().await;
    let mut editor = Editor::start(&["--url", org.url()], Some(&org.runner.token));
    let (_, new) = editor.request("session/new", json!({"cwd": "/tmp", "mcpServers": []})).await;
    assert!(new.unwrap_err()["message"].as_str().unwrap().contains("that token is not a person's"));
}

#[tokio::test]
async fn a_prompt_while_asks_are_paused_is_refused_with_why() {
    let org = Org::new().await;
    org.agent("fox").await;
    let _here = org.runner.stream(None).await;
    org.server
        .admin()
        .post(&format!("/v1/admin/orgs/{}/asks", org.id), json!({"paused": true, "reason": "back on Monday"}))
        .await
        .ok();
    let mut editor = Editor::signed_in(&org, &["--agent", "fox"]);
    let (session, _) = editor.session().await;
    let id = editor
        .begin("session/prompt", json!({"sessionId": session, "prompt": [{"type": "text", "text": "hello"}]}))
        .await;
    let (updates, done) = editor.answer(id, |_| false).await;
    assert_eq!(
        (updates, done.unwrap_err()["message"].as_str()),
        (vec![], Some("423 asking agents is paused in this org: back on Monday"))
    );
}
