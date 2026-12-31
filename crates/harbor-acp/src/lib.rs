//! `harbor acp`: Harbor as an agent in any editor that speaks the Agent Client Protocol (Zed, JetBrains, ...). It is part
//! of `harbor`, and also a program of its own, `harbor-acp`, which takes the settings that `settings` lists.
//!
//! The editor starts this program and talks ACP to it on stdin and stdout, as it would to any harness. This program
//! is a switchboard client signed in as a person. A prompt becomes a message to a Harbor agent, and that agent's turn,
//! wherever its runner is, comes back as ACP updates:
//!
//!   session/prompt            POST /v1/messages, addressed to the agent, which opens a task
//!   step events               session/update tool_call, tool_call_update, plan
//!   delta frames              session/update agent_message_chunk
//!   the reply closing the task   the end of the turn (stopReason end_turn), or an error when the reply is `failed`
//!   session/cancel            POST /v1/tasks/{id}/stop; the turn ends when the stopped reply arrives (cancelled)
//!
//! A chat is with one agent. Started with --agent, every chat is with that agent. Without it a chat has no agent until
//! one is picked, which can be done until the chat's first prompt; none is picked for it. An agent has one conversation, kept by its runner, so a new chat with the same agent carries on where the last one stopped.
//!
//! A turn waits on the agent's runner. When that runner is not connected as the prompt is sent, the editor is shown a
//! waiting step that says so, which completes when the turn begins.
//!
//! Who is in the org is kept up to date from the stream's `actor.changed` events, and a session holds its agent by
//! id, so an agent that is renamed mid-session is still the one prompts go to.
//!
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long after a cancel the editor is kept waiting for the agent's stopped reply. The request to stop is stored
/// either way, so a runner that is away still honours it when it returns.
const CANCEL_WAIT: Duration = Duration::from_secs(10);

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use harbor_sdk::{Client, Error};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, watch};

/// Write one JSON-RPC message. Stdout carries nothing else; anything for a person to read goes to stderr.
fn say(v: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn update(session: &str, update: Value) {
    say(json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": update}}));
}

fn text_chunk(session: &str, text: &str) {
    update(session, json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}));
}

#[derive(Debug, PartialEq)]
pub struct Settings {
    pub url: String,
    pub token: String,
    /// The agent every chat is with, by its id or its handle.
    pub agent: Option<String>,
    /// The file the token was read from, if it is one to read it from again when it is refused.
    pub saved: Option<PathBuf>,
    /// What to do about a refused token, said after the switchboard's reason for refusing it.
    pub renew: String,
    /// The same, for when the switchboard waits on the issuer's word for whoever holds the token. Empty to say nothing.
    pub prove: String,
}

/// The settings of `harbor-acp`, from flags, then the environment, then the file `harbor init` saves, `.harbor.json` in
/// the working directory:
///
///   --url    HARBOR_URL     the switchboard, e.g. http://127.0.0.1:4600
///            HARBOR_TOKEN   a person's token. Never a flag: a command line is shown to everyone on the machine.
///   --agent  HARBOR_AGENT   the id or handle of the agent every chat is with. Without it each chat picks its agent
///                           before its first prompt.
///   --config HARBOR_CONFIG  where that file is, for an editor that starts this somewhere else. It keeps the token
///                           out of the editor's settings.
///
/// A token read from the file is read from it again when the switchboard refuses it, so `harbor rotate` needs no
/// restart here. A token given in the variable has nowhere to be read again from.
pub fn settings(args: &[String]) -> Result<Settings> {
    settings_from(args, |name| std::env::var(name).ok(), |path| std::fs::read_to_string(path).ok())
}

/// Each setting from its flag in `args`, else from the environment as `env` reads it (an empty variable is unset),
/// else from the saved file, which `read` gives the text of.
fn settings_from(
    args: &[String],
    env: impl Fn(&str) -> Option<String>,
    read: impl Fn(&str) -> Option<String>,
) -> Result<Settings> {
    let flag = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1).cloned());
    let env = |name: &str| env(name).filter(|v| !v.is_empty());
    let config = flag("--config").or(env("HARBOR_CONFIG")).unwrap_or(".harbor.json".into());
    let saved: Value = read(&config).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    let pick = |name: &str, var: &str, key: &str| flag(name).or(env(var)).or(saved[key].as_str().map(str::to_owned));
    let url = pick("--url", "HARBOR_URL", "url")
        .context("no switchboard address: set HARBOR_URL or pass --url")?
        .trim_end_matches('/')
        .to_owned();
    let (token, saved_in) = match env("HARBOR_TOKEN") {
        Some(given) => (given, None),
        None => (
            saved["person_token"].as_str().context("no token: set HARBOR_TOKEN to a person's token")?.to_owned(),
            Some(PathBuf::from(&config)),
        ),
    };
    let renew = match &saved_in {
        Some(file) => format!(
            "Save a new one as person_token in {}, as `harbor rotate` does while the old one still works, and send the prompt again.",
            file.display()
        ),
        None => "Give harbor-acp a new one and start it again.".to_owned(),
    };
    Ok(Settings {
        url,
        token,
        agent: pick("--agent", "HARBOR_AGENT", "agent"),
        saved: saved_in,
        renew,
        prove: String::new(),
    })
}

/// The connection to the switchboard: the API, and the org's stream arriving on `events`. An `Err` there is the
/// switchboard's reason for refusing the token, when there was no new one to carry on with.
struct Harbor {
    api: Client,
    events: mpsc::UnboundedReceiver<Result<Value, String>>,
    /// Everyone in the org, sorted by handle. The task that follows the stream keeps it current.
    actors: Arc<Mutex<Vec<Actor>>>,
}

/// Someone in the org, as the directory and `actor.changed` events give them.
#[derive(Clone)]
struct Actor {
    id: String,
    handle: String,
    name: String,
    agent: bool,
    /// The runner that hosts an agent.
    runner: Option<String>,
}

impl Actor {
    fn read(a: &Value) -> Option<Self> {
        Some(Self {
            id: a["id"].as_str()?.to_owned(),
            handle: a["handle"].as_str()?.to_owned(),
            name: a["name"].as_str()?.to_owned(),
            agent: a["kind"] == "agent",
            runner: a["runner"].as_str().map(str::to_owned),
        })
    }
}

impl Harbor {
    async fn connect(s: &Settings) -> Result<Self> {
        let (tx, events) = mpsc::unbounded_channel();
        let h = Self {
            api: Client::new(&s.url, &s.token, s.saved.clone().map(|file| (file, "person_token"))),
            events,
            actors: Arc::default(),
        };
        let me = h.api.get("/v1/me").await.context("could not sign in to the switchboard")?;
        if me["person"].is_null() {
            bail!("that token is not a person's; an editor talks to agents as a person");
        }
        // The stream is open before the directory is read and before the first message is posted, so no change to
        // who is here and nothing about a turn can be missed.
        let (ready_tx, mut ready) = watch::channel(false);
        tokio::spawn(follow(h.api.clone(), tx, ready_tx, h.actors.clone()));
        tokio::time::timeout(Duration::from_secs(10), ready.wait_for(|r| *r))
            .await
            .context("the switchboard's stream did not open")??;
        for a in h.api.get("/v1/directory").await?["actors"].as_array().into_iter().flatten().filter_map(Actor::read) {
            note(&h.actors, a);
        }
        Ok(h)
    }

    fn agents(&self) -> Vec<Actor> {
        self.actors.lock().unwrap().iter().filter(|a| a.agent).cloned().collect()
    }

    /// Whoever has this id, or else this handle now.
    fn find(&self, id_or_handle: &str) -> Option<Actor> {
        let actors = self.actors.lock().unwrap();
        let by = |is: fn(&Actor) -> &str| actors.iter().find(|a| is(a) == id_or_handle);
        by(|a| &a.id).or_else(|| by(|a| &a.handle)).cloned()
    }

    /// The "agent" option an editor shows as a picker. Its values are ids; the handles are what is shown. A chat
    /// `fixed` on its agent offers no other. One with no agent yet shows `NO_AGENT`, which cannot be prompted.
    fn options(&self, s: &Session) -> Value {
        let current = s.agent.as_deref().unwrap_or(NO_AGENT);
        let none = s
            .agent
            .is_none()
            .then(|| json!({"value": NO_AGENT, "name": "Pick an agent", "description": "This chat has no agent yet"}));
        let agents = self.agents();
        let agents = agents
            .iter()
            .filter(|a| !s.fixed || a.id == current)
            .map(|a| json!({"value": a.id, "name": format!("@{}", a.handle), "description": a.name}));
        json!([{"id": "agent", "name": "Agent", "description": "The Harbor agent this chat is with", "type": "select", "currentValue": current, "options": none.into_iter().chain(agents).collect::<Vec<_>>()}])
    }

    /// Why a turn for this agent will not begin yet, when its runner is not connected: said to the one waiting.
    /// `None` when the runner is here, and when the switchboard cannot say.
    async fn away(&self, agent: &str) -> Option<String> {
        let agent = self.find(agent)?;
        let runners = self.api.get("/v1/runners").await.ok()?;
        let r = runners["runners"].as_array()?.iter().find(|r| r["id"].as_str() == agent.runner.as_deref())?;
        let seen = r["last_seen_at"]
            .as_str()
            .map_or("which has never connected".to_owned(), |at| format!("last connected at {at}"));
        (r["here"] == false).then(|| {
            format!(
                "Waiting for @{}'s runner `{}`, {seen}. Your message is kept, and answered when the runner returns.",
                agent.handle,
                r["name"].as_str().unwrap_or_default()
            )
        })
    }
}

/// Put an actor, new or changed, in the list.
fn note(actors: &Mutex<Vec<Actor>>, a: Actor) {
    let mut actors = actors.lock().unwrap();
    actors.retain(|x| x.id != a.id);
    actors.push(a);
    actors.sort_by(|a, b| a.handle.cmp(&b.handle));
}

/// How long before the stream is tried again when the switchboard is waiting on the issuer's word for this person.
/// Their token is good, and the Harbor app gives that word on its own.
const WAITING: Duration = Duration::from_secs(5);

/// Hold the org's stream open and pass every frame on, noting who joins the org or changes. A dropped connection
/// resumes after the last seq seen, so stored events are never missed; only deltas in the gap are, and the reply
/// carries the full text anyway.
///
/// A refused token is looked for again in the file it came from. With a new one there, the stream carries on from
/// where it was. With none, whoever is waiting on `tx` is told, and only the file is watched until it has one: the
/// switchboard is not asked again with a token it has refused.
async fn follow(
    api: Client,
    tx: mpsc::UnboundedSender<Result<Value, String>>,
    ready: watch::Sender<bool>,
    actors: Arc<Mutex<Vec<Actor>>>,
) {
    let mut last: Option<i64> = None;
    loop {
        let token = api.token();
        let mut refused = None;
        // How long before the stream is tried again.
        let mut pause = Duration::from_secs(1);
        match api.stream(last).await {
            Ok(mut ws) => {
                while let Some(Ok(frame)) = ws.next().await {
                    match harbor_sdk::refused(&frame) {
                        Some(Error::Refused(why)) => {
                            refused = Some(why);
                            break;
                        }
                        Some(Error::Waiting(_)) => {
                            pause = WAITING;
                            break;
                        }
                        _ => {}
                    }
                    let Ok(e) = serde_json::from_str::<Value>(frame.to_text().unwrap_or_default()) else { continue };
                    if e["kind"] == "hello" {
                        last = last.or(e["seq"].as_i64());
                        let _ = ready.send(true);
                        continue;
                    }
                    if let Some(seq) = e["seq"].as_i64().filter(|s| *s > 0) {
                        last = Some(seq);
                    }
                    if e["kind"] == "actor.changed" {
                        if let Some(a) = Actor::read(&e["body"]) {
                            note(&actors, a);
                        }
                        continue;
                    }
                    if tx.send(Ok(e)).is_err() {
                        return;
                    }
                }
            }
            Err(Error::Refused(why)) => refused = Some(why),
            Err(Error::Waiting(_)) => pause = WAITING,
            Err(_) => {}
        }
        let Some(why) = refused else {
            tokio::time::sleep(pause).await;
            continue;
        };
        if api.renew(&token) {
            continue;
        }
        if tx.send(Err(why)).is_err() || !api.can_renew() {
            return;
        }
        while !api.renew(&token) {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if tx.is_closed() {
                return;
            }
        }
    }
}

/// The picker's value in a chat that has no agent yet.
const NO_AGENT: &str = "none";
/// The id of the step that tells the editor a turn is waiting for its runner.
const WAIT_STEP: &str = "harbor-waiting-for-runner";

struct Session {
    /// The id of the agent prompts go to. `None` until one is picked, in a chat that was not started with one.
    agent: Option<String>,
    /// The agent can no longer be changed: it was named with --agent, or the chat has had a prompt.
    fixed: bool,
    prompts: u64,
}

/// An ACP prompt is a list of content blocks. Text is taken as is, an embedded file as its text under its address,
/// and a link as its address. The agent works on its runner's machine, so a link to a local file is only a name to it.
fn prompt_text(blocks: &Value) -> String {
    let mut parts = Vec::new();
    for b in blocks.as_array().into_iter().flatten() {
        match b["type"].as_str() {
            Some("text") => parts.push(b["text"].as_str().unwrap_or_default().to_owned()),
            Some("resource") => parts.push(format!(
                "[{}]\n{}",
                b["resource"]["uri"].as_str().unwrap_or("attached"),
                b["resource"]["text"].as_str().unwrap_or("(not text)")
            )),
            Some("resource_link") => parts.push(format!("[{}]", b["uri"].as_str().unwrap_or_default())),
            _ => {}
        }
    }
    parts.join("\n\n")
}

/// A stored step, as the runner posted it, back into the ACP update it came from.
fn step_update(step: &Value) -> Option<Value> {
    let mut u = match step["type"].as_str()? {
        "tool_call" => {
            json!({"sessionUpdate": "tool_call", "toolCallId": step["id"], "title": step["title"], "kind": step["kind"], "status": step["status"]})
        }
        "tool_call_update" => {
            json!({"sessionUpdate": "tool_call_update", "toolCallId": step["id"], "status": step["status"]})
        }
        "plan" => json!({"sessionUpdate": "plan", "entries": step["entries"]}),
        _ => return None,
    };
    u.as_object_mut()?.retain(|_, v| !v.is_null());
    Some(u)
}

/// One turn: post the message, then pass the agent's turn to the editor until its reply arrives. Returns the stop
/// reason. `lines` is the editor's side: a cancel asks the agent to stop, and anything else is kept for after the turn.
async fn prompt(
    h: &mut Harbor,
    lines: &mut mpsc::UnboundedReceiver<Value>,
    waiting: &mut VecDeque<Value>,
    id: &str,
    s: &mut Session,
    blocks: &Value,
) -> Result<&'static str> {
    let text = prompt_text(blocks);
    let agent = s.agent.clone().context(if h.agents().is_empty() {
        "this space has no agents yet"
    } else {
        "this chat has no agent yet: pick one with the Agent option, then send the prompt again"
    })?;
    // Frames from before this prompt belong to nobody now.
    while h.events.try_recv().is_ok() {}
    s.prompts += 1;
    // From its first prompt a chat is with this agent and no other, and the editor's picker is told so.
    if !s.fixed {
        s.fixed = true;
        update(id, json!({"sessionUpdate": "config_option_update", "configOptions": h.options(s)}));
    }
    let sent = h
        .api
        .post("/v1/messages", &json!({"to": [agent], "text": text, "idempotency_key": format!("{id}-{}", s.prompts)}))
        .await?;
    let task =
        sent["body"]["opens"][0]["task"].as_str().context("the switchboard opened no task for the prompt")?.to_owned();
    // Asked after the post, so a runner that leaves in between is not missed. The step completes when the turn shows
    // any sign of life.
    let mut waiting_for_runner = false;
    if let Some(why) = h.away(&agent).await {
        waiting_for_runner = true;
        update(
            id,
            json!({"sessionUpdate": "tool_call", "toolCallId": WAIT_STEP, "title": why, "kind": "other", "status": "in_progress"}),
        );
    }

    let mut typed = String::new();
    // Set once the editor has cancelled: when to stop waiting for the agent's stopped reply.
    let mut give_up: Option<tokio::time::Instant> = None;
    loop {
        tokio::select! {
            line = lines.recv() => match line {
                // The editor went away.
                None => return Ok("cancelled"),
                // Ask the agent to stop, and keep passing its turn on until the reply that closes the task. A 409
                // here means the task closed first, and that reply is already on its way.
                Some(m) if m["method"] == "session/cancel" && m["params"]["sessionId"] == id => {
                    if give_up.is_none() {
                        let _ = h.api.post(&format!("/v1/tasks/{task}/stop"), &json!({})).await;
                        give_up = Some(tokio::time::Instant::now() + CANCEL_WAIT);
                    }
                }
                Some(m) => waiting.push_back(m),
            },
            _ = tokio::time::sleep_until(give_up.unwrap_or_else(tokio::time::Instant::now)), if give_up.is_some() => return Ok("cancelled"),
            e = h.events.recv() => {
                // The token was refused with the turn under way. What the agent goes on to write is kept in the conversation.
                let e = e.context("the switchboard's stream ended")?.map_err(Error::Refused)?;
                if e["task"] != task.as_str() {
                    continue;
                }
                if std::mem::take(&mut waiting_for_runner) {
                    update(id, json!({"sessionUpdate": "tool_call_update", "toolCallId": WAIT_STEP, "status": "completed"}));
                }
                match e["kind"].as_str() {
                    Some("step") => {
                        if let Some(u) = step_update(&e["body"]) {
                            update(id, u);
                        }
                    }
                    Some("delta") => {
                        let t = e["body"]["text"].as_str().unwrap_or_default();
                        typed.push_str(t);
                        text_chunk(id, t);
                    }
                    // The reply. Deltas are best effort, so send whatever part of it the editor has not been shown.
                    Some("message") if e["body"]["closes"] == task.as_str() => {
                        let full = e["body"]["text"].as_str().unwrap_or_default();
                        // The agent did not answer: the text is what went wrong, and the editor shows it as an error.
                        if e["body"]["failed"] == true {
                            bail!("{full}");
                        }
                        match full.strip_prefix(typed.as_str()) {
                            Some(rest) if !rest.is_empty() => text_chunk(id, rest),
                            Some(_) => {}
                            None => text_chunk(id, &format!("\n\n{full}")),
                        }
                        return Ok(if give_up.is_some() { "cancelled" } else { "end_turn" });
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Talk to the editor until it goes. The settings are read when a chat opens and there is no connection yet, so missing
/// ones are an error there, where the editor shows it, and not a program that will not start.
pub async fn serve(settings: impl Fn() -> Result<Settings>) -> Result<()> {
    // Two runs of this program never share a session id, or the switchboard would take a prompt from the second for
    // one it already has from the first.
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let (line_tx, mut lines) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        let mut stdin = BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = stdin.next_line().await {
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && line_tx.send(v).is_err()
            {
                break;
            }
        }
    });

    let mut harbor: Option<Harbor> = None;
    // The agent every chat is with, if there is one, and what to do about a refused token.
    let (mut fixed, mut renew, mut prove) = (None, String::new(), String::new());
    let mut sessions: HashMap<String, Session> = HashMap::new();
    let mut waiting = VecDeque::new();
    loop {
        let msg = match waiting.pop_front() {
            Some(m) => m,
            None => match lines.recv().await {
                Some(m) => m,
                None => return Ok(()),
            },
        };
        // Notifications and answers need no reply. A cancel with no turn running has nothing to stop.
        let (Some(method), Some(id)) = (msg["method"].as_str(), msg.get("id").filter(|i| !i.is_null())) else {
            continue;
        };
        let params = &msg["params"];
        if !["initialize", "session/new", "session/set_config_option", "session/prompt"].contains(&method) {
            say(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("{method} is not offered by harbor-acp")}}),
            );
            continue;
        }
        let result: Result<Value> = async {
            match method {
                "initialize" => Ok(json!({
                    "protocolVersion": 1,
                    "agentInfo": {"name": "harbor-acp", "title": "Harbor", "version": env!("CARGO_PKG_VERSION")},
                    "agentCapabilities": {"loadSession": false, "promptCapabilities": {"image": false, "audio": false, "embeddedContext": true}},
                    "authMethods": [],
                })),
                "session/new" => {
                    if harbor.is_none() {
                        let settings = settings()?;
                        renew.clone_from(&settings.renew);
                        prove.clone_from(&settings.prove);
                        harbor = Some(Harbor::connect(&settings).await?);
                        fixed = settings.agent;
                    }
                    let h = harbor.as_ref().unwrap();
                    let agent = match &fixed {
                        Some(a) => Some(h.find(a).filter(|x| x.agent).with_context(|| format!("no agent here is called {a}"))?.id),
                        None => None,
                    };
                    let session = format!("harbor-{}-{started}-{}", std::process::id(), sessions.len() + 1);
                    let s = Session { fixed: agent.is_some(), agent, prompts: 0 };
                    let options = h.options(&s);
                    sessions.insert(session.clone(), s);
                    Ok(json!({"sessionId": session, "configOptions": options}))
                }
                "session/set_config_option" => {
                    let h = harbor.as_ref().context("no session yet")?;
                    let s = sessions.get_mut(params["sessionId"].as_str().unwrap_or_default()).context("no such session")?;
                    let value = params["value"].as_str().unwrap_or_default();
                    let Some(agent) = h.find(value).filter(|a| a.agent && params["configId"] == "agent") else { bail!("the only option is `agent`, set to one of this space's agents") };
                    if let Some(with) = s.agent.as_ref().filter(|with| s.fixed && **with != agent.id) {
                        let with = h.find(with).map_or_else(|| with.clone(), |a| a.handle);
                        bail!("this chat is with @{with}; open a new chat to talk to @{}", agent.handle);
                    }
                    s.agent = Some(agent.id);
                    Ok(json!({"configOptions": h.options(s)}))
                }
                "session/prompt" => {
                    let sid = params["sessionId"].as_str().unwrap_or_default().to_owned();
                    let h = harbor.as_mut().context("no session yet")?;
                    let s = sessions.get_mut(&sid).context("no such session")?;
                    let stop = prompt(h, &mut lines, &mut waiting, &sid, s, &params["prompt"]).await?;
                    Ok(json!({"stopReason": stop}))
                }
                _ => unreachable!(),
            }
        }
        .await;
        match result {
            Ok(r) => say(json!({"jsonrpc": "2.0", "id": id, "result": r})),
            Err(e) => {
                let advice = match e.downcast_ref() {
                    Some(Error::Refused(_)) => &renew,
                    Some(Error::Waiting(_)) => &prove,
                    _ => "",
                };
                let advice = if advice.is_empty() { String::new() } else { format!(". {advice}") };
                say(
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": format!("{e:#}{advice}")}}),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    const SAVED: &str =
        r#"{"url": "http://saved", "person_token": "t-saved", "runner_token": "t-runner", "agent": "owl"}"#;

    /// Settings from this command line and these variables, with `SAVED` at `.harbor.json` and `{}` everywhere else.
    fn from(line: &str, vars: &[(&str, &str)]) -> Result<Settings> {
        let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        let env = |name: &str| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string());
        settings_from(&args, env, |path| Some(if path == ".harbor.json" { SAVED } else { "{}" }.to_owned()))
    }

    /// `saved` is whether the token is the file's.
    fn want(url: &str, token: &str, agent: Option<&str>, saved: bool) -> Settings {
        Settings {
            url: url.into(),
            token: token.into(),
            agent: agent.map(str::to_owned),
            saved: saved.then(|| ".harbor.json".into()),
            renew: String::new(),
            prove: String::new(),
        }
    }

    #[rstest]
    #[case::the_file_alone("", &[], want("http://saved", "t-saved", Some("owl"), true))]
    #[case::the_environment_over_the_file("", &[("HARBOR_URL", "http://env"), ("HARBOR_AGENT", "fox")], want("http://env", "t-saved", Some("fox"), true))]
    #[case::flags_over_the_environment("--url http://flag --agent fox", &[("HARBOR_URL", "http://env"), ("HARBOR_AGENT", "gem")], want("http://flag", "t-saved", Some("fox"), true))]
    #[case::a_token_is_never_a_flag("--token t-flag", &[], want("http://saved", "t-saved", Some("owl"), true))]
    #[case::a_token_from_the_environment_is_not_the_files("", &[("HARBOR_TOKEN", "t-env")], want("http://saved", "t-env", Some("owl"), false))]
    #[case::an_empty_variable_is_unset("", &[("HARBOR_TOKEN", "")], want("http://saved", "t-saved", Some("owl"), true))]
    #[case::a_trailing_slash_is_dropped("--url http://flag//", &[], want("http://flag", "t-saved", Some("owl"), true))]
    fn each_setting_comes_from_a_flag_then_the_environment_then_the_file(
        #[case] line: &str,
        #[case] vars: &[(&str, &str)],
        #[case] want: Settings,
    ) {
        assert_eq!(Settings { renew: String::new(), ..from(line, vars).unwrap() }, want);
    }

    #[rstest]
    #[case::the_flag("--config elsewhere.json", &[("HARBOR_CONFIG", ".harbor.json")])]
    #[case::the_variable("", &[("HARBOR_CONFIG", "elsewhere.json")])]
    fn another_file_is_read_instead_when_named(#[case] line: &str, #[case] vars: &[(&str, &str)]) {
        let e = from(line, vars).unwrap_err().to_string();
        assert!(e.contains("no switchboard address"), "the file named is read, not .harbor.json: {e}");
    }

    #[rstest]
    #[case::no_url("--config none", &[("HARBOR_TOKEN", "t")], "no switchboard address: set HARBOR_URL or pass --url")]
    #[case::no_token("--config none --url http://flag", &[], "no token: set HARBOR_TOKEN to a person's token")]
    fn a_missing_url_or_token_says_how_to_give_it(
        #[case] line: &str,
        #[case] vars: &[(&str, &str)],
        #[case] want: &str,
    ) {
        assert_eq!(from(line, vars).unwrap_err().to_string(), want);
    }

    #[test]
    fn a_saved_file_that_is_not_json_is_as_good_as_none() {
        let e = settings_from(&[], |_| None, |_| Some("url = oops".into())).unwrap_err().to_string();
        assert!(e.contains("no switchboard address"), "{e}");
    }

    /// The runner's token sits in the same file, and is never taken for the person's.
    #[test]
    fn a_runners_token_in_the_file_is_not_used() {
        let e = settings_from(&[], |_| None, |_| Some(r#"{"url": "http://saved", "runner_token": "t-runner"}"#.into()))
            .unwrap_err()
            .to_string();
        assert!(e.contains("no token"), "{e}");
    }

    #[test]
    fn a_prompt_is_its_text_files_and_links_with_anything_else_left_out() {
        let blocks = json!([
            {"type": "text", "text": "look at these"},
            {"type": "resource", "resource": {"uri": "file:///a.rs", "text": "fn main() {}"}},
            {"type": "image", "data": "...", "mimeType": "image/png"},
            {"type": "resource", "resource": {"uri": "file:///b.png", "blob": "..."}},
            {"type": "resource_link", "uri": "file:///c.md", "name": "c.md"},
        ]);
        assert_eq!(
            prompt_text(&blocks),
            "look at these\n\n[file:///a.rs]\nfn main() {}\n\n[file:///b.png]\n(not text)\n\n[file:///c.md]"
        );
    }

    #[rstest]
    #[case::a_tool_call(json!({"type": "tool_call", "id": "c1", "title": "Read", "kind": "read", "status": "pending"}), Some(json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Read", "kind": "read", "status": "pending"})))]
    #[case::fields_it_lacks_are_left_out(json!({"type": "tool_call", "id": "c1", "title": "Read"}), Some(json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Read"})))]
    #[case::a_tool_call_update(json!({"type": "tool_call_update", "id": "c1", "status": "failed"}), Some(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "failed"})))]
    #[case::a_plan(json!({"type": "plan", "entries": []}), Some(json!({"sessionUpdate": "plan", "entries": []})))]
    #[case::a_kind_of_step_acp_has_no_update_for(json!({"type": "thought", "text": "hmm"}), None)]
    fn a_stored_step_becomes_the_acp_update_it_came_from(#[case] step: Value, #[case] want: Option<Value>) {
        assert_eq!(step_update(&step), want);
    }
}
