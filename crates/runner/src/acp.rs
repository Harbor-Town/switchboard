//! A small client for the Agent Client Protocol: JSON-RPC 2.0, one message per line, over the harness's stdin and
//! stdout. It covers what a runner needs for a turn: initialize, session/new, session/prompt, the session/update
//! notifications that come back, and the harness's permission requests.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use crate::outside::{Outside, Wanted};
use anyhow::{Context, Result, bail};
use harbor_sdk::settings::Approve;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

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

/// How long the computer's owner has to answer what a harness asks. After that it is refused, and the turn goes on.
pub fn answer_wait() -> Duration {
    std::env::var("HARBOR_ANSWER_WAIT_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(Duration::from_secs(20 * 60), Duration::from_millis)
}

/// How long a harness may work on one turn. The time it waits for a person is not counted.
fn turn_limit() -> Duration {
    std::env::var("HARBOR_TURN_LIMIT_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(Duration::from_secs(30 * 60), Duration::from_millis)
}

/// How long a harness has to start and answer `initialize`: the first run of one downloads it.
pub const STARTS_IN: Duration = Duration::from_secs(180);

/// An answer to what a harness asked: the id its step gave it, and what was said.
pub type Answer = (String, Said);

/// What was said to what a harness asked.
#[derive(Debug, Clone)]
pub enum Said {
    /// To a permission request: the id of the option chosen.
    Option(String),
    /// To a clarifying question: the form filled in, as the harness takes it. Null leaves it unanswered.
    Form(Value),
    /// Nothing: it could not be passed on.
    Nothing,
}

/// Who waits for an answer: the harness, by its own id for the request, or the tool it reads outside its folder with.
enum To {
    Harness(Value),
    Tool(tokio::sync::oneshot::Sender<bool>),
}

/// What a harness asked and is waiting to hear.
struct Asked {
    /// The step's id for it.
    id: String,
    to: To,
    /// What a permission request can be answered. None for a clarifying question.
    options: Option<Value>,
    until: tokio::time::Instant,
}

impl Asked {
    /// What the harness is told when this is said. None where it is no answer to this.
    fn told(&self, said: &Said) -> Option<Value> {
        match (said, &self.options) {
            (Said::Option(chosen), Some(options)) => options
                .as_array()
                .is_some_and(|all| all.iter().any(|o| o["optionId"] == *chosen))
                .then(|| json!({"outcome": {"outcome": "selected", "optionId": chosen}})),
            (Said::Form(Value::Null) | Said::Nothing, None) => Some(json!({"action": "decline"})),
            (Said::Form(filled), None) => Some(json!({"action": "accept", "content": filled})),
            (Said::Nothing, Some(options)) => Some(json!({"outcome": permission(options, false)})),
            _ => None,
        }
    }

    /// What it is told when its turn is stopped.
    fn cancelled(&self) -> Value {
        match self.options {
            Some(_) => json!({"outcome": {"outcome": "cancelled"}}),
            None => json!({"action": "cancel"}),
        }
    }
}

pub struct Harness {
    /// Dropped with the harness, which stops it and everything it started.
    _group: crate::procs::Group,
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next: u64,
    /// What the harness's permission requests are answered: "allow once", "reject once", or what `answers` says.
    pub approve: Approve,
    /// Whether the computer's owner reads what this turn asks, and so whether anyone does who may answer a permission
    /// request, and a clarifying question.
    pub owner_reads: bool,
    pub someone_reads: bool,
    /// The answers for the turn under way, where the switchboard takes them.
    pub answers: Option<UnboundedReceiver<Answer>>,
    /// Tell the harness that it may ask clarifying questions (ACP's `elicitation`, as a form). Set before `initialize`.
    pub clarifies: bool,
    /// How it reads what is outside its folder (`outside`), where a sandbox keeps it in. Set before `new_session`.
    pub outside: Option<Outside>,
    /// The tools of its agent's connections, served for as long as it runs. Set before `open_session`, and only where
    /// it takes MCP servers at an address (`takes_servers`).
    pub tools: Option<crate::tools::Tools>,
    /// Print every line in and out, for the probe.
    pub trace: bool,
    /// The ways to give it a key that the harness offered at initialize, and the one used, if any.
    pub auth_methods: Vec<String>,
    /// Whether it takes MCP servers at an address, which is how it is handed the tools of its agent's connections.
    pub takes_servers: bool,
    pub signed_in_with: Option<String>,
    /// It was started with no key (`Given::plan`): it is asked to take none, and runs on what it is signed in to.
    plan: bool,
    /// How it takes up a session of before, if it can.
    pub reopens: Option<&'static str>,
    /// The model to ask the harness for once a session is open. None leaves the harness's own default.
    pub model: Option<String>,
    /// It is started to be signed in (`signin`): it is told that a login command of its own can be run for it, so
    /// that it offers those.
    pub signs_in: bool,
}

impl Harness {
    pub fn spawn(cmd: &[String], cwd: &Path, given: &Given) -> Result<Self> {
        let mut command = Command::new(program(&cmd[0]));
        command
            .args(&cmd[1..])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if std::env::var_os("RUNNER_HARNESS_STDERR").is_some() { Stdio::inherit() } else { Stdio::null() });
        // The runner's own secrets are not an agent's to read.
        for secret in SECRETS {
            command.env_remove(secret);
        }
        for lent in &given.lent {
            command.env_remove(lent);
        }
        // A harness with a key runs on the key (`keys`), and is handed no plan's sign-in besides.
        if !given.plan {
            for plan in PLAN_TOKENS {
                command.env_remove(plan);
            }
        }
        if given.shared {
            for sign_in in SIGN_INS {
                command.env_remove(sign_in);
            }
        }
        command.envs(given.keys.iter().map(|(name, key)| (name, key)));
        // In the runner's image, a harness is another user than the runner.
        crate::sandbox::run_apart(&mut command)?;
        crate::procs::own_group(&mut command);
        let mut child = command.spawn().with_context(|| format!("could not start `{}`", cmd.join(" ")))?;
        let group = crate::procs::Group::of(&child);
        let stdin = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Ok(Self {
            _group: group,
            child,
            stdin,
            lines,
            next: 0,
            approve: Approve::Deny,
            owner_reads: false,
            someone_reads: false,
            answers: None,
            outside: None,
            tools: None,
            clarifies: false,
            trace: false,
            auth_methods: Vec::new(),
            takes_servers: false,
            reopens: None,
            signed_in_with: None,
            plan: given.plan,
            model: None,
            signs_in: false,
        })
    }

    /// Whether it ended by itself since it was last asked something.
    pub fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    async fn send(&mut self, v: Value) -> Result<()> {
        let mut line = v.to_string();
        if self.trace {
            eprintln!("  -> {line}");
        }
        line.push('\n');
        // One that reads no more would hold this up for good.
        let written = async {
            self.stdin.write_all(line.as_bytes()).await?;
            self.stdin.flush().await
        };
        Ok(tokio::time::timeout(Duration::from_secs(60), written).await.context("the harness stopped listening")??)
    }

    /// Answer a request of the harness's.
    async fn answer(&mut self, request: &Value, result: Value) -> Result<()> {
        self.send(json!({"jsonrpc": "2.0", "id": request, "result": result})).await
    }

    async fn tell(&mut self, to: To, told: Value) -> Result<()> {
        match to {
            To::Harness(request) => self.answer(&request, told).await,
            // It may have stopped waiting.
            To::Tool(said) => {
                let _ = said.send(told["outcome"]["optionId"] == "yes");
                Ok(())
            }
        }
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
        let mut asked: Vec<Asked> = Vec::new();
        let mut outsides = 0;
        let limit = (method == "session/prompt").then(turn_limit);
        let (mut worked, mut since, mut waited) = (Duration::ZERO, tokio::time::Instant::now(), false);
        loop {
            // The clock stands still while a question is open: what has passed counts unless one was.
            let now = tokio::time::Instant::now();
            if !waited {
                worked += now - since;
            }
            (since, waited) = (now, !asked.is_empty());
            let over = limit.filter(|_| asked.is_empty()).map(|l| now + l.saturating_sub(worked));
            let soonest = asked.iter().map(|a| a.until).min();
            let line = tokio::select! {
                _ = tokio::time::sleep_until(over.unwrap_or(now)), if over.is_some() => {
                    bail!("the turn ran past {} minutes", turn_limit().as_secs() / 60)
                }
                Some((ask, said)) = next(&mut self.answers), if !asked.is_empty() => {
                    // One given twice, or to a question of an earlier turn, or naming no option there is, answers nothing.
                    let told = asked.iter().position(|a| a.id == ask).and_then(|i| Some((i, asked[i].told(&said)?)));
                    if let Some((i, told)) = told {
                        let it = asked.remove(i);
                        self.tell(it.to, told).await?;
                    }
                    continue;
                }
                _ = tokio::time::sleep_until(soonest.unwrap_or_else(tokio::time::Instant::now)), if soonest.is_some() => {
                    let now = tokio::time::Instant::now();
                    for it in asked.extract_if(.., |a| a.until <= now).collect::<Vec<_>>() {
                        unanswered(updates, &it.id, "expired");
                        if let Some(told) = it.told(&Said::Nothing) {
                            self.tell(it.to, told).await?;
                        }
                    }
                    continue;
                }
                // Asked of the owner whatever this agent's setting is: that is about what it does in its own folder.
                Some(wanted) = wants(&mut self.outside), if updates.is_some() => {
                    outsides += 1;
                    let id = format!("outside-{id}-{outsides}");
                    let options = json!([
                        {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                        {"optionId": "no", "name": "Don't allow", "kind": "reject_once"},
                    ]);
                    let title = match wanted.folder {
                        true => "Read a copy of this folder, with all that is in it",
                        false => "Read a copy of this file",
                    };
                    let call = json!({"toolCallId": id, "title": title, "kind": "read", "locations": [{"path": wanted.path}]});
                    if let Some(tx) = updates {
                        let _ = tx.send(Update::Step(question(&id, &json!({"toolCall": call, "options": options}))));
                    }
                    if give_up.is_none() && self.answers.is_some() && self.owner_reads {
                        let until = tokio::time::Instant::now() + answer_wait();
                        asked.push(Asked { id, to: To::Tool(wanted.said), options: Some(options), until });
                    } else {
                        unanswered(updates, &id, "unreachable");
                        let _ = wanted.said.send(false);
                    }
                    continue;
                }
                line = self.lines.next_line() => Some(line?),
                _ = &mut stop, if give_up.is_none() => None,
                _ = tokio::time::sleep_until(give_up.unwrap_or_else(tokio::time::Instant::now)), if give_up.is_some() => bail!("the harness did not stop within {:?} of being asked", stop_grace()),
            };
            let Some(line) = line else {
                self.send(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}))
                    .await?;
                // ACP: once a turn is cancelled, everything it asks that is still open is answered as cancelled.
                for it in std::mem::take(&mut asked) {
                    unanswered(updates, &it.id, "cancelled");
                    let told = it.cancelled();
                    self.tell(it.to, told).await?;
                }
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
                    // It did not wait to hear.
                    for it in &asked {
                        unanswered(updates, &it.id, "cancelled");
                    }
                    if let Some(e) = msg.get("error") {
                        return Err(Refused { method: method.to_owned(), error: e.clone() }.into());
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }
                (Some("session/request_permission"), Some(req)) => {
                    let options = &msg["params"]["options"];
                    let outcome = match (give_up, self.approve, updates) {
                        (Some(_), ..) => json!({"outcome": "cancelled"}),
                        (None, Approve::Ask, Some(tx)) if self.answers.is_some() && self.owner_reads => {
                            let id = question_id(req);
                            let _ = tx.send(Update::Step(question(&id, &msg["params"])));
                            let until = tokio::time::Instant::now() + answer_wait();
                            asked.push(Asked {
                                id,
                                to: To::Harness(req.clone()),
                                options: Some(options.clone()),
                                until,
                            });
                            continue;
                        }
                        // Nobody who may answer reads this conversation: it is said and refused.
                        (None, Approve::Ask, Some(tx)) => {
                            let id = question_id(req);
                            let _ = tx.send(Update::Step(question(&id, &msg["params"])));
                            unanswered(updates, &id, "unreachable");
                            permission(options, false)
                        }
                        (None, approve, _) => permission(options, approve == Approve::Allow),
                    };
                    self.answer(req, json!({"outcome": outcome})).await?;
                }
                // A clarifying question has no yes or no, so nobody can answer it for a person: it is passed on whatever the
                // agent's setting is. Its form goes out and comes back as it is.
                (Some("elicitation/create"), Some(req)) if self.clarifies && clarifying(&msg["params"]) => {
                    let id = question_id(req);
                    let until = tokio::time::Instant::now() + answer_wait();
                    let it = Asked { id, to: To::Harness(req.clone()), options: None, until };
                    match updates {
                        _ if give_up.is_some() => self.answer(req, it.cancelled()).await?,
                        Some(tx) if self.answers.is_some() && self.someone_reads => {
                            let (message, form) = (&msg["params"]["message"], &msg["params"]["requestedSchema"]);
                            let _ = tx.send(Update::Step(
                                json!({"type": "form", "id": it.id, "message": message, "form": form}),
                            ));
                            asked.push(it);
                        }
                        _ => self.answer(req, json!({"action": "decline"})).await?,
                    }
                }
                // This client offers no file or terminal access, so any other request is one it does not serve.
                (Some(other), Some(req)) => {
                    self.send(json!({"jsonrpc": "2.0", "id": req, "error": {"code": -32601, "message": format!("{other} is not offered by this client")}})).await?;
                }
                // It wants to know no more, as when the call it was about was dropped.
                (Some("$/cancel_request"), None) => {
                    let gone = &msg["params"]["requestId"];
                    for it in asked.extract_if(.., |a| matches!(&a.to, To::Harness(request) if request == gone)) {
                        unanswered(updates, &it.id, "cancelled");
                    }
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

    /// Whether it was started with no key, to run on what it is signed in to (`Given::plan`).
    pub fn on_its_sign_in(&self) -> bool {
        self.plan
    }

    /// The handshake. Returns what the harness says about itself, and remembers the ways it offers to take a key.
    pub async fn initialize(&mut self) -> Result<Value> {
        let mut capabilities = json!({"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false});
        if self.clarifies {
            capabilities["elicitation"] = json!({"form": {}});
        }
        if self.signs_in {
            capabilities["auth"] = json!({"terminal": true});
            capabilities["_meta"] = json!({"terminal-auth": true});
        }
        let params = json!({
            "protocolVersion": 1,
            "clientCapabilities": capabilities,
            "clientInfo": {"name": "harbor-runner", "title": "Harbor runner", "version": env!("CARGO_PKG_VERSION")},
        });
        let info = self.request("initialize", params, None).await?;
        self.takes_servers = info["agentCapabilities"]["mcpCapabilities"]["http"] == true;
        self.auth_methods = info["authMethods"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect();
        let can = &info["agentCapabilities"];
        // The second also tells all that was said, which nobody here needs again.
        self.reopens = match (can["sessionCapabilities"]["resume"].is_object(), can["loadSession"] == true) {
            (true, _) => Some("session/resume"),
            (_, true) => Some("session/load"),
            _ => None,
        };
        Ok(info)
    }

    /// Open a session, or take up `earlier` where the harness still has it. Gives its id, and whether it is that one.
    ///
    /// The harness is given its API key first when it offers a method for one. The key itself comes
    /// from the harness's own environment variable. A harness that will not take its key does not go on to run on
    /// whatever else is signed in on the machine: some (Gemini CLI) open a session without a key and then hang on
    /// the first prompt, so this cannot wait for session/new to fail. One started with no key (`Given::plan`) is
    /// asked for none, and opens its session on what it is signed in to.
    pub async fn open_session(&mut self, cwd: &Path, earlier: Option<&str>) -> Result<(String, bool)> {
        let method = self.auth_methods.iter().find(|m| m.contains("api-key") || m.contains("api_key")).cloned();
        if let Some(method) = method.filter(|_| !self.plan) {
            self.request("authenticate", json!({"methodId": method}), None)
                .await
                .with_context(|| format!("the harness did not take an API key (`{method}`)"))?;
            self.signed_in_with = Some(method);
        }
        // Harbor's own first, then its connections'. A session taken up again is given them anew: their addresses
        // are not the ones it had.
        let tools = self.tools.as_ref().map_or_else(|| json!([]), crate::tools::Tools::servers);
        let own = self.outside.iter().map(|o| &o.server);
        let servers: Vec<&Value> = own.chain(tools.as_array().into_iter().flatten()).collect();
        let servers = json!(servers);
        let mut reopened = None;
        if let (Some(method), Some(id)) = (self.reopens, earlier) {
            let params = json!({"sessionId": id, "cwd": cwd, "mcpServers": servers});
            match self.request(method, params, None).await {
                Ok(_) => reopened = Some(id.to_owned()),
                // It has it no more, or cannot read it.
                Err(e) if e.downcast_ref::<Refused>().is_some_and(|r| !r.not_signed_in()) => {
                    say!("runner: a session could not be taken up again: {e:#}");
                }
                Err(e) => return Err(e),
            }
        }
        let same = reopened.is_some();
        let id = match reopened {
            Some(id) => id,
            None => {
                let r = self.request("session/new", json!({"cwd": cwd, "mcpServers": servers}), None).await?;
                r["sessionId"].as_str().map(str::to_owned).context("session/new gave no sessionId")?
            }
        };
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
                let older = self.request("session/set_model", json!({"sessionId": id, "modelId": model}), None).await;
                if let Err(older) = older {
                    // A harness that broke has not said anything of the model.
                    let refused = older.is::<Refused>();
                    let both = match (older.downcast_ref::<Refused>(), e.downcast_ref::<Refused>()) {
                        (Some(second), Some(first)) if second.said() == first.said() => older,
                        (_, Some(first)) => {
                            let first = first.said().to_owned();
                            older.context(first)
                        }
                        _ => older.context(format!("{e:#}")),
                    };
                    return Err(if refused { both.context(NoModel(model)) } else { both });
                }
            }
        }
        Ok((id, same))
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

/// The next answer, or never where there are none to come.
async fn next(answers: &mut Option<UnboundedReceiver<Answer>>) -> Option<Answer> {
    match answers {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// The next thing it wants from outside its folder, or never where it has no such tool.
async fn wants(outside: &mut Option<Outside>) -> Option<Wanted> {
    match outside {
        Some(outside) => outside.wanted.recv().await,
        None => std::future::pending().await,
    }
}

/// Whether a form is the agent asking its person something, which names the tool call it is asked with. The others are
/// not passed on: a tool server's, and Claude Code's own (`confirm_`), may ask for leave to do something, which whoever
/// asked the agent must not be able to give.
fn clarifying(asked: &Value) -> bool {
    asked["mode"] == "form" && asked["toolCallId"].as_str().is_some_and(|id| !id.starts_with("confirm_"))
}

/// What a question is called on the switchboard: the harness's own id for the request, which is its session's alone.
fn question_id(request: &Value) -> String {
    format!("ask-{}", request.as_str().map_or_else(|| request.to_string(), str::to_owned))
}

/// A permission request as a step: what the harness wants to do, in its own words, and what it can be answered.
fn question(id: &str, asked: &Value) -> Value {
    let call = &asked["toolCall"];
    let list = |v: &Value, each: fn(&Value) -> Value| v.as_array().into_iter().flatten().map(each).collect::<Value>();
    json!({
        "type": "permission",
        "id": id,
        "call": call["toolCallId"],
        "title": call["title"],
        "kind": call["kind"],
        "paths": list(&call["locations"], |l| l["path"].clone()),
        "options": list(&asked["options"], |o| json!({"id": o["optionId"], "name": o["name"], "kind": o["kind"]})),
    })
}

/// Say that a question stands no longer, though nobody answered it.
fn unanswered(updates: Option<&UnboundedSender<Update>>, id: &str, status: &str) {
    if let Some(tx) = updates {
        let _ = tx.send(Update::Step(json!({"type": "permission_update", "id": id, "status": status})));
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
/// The runner's own secrets, which nothing it starts is given.
pub const SECRETS: [&str; 2] = ["HARBOR_RUNNER_TOKEN", "SB_ADMIN_TOKEN"];

pub const HARNESSES: [(&str, &str); 5] = [
    ("mock", "mock-harness"),
    ("claude", "npx -y @agentclientprotocol/claude-agent-acp@0.113.0"),
    ("codex", "npx -y @agentclientprotocol/codex-acp@2.12.1"),
    ("gemini", "npx -y @google/gemini-cli@0.71.1 --acp"),
    ("opencode", "npx -y opencode-ai@1.19.6 acp"),
];

/// An answer from the harness that is an error, as the harness gave it.
#[derive(Debug)]
pub struct Refused {
    method: String,
    error: Value,
}

impl Refused {
    #[cfg(test)]
    pub fn new(method: &str, error: Value) -> Self {
        Self { method: method.to_owned(), error }
    }

    /// ACP's "authentication required". From a harness started with no key, it is signed in to nothing.
    pub fn not_signed_in(&self) -> bool {
        self.error["code"] == -32000
    }

    /// What the harness said, without what only a program reads around it. The whole of it is in the runner's log.
    pub fn said(&self) -> &str {
        let data = &self.error["data"];
        // Some libraries say what went wrong there, and only that something did in the message.
        let more = data["details"].as_str().or(data.as_str()).filter(|d| !d.trim().is_empty());
        let said = match self.error["message"].as_str().map(str::trim) {
            None | Some("" | "Internal error") => more.unwrap_or("it gave no reason").trim(),
            Some(said) => said,
        };
        ["Internal error: ", "Invalid params: "].iter().find_map(|p| said.strip_prefix(p)).unwrap_or(said)
    }

    /// Whether it says that its model's provider would not take the API key, in the words the providers use.
    pub fn of_the_key(&self) -> bool {
        let said = self.error.to_string().to_ascii_lowercase();
        ["invalid x-api-key", "invalid api key", "incorrect api key", "api key not valid", "invalid authentication"]
            .iter()
            .any(|words| said.contains(words))
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} failed: {}", self.method, self.error)
    }
}

impl std::error::Error for Refused {}

/// What a harness's plan sign-in can be handed to it in. A harness gets these from the runner only where it runs on
/// the plan (`Given::plan`).
const PLAN_TOKENS: [&str; 2] = ["CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR"];

/// What a harness on a runner shared with the org is not handed besides: a bearer token is somebody's sign-in to
/// whatever stands behind it, and is not on the list of what a shared runner runs on (`settings::SHARED_KEYS`).
const SIGN_INS: [&str; 1] = ["ANTHROPIC_AUTH_TOKEN"];

/// The harness would not take the model its agent is set to. What it said itself is the cause.
#[derive(Debug)]
pub struct NoModel(pub String);

impl std::fmt::Display for NoModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the harness would not use model `{}`", self.0)
    }
}

/// What a harness is started with, as `keys::decide` settled it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Given {
    /// API keys kept on this machine, by the names the harness reads them from: added to its environment.
    pub keys: Vec<(String, String)>,
    /// It has no key: it runs on what it is signed in to itself on this machine.
    pub plan: bool,
    /// Variables of the runner's that were lent to it, and give way to its owner's own key: the harness gets none of them.
    pub lent: Vec<String>,
    /// It is started on a runner shared with the org (`keys::decide_shared`): it is handed nothing that stands for
    /// one person's sign-in (`SIGN_INS`), whatever the runner's environment holds.
    pub shared: bool,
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

/// The program a command line's first word names. On Windows a name with no ending is looked for as its own prompt
/// looks: in each folder of `PATH`, with each ending of `PATHEXT` that a program can have. `npx` there is `npx.cmd`,
/// which is not found by the bare name. Anywhere else, and for a word that says where it is or already ends as a
/// program does, it is the word itself.
pub fn program(word: &str) -> std::ffi::OsString {
    if cfg!(windows) {
        let folders = std::env::var_os("PATH").unwrap_or_default();
        let endings = std::env::var("PATHEXT").unwrap_or_else(|_| STARTED.join(";"));
        if let Some(found) = find(word, std::env::split_paths(&folders), &endings) {
            return found.into();
        }
    }
    word.into()
}

/// The endings of what Windows can start as a program. `PATHEXT` names others too (`.JS`, `.VBS`, `.PY`), which a
/// prompt hands to whatever opens them, and which cannot be started.
const STARTED: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];

/// The first file named `word` with one of these endings (`.EXE;.CMD`) in one of these folders, folder by folder.
/// Only an ending a program can have is tried, and only a folder named in full: one named from wherever the runner
/// happens to be would be looked for here and then run from the agent's folder. None for a word that says where it
/// is, or that already ends as a program does; `python3.12` does not, and is looked for.
fn find(word: &str, folders: impl Iterator<Item = std::path::PathBuf>, endings: &str) -> Option<std::path::PathBuf> {
    let started = |ending: &str| STARTED.iter().any(|s| s.eq_ignore_ascii_case(ending));
    let ends = Path::new(word).extension().is_some_and(|e| started(&format!(".{}", e.to_string_lossy())));
    if word.contains(['/', '\\']) || ends {
        return None;
    }
    for folder in folders.filter(|f| f.is_absolute()) {
        for ending in endings.split(';').filter(|e| started(e)) {
            let file = folder.join(format!("{word}{ending}"));
            if file.is_file() {
                return Some(file);
            }
        }
    }
    None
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

    #[test]
    fn a_program_named_without_its_ending_is_found_as_windows_finds_it() {
        let dir = std::env::temp_dir().join(format!("harbor-program-{}", std::process::id()));
        let (first, second) = (dir.join("first"), dir.join("second"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        for file in ["npx.cmd", "node.cmd", "node.exe", "python3.12.exe"] {
            std::fs::write(second.join(file), "").unwrap();
        }
        // Something a prompt would open and nothing can start, in a folder that comes first.
        std::fs::write(first.join("npx.js"), "").unwrap();
        let folders = || ["relative".into(), first.clone(), second.clone()].into_iter();
        let find = |word: &str| find(word, folders(), ".JS;.exe;.cmd");
        assert_eq!(find("npx"), Some(second.join("npx.cmd")), "past what cannot be started");
        assert_eq!(find("node"), Some(second.join("node.exe")), "the endings are tried in their order");
        assert_eq!(find("python3.12"), Some(second.join("python3.12.exe")), "a dot is not always an ending");
        assert_eq!(find("absent"), None);
        assert_eq!(find("npx.cmd"), None, "a word with its ending is left as it is");
        assert_eq!(find("./npx"), None, "and so is one that says where it is");
        // A folder not named in full is passed over, even where the file is there from here.
        let here = std::env::current_dir().unwrap();
        let from_here = second.strip_prefix(&here).ok().map(std::path::Path::to_path_buf);
        let relative = from_here.unwrap_or_else(|| "relative".into());
        assert_eq!(super::find("npx", [relative].into_iter(), ".cmd"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A key kept on the machine reaches the harness in its environment, under the name the harness reads.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_harness_is_started_with_the_keys_it_is_given() {
        let cmd = ["/bin/sh", "-c", "echo \"$HARBOR_TEST_KEPT_KEY\""].map(str::to_owned);
        let given = Given {
            keys: vec![("HARBOR_TEST_KEPT_KEY".into(), "sk-kept".into())],
            plan: false,
            shared: false,
            ..Default::default()
        };
        let mut with = Harness::spawn(&cmd, &std::env::temp_dir(), &given).unwrap();
        assert_eq!(with.lines.next_line().await.unwrap().as_deref(), Some("sk-kept"));
        let mut without = Harness::spawn(&cmd, &std::env::temp_dir(), &Given::default()).unwrap();
        assert_eq!(without.lines.next_line().await.unwrap().as_deref(), Some(""));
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

    #[rstest]
    #[case::the_agents_own(json!({"mode": "form", "toolCallId": "toolu_1"}), true)]
    #[case::a_tool_servers(json!({"mode": "form"}), false)]
    #[case::claude_codes_own(json!({"mode": "form", "toolCallId": "confirm_1"}), false)]
    #[case::a_link(json!({"mode": "url", "toolCallId": "toolu_1"}), false)]
    fn only_what_an_agent_asks_its_person_is_passed_on(#[case] asked: Value, #[case] passed: bool) {
        assert_eq!(clarifying(&asked), passed);
    }
}
