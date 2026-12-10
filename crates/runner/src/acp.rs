//! A small client for the Agent Client Protocol: JSON-RPC 2.0, one message per line, over the harness's stdin and
//! stdout. It covers what a runner needs for a turn: initialize, session/new, session/prompt, the session/update
//! notifications that come back, and the harness's permission requests.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc::UnboundedSender;

/// What a harness reports while it works on a prompt.
#[derive(Debug, PartialEq)]
pub enum Update {
    /// A piece of the reply.
    Text(String),
    /// A step worth keeping: a tool call's title and status, or a plan. Never the tool's output.
    Step(Value),
}

/// How long a harness has to end its turn after it is told to cancel. Past this, the runner gives up on it. Five
/// seconds, or the milliseconds in HARBOR_STOP_GRACE_MS, which the tests shorten so as not to wait it out.
fn stop_grace() -> Duration {
    std::env::var("HARBOR_STOP_GRACE_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(Duration::from_secs(5), Duration::from_millis)
}

pub struct Harness {
    /// Dropped with the harness, which stops it and everything it started.
    _group: crate::procs::Group,
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next: u64,
    /// Answer the harness's permission requests with "allow once". Off, they are rejected.
    pub allow_tools: bool,
    /// Print every line in and out, for the probe.
    pub trace: bool,
    /// The ways to give it a key that the harness offered at initialize, and the one used, if any.
    pub auth_methods: Vec<String>,
    pub signed_in_with: Option<String>,
    /// The model to ask the harness for once a session is open. None leaves the harness's own default.
    pub model: Option<String>,
}

impl Harness {
    pub fn spawn(cmd: &[String], cwd: &Path) -> Result<Self> {
        let mut command = Command::new(&cmd[0]);
        command
            .args(&cmd[1..])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if std::env::var_os("RUNNER_HARNESS_STDERR").is_some() { Stdio::inherit() } else { Stdio::null() });
        // The runner's own secrets are not an agent's to read.
        for secret in ["HARBOR_RUNNER_TOKEN", "SB_ADMIN_TOKEN"] {
            command.env_remove(secret);
        }
        // A harness here runs on an API key (`key`), never on somebody's plan.
        for plan in PLAN_TOKENS {
            command.env_remove(plan);
        }
        // In the runner's image, a harness is another user than the runner.
        crate::sandbox::run_apart(&mut command)?;
        crate::procs::own_group(&mut command);
        let mut child = command.spawn().with_context(|| format!("could not start `{}`", cmd.join(" ")))?;
        let group = crate::procs::Group::of(&child);
        let stdin = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Ok(Self {
            _group: group,
            _child: child,
            stdin,
            lines,
            next: 0,
            allow_tools: false,
            trace: false,
            auth_methods: Vec::new(),
            signed_in_with: None,
            model: None,
        })
    }

    async fn send(&mut self, v: Value) -> Result<()> {
        let mut line = v.to_string();
        if self.trace {
            eprintln!("  -> {line}");
        }
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    /// Send a request and read until its answer, handling whatever the harness sends in between.
    pub async fn request(
        &mut self,
        method: &str,
        params: Value,
        updates: Option<&UnboundedSender<Update>>,
    ) -> Result<Value> {
        self.exchange(method, params, updates, std::future::pending()).await
    }

    /// The same, for a request that can be stopped. When `stop` finishes, the harness is sent session/cancel and has
    /// `stop_grace()` to answer the request. It is an error if it does not.
    async fn exchange(
        &mut self,
        method: &str,
        params: Value,
        updates: Option<&UnboundedSender<Update>>,
        stop: impl Future<Output = ()>,
    ) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        let session = params["sessionId"].clone();
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await?;
        let mut stop = std::pin::pin!(stop);
        // Set once the harness has been told to cancel.
        let mut give_up: Option<tokio::time::Instant> = None;
        loop {
            let line = tokio::select! {
                line = self.lines.next_line() => Some(line?),
                _ = &mut stop, if give_up.is_none() => None,
                _ = tokio::time::sleep_until(give_up.unwrap_or_else(tokio::time::Instant::now)), if give_up.is_some() => bail!("the harness did not stop within {:?} of being asked", stop_grace()),
            };
            let Some(line) = line else {
                self.send(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}))
                    .await?;
                give_up = Some(tokio::time::Instant::now() + stop_grace());
                continue;
            };
            let Some(line) = line else { bail!("the harness exited during {method}") };
            // Some harnesses print a banner or a log line on stdout. Anything that is not a JSON object is skipped.
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            if self.trace {
                eprintln!("  <- {line}");
            }
            match (msg.get("method").and_then(Value::as_str), msg.get("id")) {
                (None, Some(got)) if got.as_u64() == Some(id) => {
                    if let Some(e) = msg.get("error") {
                        bail!("{method} failed: {e}");
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }
                (Some("session/request_permission"), Some(req)) => {
                    // ACP: once a turn is cancelled, every permission request still open is answered `cancelled`.
                    let outcome = if give_up.is_some() {
                        json!({"outcome": "cancelled"})
                    } else {
                        permission(&msg["params"]["options"], self.allow_tools)
                    };
                    self.send(json!({"jsonrpc": "2.0", "id": req, "result": {"outcome": outcome}})).await?;
                }
                // This client offers no file or terminal access, so any other request is one it does not serve.
                (Some(other), Some(req)) => {
                    self.send(json!({"jsonrpc": "2.0", "id": req, "error": {"code": -32601, "message": format!("{other} is not offered by this client")}})).await?;
                }
                (Some("session/update"), None) => {
                    if let (Some(tx), Some(u)) = (updates, update(&msg["params"]["update"])) {
                        let _ = tx.send(u);
                    }
                }
                _ => {}
            }
        }
    }

    /// The handshake. Returns what the harness says about itself, and remembers the ways it offers to take a key.
    pub async fn initialize(&mut self) -> Result<Value> {
        let params = json!({
            "protocolVersion": 1,
            "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
            "clientInfo": {"name": "harbor-runner", "title": "Harbor runner", "version": env!("CARGO_PKG_VERSION")},
        });
        let info = self.request("initialize", params, None).await?;
        self.auth_methods = info["authMethods"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect();
        Ok(info)
    }

    /// Open a session, giving the harness its API key first when it offers a method for one. The key itself comes
    /// from the harness's own environment variable. A harness that offers the method and has no key is not started
    /// on whatever else is signed in on the machine: that is somebody's plan, which is theirs alone (`key`). Some
    /// harnesses (Gemini CLI) open a session without a key and then hang on the first prompt, so this cannot wait
    /// for session/new to fail.
    pub async fn new_session(&mut self, cwd: &Path) -> Result<String> {
        if let Some(method) = self.auth_methods.iter().find(|m| m.contains("api-key") || m.contains("api_key")).cloned()
        {
            self.request("authenticate", json!({"methodId": method}), None)
                .await
                .with_context(|| format!("the harness did not take an API key (`{method}`)"))?;
            self.signed_in_with = Some(method);
        }
        let r = self.request("session/new", json!({"cwd": cwd, "mcpServers": []}), None).await?;
        let id = r["sessionId"].as_str().map(str::to_owned).context("session/new gave no sessionId")?;
        if let Some(model) = self.model.clone() {
            // The config option is the current way to choose a model; set_model is the older, unstable one.
            let set = self
                .request(
                    "session/set_config_option",
                    json!({"sessionId": id, "configId": "model", "value": model}),
                    None,
                )
                .await;
            if let Err(e) = set {
                self.request("session/set_model", json!({"sessionId": id, "modelId": model}), None)
                    .await
                    .with_context(|| format!("{e:#}; the harness would not use model `{model}`"))?;
            }
        }
        Ok(id)
    }

    /// One turn. Returns why the harness stopped, which is `cancelled` when `stop` finished first and the harness
    /// obeyed.
    pub async fn prompt(
        &mut self,
        session: &str,
        text: &str,
        updates: &UnboundedSender<Update>,
        stop: impl Future<Output = ()>,
    ) -> Result<String> {
        let r = self
            .exchange(
                "session/prompt",
                json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
                Some(updates),
                stop,
            )
            .await?;
        Ok(r["stopReason"].as_str().unwrap_or("unknown").to_owned())
    }
}

/// The answer to a permission request: the harness's "allow once" option if tools are allowed, else its "reject
/// once". A harness that offers neither is answered `cancelled`.
fn permission(options: &Value, allow: bool) -> Value {
    let want = if allow { "allow_once" } else { "reject_once" };
    let pick = options.as_array().and_then(|o| o.iter().find(|o| o["kind"] == want));
    match pick {
        Some(o) => json!({"outcome": "selected", "optionId": o["optionId"]}),
        None => json!({"outcome": "cancelled"}),
    }
}

fn update(u: &Value) -> Option<Update> {
    match u["sessionUpdate"].as_str()? {
        "agent_message_chunk" => u["content"]["text"].as_str().map(|t| Update::Text(t.to_owned())),
        "tool_call" => Some(Update::Step(
            json!({"type": "tool_call", "id": u["toolCallId"], "title": u["title"], "kind": u["kind"], "status": u["status"]}),
        )),
        // Only a change of status is kept. The output that arrives with it stays on this machine.
        "tool_call_update" if u["status"].is_string() => {
            Some(Update::Step(json!({"type": "tool_call_update", "id": u["toolCallId"], "status": u["status"]})))
        }
        "plan" => Some(Update::Step(json!({"type": "plan", "entries": u["entries"]}))),
        _ => None,
    }
}

/// The harnesses this runner knows how to start. Anything else is taken as a command line.
pub const HARNESSES: [(&str, &str); 5] = [
    ("mock", "mock-harness"),
    ("claude", "npx -y @agentclientprotocol/claude-agent-acp@0.113.0"),
    ("codex", "npx -y @agentclientprotocol/codex-acp@2.12.1"),
    ("gemini", "npx -y @google/gemini-cli@0.71.1 --acp"),
    ("opencode", "npx -y opencode-ai@1.19.6 acp"),
];

/// What a harness's plan sign-in can be handed to it in. A harness never gets these from the runner.
const PLAN_TOKENS: [&str; 2] = ["CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR"];

/// What each harness takes its API key from: any one of these is enough. The last two of Claude's are switches
/// (`SWITCHES`), which say the key is a cloud provider's own. A harness not listed needs none (opencode's free models), or is a command line of the
/// runner's own, which is its owner's to set up.
const KEYS: [(&str, &[&str]); 3] = [
    ("claude", &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX"]),
    ("codex", &["OPENAI_API_KEY", "CODEX_API_KEY"]),
    ("gemini", &["GEMINI_API_KEY", "GOOGLE_API_KEY"]),
];

/// The names in `KEYS` that turn something on, and hold no key. One set to `0` or `false` is off, which is how the
/// harness itself reads it, and so is not a key.
const SWITCHES: [&str; 2] = ["CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX"];

/// Whether `value`, what an environment variable in `KEYS` holds, gives the harness a key.
fn gives_a_key(name: &str, value: &str) -> bool {
    if SWITCHES.contains(&name) {
        return ["1", "true", "yes", "on"].contains(&value.trim().to_ascii_lowercase().as_str());
    }
    !value.trim().is_empty()
}

/// Refuses to start a harness that has no API key. Harnesses run on keys alone: a Claude, ChatGPT or Google plan
/// signed in on the machine is one person's, and its terms do not let a program like this one run on it. `cmd` is
/// the harness's command and `held` gives what an environment variable holds, if it is set.
pub fn key(cmd: &[String], held: impl Fn(&str) -> Option<String>) -> Result<()> {
    let Some((name, keys)) = KEYS.iter().find(|(name, _)| known(name).is_some_and(|line| line == cmd)) else {
        return Ok(());
    };
    if keys.iter().any(|k| held(k).is_some_and(|value| gives_a_key(k, &value))) {
        return Ok(());
    }
    anyhow::bail!(
        "my runner has no API key for {name}: set {} where the runner starts. A plan signed in on the machine is not used",
        keys[0]
    )
}

/// What the runner's environment holds for `name`.
pub fn in_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The command for a harness this runner knows by name. An agent may ask for one of these and nothing else: what an
/// agent asks for comes from the switchboard, and that must never be able to name a program to run.
pub fn known(harness: &str) -> Option<Vec<String>> {
    if harness == "mock" {
        // The mock is built next to the runner.
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| Some(p.parent()?.join(format!("mock-harness{}", std::env::consts::EXE_SUFFIX))));
        return Some(vec![exe.map(|p| p.to_string_lossy().into_owned()).unwrap_or("mock-harness".into())]);
    }
    let (_, line) = HARNESSES.iter().find(|(name, _)| *name == harness)?;
    Some(line.split_whitespace().map(str::to_owned).collect())
}

/// The command for a harness named on this runner's own command line: a known name, or a command line.
pub fn command(harness: &str) -> Vec<String> {
    known(harness).unwrap_or_else(|| harness.split_whitespace().map(str::to_owned).collect())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::claude_without_a_key("claude", &[], false)]
    #[case::claude_with_its_key("claude", &["ANTHROPIC_API_KEY"], true)]
    #[case::claude_on_a_cloud_providers("claude", &["CLAUDE_CODE_USE_BEDROCK"], true)]
    #[case::claude_with_a_plans_token_alone("claude", &["CLAUDE_CODE_OAUTH_TOKEN"], false)]
    #[case::codex_with_another_harnesss_key("codex", &["ANTHROPIC_API_KEY"], false)]
    #[case::codex_with_either_of_its_keys("codex", &["CODEX_API_KEY"], true)]
    #[case::gemini_without_a_key("gemini", &[], false)]
    #[case::opencode_needs_none("opencode", &[], true)]
    #[case::the_mock_needs_none("mock", &[], true)]
    fn a_harness_starts_only_with_an_api_key(#[case] harness: &str, #[case] set: &[&str], #[case] starts: bool) {
        let said = key(&known(harness).unwrap(), |name| set.contains(&name).then(|| "1".to_owned()));
        assert_eq!(said.is_ok(), starts, "{said:?}");
        if let Err(e) = said {
            let e = e.to_string();
            assert!(e.contains(harness) && e.contains("API key") && e.contains("plan"), "{e}");
        }
    }

    #[rstest]
    #[case::a_key("ANTHROPIC_API_KEY", "sk-ant-1", true)]
    #[case::a_key_set_to_nothing("ANTHROPIC_API_KEY", " ", false)]
    #[case::a_switch_on("CLAUDE_CODE_USE_BEDROCK", "1", true)]
    #[case::a_switch_said_on("CLAUDE_CODE_USE_VERTEX", "True", true)]
    #[case::a_switch_off("CLAUDE_CODE_USE_BEDROCK", "0", false)]
    #[case::a_switch_said_off("CLAUDE_CODE_USE_VERTEX", "false", false)]
    fn a_switch_that_is_off_is_not_a_key(#[case] name: &str, #[case] value: &str, #[case] starts: bool) {
        let said = key(&known("claude").unwrap(), |asked| (asked == name).then(|| value.to_owned()));
        assert_eq!(said.is_ok(), starts, "{said:?}");
    }

    #[test]
    fn a_command_line_of_the_runners_own_is_its_owners_to_set_up() {
        assert!(key(&command("npx -y some-acp-agent"), |_| None).is_ok());
    }

    fn options() -> Value {
        json!([{"optionId": "always", "kind": "allow_always"}, {"optionId": "yes", "kind": "allow_once"}, {"optionId": "no", "kind": "reject_once"}])
    }

    #[rstest]
    #[case::allowed_picks_allow_once_not_always(true, json!({"outcome": "selected", "optionId": "yes"}))]
    #[case::refused_picks_reject_once(false, json!({"outcome": "selected", "optionId": "no"}))]
    fn a_permission_request_is_answered_with_the_matching_option(#[case] allow: bool, #[case] want: Value) {
        assert_eq!(permission(&options(), allow), want);
    }

    /// Never something broader than asked: with only "allow always" on offer, allowing once is not possible.
    #[rstest]
    #[case::no_allow_once(json!([{"optionId": "always", "kind": "allow_always"}]), true)]
    #[case::no_reject_once(json!([{"optionId": "never", "kind": "reject_always"}]), false)]
    #[case::no_options(Value::Null, true)]
    fn a_permission_request_without_the_option_wanted_is_cancelled(#[case] options: Value, #[case] allow: bool) {
        assert_eq!(permission(&options, allow), json!({"outcome": "cancelled"}));
    }

    #[test]
    fn a_text_chunk_is_a_piece_of_the_reply() {
        assert_eq!(
            update(&json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "hi "}})),
            Some(Update::Text("hi ".into()))
        );
    }

    #[test]
    fn a_tool_call_keeps_its_title_and_status_but_not_its_input() {
        let u = json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Read a.txt", "kind": "read", "status": "pending", "rawInput": {"path": "a.txt"}, "content": [{"type": "text"}]});
        assert_eq!(
            update(&u),
            Some(Update::Step(
                json!({"type": "tool_call", "id": "c1", "title": "Read a.txt", "kind": "read", "status": "pending"})
            ))
        );
    }

    #[test]
    fn a_tool_call_update_keeps_its_status_but_not_its_output() {
        let u = json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed", "content": [{"type": "content", "content": {"type": "text", "text": "secret"}}]});
        assert_eq!(
            update(&u),
            Some(Update::Step(json!({"type": "tool_call_update", "id": "c1", "status": "completed"})))
        );
    }

    #[test]
    fn a_plan_is_a_step() {
        let entries = json!([{"content": "look", "status": "pending"}]);
        assert_eq!(
            update(&json!({"sessionUpdate": "plan", "entries": entries})),
            Some(Update::Step(json!({"type": "plan", "entries": entries})))
        );
    }

    #[rstest]
    #[case::output_without_a_status(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "content": [{"type": "text", "text": "secret"}]}))]
    #[case::a_chunk_that_is_not_text(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "image", "data": "..."}}))]
    #[case::a_thought(json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "hmm"}}))]
    #[case::no_kind(json!({"content": {"type": "text", "text": "hi"}}))]
    fn updates_that_carry_nothing_to_pass_on_are_dropped(#[case] u: Value) {
        assert_eq!(update(&u), None);
    }

    #[rstest]
    #[case::claude("claude", "npx -y @agentclientprotocol/claude-agent-acp@0.113.0")]
    #[case::gemini("gemini", "npx -y @google/gemini-cli@0.71.1 --acp")]
    fn a_known_harness_is_its_pinned_command(#[case] name: &str, #[case] line: &str) {
        assert_eq!(known(name).unwrap().join(" "), line);
    }

    #[rstest]
    #[case::a_path("/bin/sh")]
    #[case::a_program_on_the_path("mock-harness")]
    #[case::a_known_name_with_arguments("claude --dangerously-skip-permissions")]
    #[case::a_different_case("Claude")]
    #[case::empty("")]
    fn anything_but_a_known_name_is_not_known(#[case] name: &str) {
        assert_eq!(known(name), None);
    }

    #[test]
    fn a_command_line_named_on_the_runners_own_command_line_is_run_as_given() {
        assert_eq!(command("./my-harness --acp  -v"), vec!["./my-harness", "--acp", "-v"]);
    }
}
