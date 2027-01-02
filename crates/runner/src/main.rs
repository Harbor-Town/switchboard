//! The runner: the program on the machine where agents live. It keeps one WebSocket to the switchboard, and when a
//! message opens a task for one of the agents it hosts, it gives that agent's harness the turn and posts back what
//! the harness says. When someone asks for a task to stop, it cancels that turn, or drops it if it has not begun.
//!
//!   harbor runner run    [--config FILE] [--url U] [--harness NAME] [--model M] [--cwd DIR] [--unrestricted] [--no-tools]
//!                        [--no-keep-awake] [--parent-pipe] [--refused-is-done]
//!                        [--shell-env [--path-first FOLDER]]
//!   harbor runner config [--config FILE] [show [--json] | path | set KEY VALUE | agent ID FOLDER]
//!   harbor runner login  --url URL [--org SLUG] [--name NAME] [--shared] [--no-browser]
//!                        [--token-stdin | --code-stdin] [--config FILE]
//!   harbor runner logout [--config FILE]
//!   harbor runner key    [list [--json] | set NAME | remove NAME]
//!   harbor runner probe  <harness> [--model M] [--prompt TEXT] [--handshake-only] [--timeout SECS] [--trace] [--sandbox]
//!                        [--shared]
//!   harbor runner --version [--json]
//!
//! A runner goes by its settings file (`harbor_sdk::settings`): which switchboard, where its token is kept, how its
//! agents run, and what each may do. `harbor runner config` shows and edits it, and so does the Harbor app; a
//! running runner reads it again when it changes. The flags of `run` override the file for that run and are never
//! saved. Each agent works in a folder of its own, kept in the file by the agent's id; `--cwd` puts every agent in
//! one folder for that run instead.
//!
//! Without `--config`, a runner started with `--url`, with `HARBOR_RUNNER_TOKEN`, or in a folder with a `.harbor.json`
//! is the developer's: it has no settings file, saves nothing, and its agents work in the current folder.
//!
//! <harness> is mock, claude, codex, gemini, opencode, or any command line that speaks ACP on stdio. --model asks the
//! harness for one of the models it lists at session/new; without it the harness uses its own default. For `run`
//! these are what an agent gets when it asks for nothing itself: an agent can name its own harness, one of the five
//! known ones, and its own model.
//! The token is `HARBOR_RUNNER_TOKEN`, never a flag: a command line is shown to everyone on the machine. Without the
//! variable and --url, `run` reads `.harbor.json`, which `harbor init` writes. When the switchboard refuses the
//! token, because it was revoked or it expired, the runner reads the file again and signs in with the new one that
//! `harbor rotate` saved there. While the file holds nothing new it watches the file and calls no one. It warns at
//! sign-in when 14 days or fewer are left on its token.
//!
//! A harness runs on an API key: one in the runner's environment (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`,
//! `GEMINI_API_KEY`), or one kept on the machine with `harbor runner key set claude`, which reads it from standard input and
//! keeps it where the runner's token is. A harness with no key runs on what it is signed in to itself on the
//! machine, such as its owner's Claude plan (see `keys`).
//!
//! That is a runner of one person's, whose agents only they ask. One made shared with the org (`harbor runner login
//! --shared`, or chosen in the app as it is added) stays so. It is asked by everyone in the org, and starts a
//! harness on an API key alone: an agent whose harness has none says so and runs nothing, and so does one on
//! opencode, or on a command line of the owner's own until the owner says which key it runs on (`harbor runner config set
//! harness_key`). `probe --shared` tries a harness that way.
//!
//! A harness runs inside the machine's sandbox (see `sandbox`), where it writes only in its agent's folder and cannot
//! read the places keys are kept. `--unrestricted`, or `sandbox` off in the settings, runs it as the person who
//! started the runner. A machine with no sandbox runs no harness until that is chosen.
//!
//! Each harness runs in a process group of its own, and the whole group is stopped when its session ends and when
//! the runner does: on SIGTERM, SIGINT or SIGHUP, and with `--parent-pipe` when the program that started the runner
//! closes the runner's standard input or goes away. A turn cut short that way is closed as failed, so no one is left
//! waiting. Only one copy of a runner runs on a machine, and on a Mac the machine is kept awake while a task runs.
//!
//! A runner whose sign-in is refused for good ends with code 77, so that whoever keeps it up stops trying. launchd can
//! tell only a clean end from another, so for it `--refused-is-done` makes that one clean, and 143 the end of one that was
//! asked to stop.
//!
//! With `--shell-env` it first takes the variables of the person's login shell, for one that the system starts.
//!
//! A turn's reply closes its task, so the runner keeps trying to post it for ten minutes through a switchboard
//! that is busy or in trouble, for as long as it takes through one that is out of reach, and through a refused token while a new one may be saved. The reply carries a
//! `idempotency_key`, so however many times it is sent it is stored once.
//!
//! The runner learns who is in the org from the stream. An `actor.changed` event for an agent it hosts starts a
//! worker for a new agent, and makes a changed one begin its next turn in a new session.

/// A line of the runner's log, on standard error. Under systemd the journal gives each line its time; anywhere else,
/// such as the log the Windows task writes, the line begins with its own, in UTC, so that a line can be placed.
macro_rules! say {
    ($($arg:tt)*) => {
        $crate::log_line(format_args!($($arg)*))
    };
}

mod acp;
mod conf;
mod keys;
mod login;
mod memory;
mod outside;
mod procs;
mod sandbox;
mod signin;
mod tools;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use harbor_sdk::sealed::Lock;
use harbor_sdk::settings::{Approve, Settings};
use harbor_sdk::{Client, PROTOCOL, VERSION, read_saved};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use acp::{Harness, STARTS_IN, Update};
use conf::Conf;
use memory::{Memory, Note};
use outside::{Outside, Reach};

struct Args(Vec<String>);
impl Args {
    fn flag(&mut self, name: &str) -> bool {
        self.0.iter().position(|a| a == name).map(|i| self.0.remove(i)).is_some()
    }
    fn value(&mut self, name: &str) -> Option<String> {
        let i = self.0.iter().position(|a| a == name)?;
        self.0.remove(i);
        (i < self.0.len()).then(|| self.0.remove(i))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = Args(std::env::args().skip(1).collect());
    let json = args.flag("--json");
    if args.flag("--version") || args.0.first().is_some_and(|a| a == "version") {
        println!("{}", version(json));
        return Ok(());
    }
    if args.0.first().is_some_and(|a| a == "run") && args.flag("--shell-env") {
        return Err(as_from_a_shell(args.value("--path-first")).await);
    }
    // Started by a harness, in its sandbox, as a server of its tools.
    if let [what, port] = &args.0[..]
        && what == "outside"
    {
        return outside::pass_on(port.parse()?).await;
    }
    // Before anything is read or started: what the runner holds is not for the agents it runs.
    sandbox::close_to_others()?;
    let cwd = args.value("--cwd").map(PathBuf::from);
    let config = args.value("--config");
    match args.0.first().map(String::as_str) {
        Some("probe") => {
            let cwd = cwd.unwrap_or(std::env::current_dir()?);
            let model = args.value("--model");
            let prompt = args.value("--prompt").unwrap_or("Reply with exactly: harbor probe ok".into());
            let timeout = Duration::from_secs(args.value("--timeout").and_then(|s| s.parse().ok()).unwrap_or(120));
            let (handshake_only, trace, sandboxed) =
                (args.flag("--handshake-only"), args.flag("--trace"), args.flag("--sandbox"));
            // As a runner shared with the org would start it: on an API key or not at all.
            let stated = conf::load_or_new(&conf::file(config)).ok().and_then(|s| s.harness_key);
            let whose = keys::Shared { shared: args.flag("--shared"), stated: stated.as_deref() };
            let harness = args
                .0
                .get(1)
                .context("say which harness: mock, claude, codex, gemini, opencode, or a command line")?
                .clone();
            let ok = probe(&harness, whose, model, &cwd, &prompt, handshake_only, trace, sandboxed, timeout).await;
            if let Err(e) = &ok {
                println!("  FAILED     {e:#}");
            }
            std::process::exit(if ok.is_ok() { 0 } else { 1 });
        }
        Some("sign-in") => {
            let parent_pipe = args.flag("--parent-pipe");
            signin::command(&args.0[1..], json, parent_pipe).await
        }
        Some("login") => {
            let (url, org, name) = (args.value("--url"), args.value("--org"), args.value("--name"));
            // A runner for everyone in the org to ask, which starts its harnesses on API keys alone (`keys`).
            let shared = args.flag("--shared");
            // Said, since a flag this parser does not know is passed over, and the runner made would be closed.
            if args.flag("--open-to-org") {
                anyhow::bail!(
                    "--open-to-org is now --shared: a runner the whole space asks, which runs on API keys alone"
                );
            }
            let given = match (args.flag("--token-stdin"), args.flag("--code-stdin")) {
                (true, true) => anyhow::bail!("give a token or a code, not both"),
                (true, false) => login::Given::Token,
                (false, true) => login::Given::Code,
                (false, false) => login::Given::Nothing,
            };
            if given != login::Given::Nothing && (org.is_some() || name.is_some()) {
                anyhow::bail!(
                    "--org and --name are for signing in here: a token or a code is a runner's already, with its org and its name"
                );
            }
            if given != login::Given::Nothing && shared {
                anyhow::bail!(
                    "--shared is for signing in here: a token or a code is a runner's already, shared or not as it was made"
                );
            }
            let no_browser = args.flag("--no-browser");
            login::login(&conf::file(config), url, org, name, shared, given, no_browser).await
        }
        Some("logout") => login::logout(&conf::file(config)).await,
        Some("config") => conf::command(&conf::file(config), &args.0[1..], json),
        Some("key") => keys::command(&args.0[1..], json),
        Some("run") => {
            let parent_pipe = args.flag("--parent-pipe");
            let refused_is_done = args.flag("--refused-is-done");
            let (conf, api, renews) = start(&mut args, config, cwd, std::env::var("HARBOR_RUNNER_TOKEN").ok())?;
            let setup = Setup {
                renews,
                conf: Arc::new(conf),
                changed: Arc::default(),
                shared: Arc::default(),
                names: Arc::default(),
                answers: Arc::default(),
                owner: Arc::default(),
                takes_answers: Arc::default(),
                people: Arc::default(),
                running: Arc::default(),
            };
            let mut asked = false;
            let ended = tokio::select! {
                ended = run(api.clone(), setup.clone()) => ended,
                why = procs::quit(parent_pipe) => {
                    say!("runner: stopping, because {why}");
                    procs::end();
                    interrupt(&api, &setup).await;
                    asked = true;
                    Ok(())
                }
            };
            procs::end();
            // However it ended, no harness is left behind, and no copy of what one was let read.
            procs::stop_all();
            outside::put_all_away();
            if let Err(e) = &ended
                && refusal(e).is_some()
            {
                // Said apart from every other ending, so that whoever keeps this runner up (the app) stops trying.
                say!("runner: {e:#}");
                std::process::exit(if refused_is_done { 0 } else { REFUSED });
            }
            // A clean end says there that it was refused. Whoever ends this by hand has it started again, and launchd does
            // not do so with one it was told to stop.
            if asked && refused_is_done {
                std::process::exit(STOPPED);
            }
            ended
        }
        _ => bail!(
            "usage: harbor runner login --url <switchboard> | harbor runner run | harbor runner config | harbor runner key | harbor runner sign-in <harness> | harbor runner logout | harbor runner probe <harness> | harbor runner --version"
        ),
    }
}

/// Start this same runner over with the variables of the person's login shell, for one the system starts, which has
/// next to none. They are read anew at each start, and so are written nowhere. `first` is a folder to look for programs
/// in before all others. It returns only if it could not be done.
#[cfg(unix)]
async fn as_from_a_shell(first: Option<String>) -> anyhow::Error {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::process::CommandExt;

    let (program, args) = match std::env::current_exe() {
        Ok(program) => (program, started_over(std::env::args().skip(1))),
        Err(e) => return e.into(),
    };
    // Nobody is waiting for it, and as a computer starts a shell may take long. What it does not say now is missed
    // until the runner is next started.
    let shell = harbor_sdk::shell::env(Duration::from_secs(60)).await;
    if shell.is_none() {
        say!("runner: your shell did not say its variables, so programs only it knows of are not found");
    }
    let mut env: std::collections::BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    for (name, value) in shell.into_iter().flatten() {
        // A token the person has in their shell is not this runner's.
        if !name.starts_with("HARBOR_") {
            env.insert(name.into(), value.into());
        }
    }
    // Where Harbor's own things are is for whoever set this runner up to say. It is said outright, as it may follow
    // from a variable that the shell has otherwise, and the sandbox would then hide another folder from agents.
    env.insert("HARBOR_HOME".into(), harbor_sdk::settings::dir().into());
    if let Some(first) = first {
        let mut path = OsString::from(first);
        if let Some(rest) = env.get(OsStr::new("PATH")) {
            path.push(":");
            path.push(rest);
        }
        env.insert("PATH".into(), path);
    }
    std::process::Command::new(program).args(args).env_clear().envs(env).exec().into()
}

#[cfg(not(unix))]
async fn as_from_a_shell(_: Option<String>) -> anyhow::Error {
    anyhow::anyhow!("--shell-env is for a Mac or Linux")
}

/// The same words without the two that had it start over.
#[cfg(unix)]
fn started_over(args: impl Iterator<Item = String>) -> Vec<String> {
    let mut args = Args(args.collect());
    args.flag("--shell-env");
    args.value("--path-first");
    args.0
}

/// The runner is stopping with turns under way. Each is closed as failed, so that whoever asked is not left waiting
/// on a runner that may not come back; there are a few seconds for it, and what is not closed now is closed when the
/// runner next starts.
async fn interrupt(api: &Client, setup: &Setup) {
    let running: Vec<(String, String)> = setup.running.lock().unwrap().drain().collect();
    let all = running.into_iter().map(|(task, agent)| async move {
        let reply = json!({"as": agent, "closes": task, "failed": true, "text": "My runner was stopped while I was working on this, so I did not finish. Ask me again when it is back."});
        let _ = close(api, reply, Duration::from_secs(3)).await;
    });
    let _ = tokio::time::timeout(Duration::from_secs(4), futures_util::future::join_all(all)).await;
}

/// What this build is: for a person, or as JSON for a program that starts it.
fn version(json: bool) -> String {
    if !json {
        return format!("runner {VERSION} (protocol {PROTOCOL})");
    }
    let store = if harbor_sdk::secret::has_keychain() { "keychain" } else { "file" };
    json!({"version": VERSION, "protocol": PROTOCOL, "harnesses": acp::HARNESSES.map(|(name, _)| name), "token_store": store, "sandbox": sandbox::kind().name(), "settings": harbor_sdk::settings::default_file()}).to_string()
}

/// This run's flags that override a setting, taken out of `args`.
fn overrides(args: &mut Args) -> Vec<(&'static str, String)> {
    // Tools are allowed unless a run says otherwise; the flag from when they were not is still taken.
    args.flag("--allow-tools");
    conf::FLAGS
        .iter()
        .filter_map(|(flag, key, value)| {
            Some((
                *key,
                match value {
                    Some(value) => args.flag(flag).then(|| (*value).to_owned())?,
                    None => args.value(flag)?,
                },
            ))
        })
        .collect()
}

/// What `run` goes by and the switchboard it signs in to: from the settings file, or for a developer's runner from
/// the flags, the variable and `.harbor.json`.
fn start(
    args: &mut Args,
    config: Option<String>,
    cwd: Option<PathBuf>,
    given: Option<String>,
) -> Result<(Conf, Client, bool)> {
    let dev = std::env::current_dir()?.join(".harbor.json");
    let saved = read_saved(&dev);
    let given = given.filter(|t| !t.is_empty());
    let developers = config.is_none() && (given.is_some() || args.0.iter().any(|a| a == "--url") || !saved.is_null());
    if developers {
        let (url, token, from_file) = sign_in(args, &saved, given)?;
        let settings = Settings { url: url.clone(), harness: "mock".into(), ..Settings::default() };
        let conf = Conf::new(None, settings, overrides(args), Some(cwd.unwrap_or(std::env::current_dir()?)))?;
        return Ok((conf, Client::new(&url, &token, from_file.then_some((dev, "runner_token"))), false));
    }
    let file = conf::file(config);
    let settings = match Settings::load(&file) {
        Ok(s) => s,
        // Handed its token and told where the switchboard is, as a container is, a runner needs no file to begin with.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && given.is_some() => Settings::default(),
        // The one break there was, before what a release leaves on a machine was promised to the next.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && file.with_extension("json").exists() => bail!(
            "this runner was signed in by a Harbor from before 0.3.0, whose settings this one does not read. Sign it in anew with `harbor runner login --url <switchboard>`, give its agents to the new one, and delete {}",
            file.with_extension("json").display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
            "there are no settings at {}: sign this runner in with `harbor runner login --url <switchboard>`",
            file.display()
        ),
        Err(e) => return Err(e.into()),
    };
    let mut over = overrides(args);
    if let Some(url) = std::env::var("HARBOR_URL")
        .ok()
        .filter(|u| !u.is_empty() && settings.url.is_empty() && !over.iter().any(|(key, _)| *key == "url"))
    {
        over.push(("url", url));
    }
    let conf = Conf::new(Some(file.clone()), settings, over, cwd)?;
    let now = conf.now()?;
    if now.url.is_empty() {
        bail!(
            "{} names no switchboard: `harbor runner config set url <address>`, or sign in with `harbor runner login`",
            file.display()
        );
    }
    // A token the runner keeps for itself is one it can replace when it is close to running out.
    let renews = given.is_none() && now.token.keeps();
    if renews && let Err(e) = login::ready(&now.token) {
        say!("runner: {e:#}. Its token stays where it is, beside its settings, when it is renewed.");
    }
    let token = match given {
        Some(token) => token,
        // Kept for one switchboard, and given back only for that one: see `harbor_sdk::secret`.
        None => now
            .token
            .load_for(&now.url)
            .with_context(|| format!("could not read the runner's token from {}", now.token))?
            .with_context(|| {
                format!("there is no token in {}: sign this runner in with `harbor runner login`", now.token)
            })?,
    };
    Ok((conf, Client::new(&now.url, &token, None), renews))
}

/// The switchboard, from its flag, and the runner's token, from `HARBOR_RUNNER_TOKEN` as `given` (an empty one is
/// unset): each or else from `.harbor.json`. Also whether the token
/// came from the file, so that the file is read again for a new one when this one is refused.
fn sign_in(args: &mut Args, saved: &Value, given: Option<String>) -> Result<(String, String, bool)> {
    let url =
        args.value("--url").or(saved["url"].as_str().map(str::to_owned)).context("no --url and no .harbor.json")?;
    let given = given.filter(|t| !t.is_empty());
    let from_file = given.is_none();
    let token = given
        .or(saved["runner_token"].as_str().map(str::to_owned))
        .context("no HARBOR_RUNNER_TOKEN and no .harbor.json")?;
    Ok((url, token, from_file))
}

/// What to tell whoever runs the runner about its token's expiry, as `/v1/me` gives it: the days left, with a part
/// of a day counted as one. Nothing while more than 14 are left.
fn expiring(me: &Value) -> Option<String> {
    let days = me["token"]["expires_in_days"].as_i64().filter(|d| *d <= 14)?;
    let when = match days {
        ..=1 => "within a day".to_owned(),
        d => format!("in {d} days"),
    };
    Some(format!("this runner's token expires {when}; run `harbor rotate` to move to a new one"))
}

/// Start a harness and check it end to end without a switchboard: the handshake, a session, one prompt.
#[allow(clippy::too_many_arguments)]
async fn probe(
    harness: &str,
    whose: keys::Shared<'_>,
    model: Option<String>,
    cwd: &Path,
    prompt: &str,
    handshake_only: bool,
    trace: bool,
    sandboxed: bool,
    timeout: Duration,
) -> Result<()> {
    let cmd = acp::command(harness);
    let given = keys::given(&cmd, whose)?;
    println!(
        "{harness}: {}{}",
        cmd.join(" "),
        if sandboxed { format!("  (in the {} sandbox)", sandbox::kind().name()) } else { String::new() }
    );
    let plan = given.plan;
    let asked = plan.then(|| cmd.clone());
    let cmd = if sandboxed { sandbox::wrap(&cmd, cwd, None, &[], plan)? } else { cmd };
    let t0 = Instant::now();
    let mut h = Harness::spawn(&cmd, cwd, &given)?;
    h.trace = trace;
    h.model = model.clone();
    let info = tokio::time::timeout(timeout, h.initialize()).await.context("initialize timed out")??;
    let methods: Vec<&str> =
        info["authMethods"].as_array().map(|a| a.iter().filter_map(|m| m["id"].as_str()).collect()).unwrap_or_default();
    println!(
        "  initialize {:>6} ms  protocol {}  agent {} {}  key methods {methods:?}",
        t0.elapsed().as_millis(),
        info["protocolVersion"],
        info["agentInfo"]["name"].as_str().unwrap_or("?"),
        info["agentInfo"]["version"].as_str().unwrap_or("")
    );
    if handshake_only {
        return Ok(());
    }
    let t1 = Instant::now();
    let (session, _) = tokio::time::timeout(timeout, h.open_session(cwd, None))
        .await
        .context("session/new timed out")?
        .map_err(|e| signed_out(e, asked.as_deref()))?;
    let auth = match &h.signed_in_with {
        Some(m) => format!("  (its key given with {m})"),
        None if plan => "  (no key: on what it is signed in to on this machine)".to_owned(),
        None => String::new(),
    };
    let model = model.map(|m| format!("  (model {m})")).unwrap_or_default();
    println!("  session    {:>6} ms  {session}{auth}{model}", t1.elapsed().as_millis());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let t2 = Instant::now();
    let stop = tokio::time::timeout(timeout, h.prompt(&session, prompt, &tx, std::future::pending()))
        .await
        .context("the prompt timed out")?
        .map_err(|e| signed_out(e, asked.as_deref()))?;
    drop(tx);
    let (mut text, mut chunks, mut steps) = (String::new(), 0, 0);
    while let Some(u) = rx.recv().await {
        match u {
            Update::Text(t) => {
                chunks += 1;
                text.push_str(&t);
            }
            Update::Step(_) => steps += 1,
        }
    }
    println!("  prompt     {:>6} ms  stop {stop}  {chunks} text chunks  {steps} steps", t2.elapsed().as_millis());
    println!("  reply      {:?}", text.trim());
    if text.trim().is_empty() {
        bail!("the harness finished without saying anything");
    }
    Ok(())
}

/// How often the settings file is looked at for a change: every two seconds, or the milliseconds in
/// HARBOR_SETTINGS_POLL_MS, which the tests shorten so as not to wait it out.
fn settings_poll() -> Duration {
    std::env::var("HARBOR_SETTINGS_POLL_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(Duration::from_secs(2), Duration::from_millis)
}

/// How long the runner keeps trying to post the reply that closes a task to a switchboard that answers with trouble: ten
/// minutes, or the milliseconds in HARBOR_CLOSE_FOR_MS, which the tests shorten.
fn close_for() -> Duration {
    std::env::var("HARBOR_CLOSE_FOR_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(Duration::from_secs(600), Duration::from_millis)
}

/// How long an agent's harness runs on with nothing to do: fifteen minutes, or the milliseconds in HARBOR_IDLE_MS, which the
/// tests shorten.
fn idle() -> Duration {
    std::env::var("HARBOR_IDLE_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(Duration::from_secs(15 * 60), Duration::from_millis)
}

/// What an agent says first where it has lost what was said before.
const AFRESH: &str = "(I no longer have our earlier conversation, so I am starting afresh.)\n\n";

/// What an agent is told, and the person is not, where its session goes on in a harness started anew. It begins with what
/// has not changed: a small model that read only that its program was started again said that it remembered nothing.
const REOPENED: &str = "(From Harbor, with no need to mention it: this is the same conversation, and you still have everything said in it above. Only what you had running has ended, and copies you were given of files outside your folder are gone.)\n\n";

/// How the runner ends when the switchboard turns its token down and it has no way to a new one: it was revoked or
/// removed, and starting it again changes nothing. The app knows this number (`REFUSED` in its hosting).
const REFUSED: i32 = 77;
/// How one that was asked to stop ends where a clean end says that it was refused (`--refused-is-done`): as a shell says it
/// of a program that SIGTERM ended.
const STOPPED: i32 = 143;

/// How long the runner waits before it asks again, when the switchboard is waiting on the issuer's word for the
/// runner's owner: 15 seconds, or the milliseconds in HARBOR_PROOF_WAIT_MS, which the tests shorten. The owner's app
/// gives that word on its own, so there is nothing for the runner to do but come back.
fn proof_wait() -> Duration {
    std::env::var("HARBOR_PROOF_WAIT_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(Duration::from_secs(15), Duration::from_millis)
}

/// Why the switchboard is waiting, if this error is it waiting on the issuer's word and not turning the token down.
fn waiting(e: &anyhow::Error) -> Option<&str> {
    match e.downcast_ref::<harbor_sdk::Error>() {
        Some(harbor_sdk::Error::Waiting(why)) => Some(why),
        _ => None,
    }
}

/// The refusal in this error, if it is the switchboard turning the runner's token down.
fn refusal(e: &anyhow::Error) -> Option<&harbor_sdk::Error> {
    e.downcast_ref::<harbor_sdk::Error>().filter(|e| matches!(e, harbor_sdk::Error::Refused(_)))
}

/// Whether the switchboard is out of reach, or restarting behind what passes requests on to it.
fn out_of_reach(e: &harbor_sdk::Error) -> bool {
    matches!(e, harbor_sdk::Error::Transport(_) | harbor_sdk::Error::Status(502..=504, _))
}

/// Post the reply that closes a task, and keep trying for `patience` while it may yet be taken, and for as long as
/// it takes where the switchboard is out of reach or only waiting on the issuer's word. The one who asked is waiting on it, and the
/// turn's work is lost if it is dropped.
///
/// Sending it again is safe: it carries a `idempotency_key`, and the switchboard stores one event for it however many times
/// it arrives, including a time whose answer never came back.
async fn close(api: &Client, mut reply: Value, patience: Duration) -> Result<(), harbor_sdk::Error> {
    use harbor_sdk::Error::{Refused, Status, Waiting};
    reply["idempotency_key"] = json!(format!("closes-{}", reply["closes"].as_str().unwrap_or_default()));
    let mut until = Instant::now() + patience;
    let mut pause = Duration::from_secs(1);
    loop {
        let e = match api.post("/v1/messages", &reply).await {
            Ok(_) => return Ok(()),
            Err(e) => e,
        };
        // The token is good, and the reply goes once the owner's app has shown the issuer's word again. That may be
        // hours from now, when they open it, so this wait is not counted. The asks behind this one wait with it.
        if matches!(e, Waiting(_)) {
            tokio::time::sleep(proof_wait()).await;
            (until, pause) = (Instant::now() + patience, Duration::from_secs(1));
            continue;
        }
        // Nor is one for a switchboard that is out of reach, or restarting behind what passes requests on to it.
        if out_of_reach(&e) {
            tokio::time::sleep(pause).await;
            (until, pause) = (Instant::now() + patience, (pause * 2).min(Duration::from_secs(15)));
            continue;
        }
        let worth_another_try = match &e {
            Status(429 | 500..=599, _) => true,
            // `harbor rotate` may be about to save a new token; `post` reads the file again each time.
            Refused(_) => api.can_renew(),
            // Anything else was understood and turned down, and would be again.
            _ => false,
        };
        if !worth_another_try || Instant::now() + pause > until {
            return Err(e);
        }
        tokio::time::sleep(pause).await;
        // A refused token waits on the file, not on the switchboard, so the file is looked at every second (as `run`
        // does): the reply goes as soon as the new token is saved. A switchboard in trouble is given longer each time.
        if !matches!(e, Refused(_)) {
            pause = (pause * 2).min(Duration::from_secs(15));
        }
    }
}

/// One task to work: who asked, and what they said.
struct Job {
    task: String,
    from: String,
    by: String,
    /// Whether a person asked, and not another agent.
    by_person: bool,
    text: String,
    /// The task was already running when this runner started: an earlier run of the runner was working it and ended.
    interrupted: bool,
}

/// What an agent's worker is given to do, in order.
enum Ask {
    Work(Job),
    /// The agent is another runner's now: end its session.
    Leave,
}

/// How this runner starts a harness session for each of its agents.
#[derive(Clone)]
struct Setup {
    /// The settings in force, and each agent's folder.
    conf: Arc<Conf>,
    /// Whether the runner keeps its own token, and so replaces it before it runs out.
    renews: bool,
    /// The ids of hosted agents that changed since their session began. Each begins its next turn in a new session,
    /// so new instructions, a new harness or a new model take effect then.
    changed: Arc<Mutex<HashSet<String>>>,
    /// Whether this runner is shared with the org, which is settled when a runner is made and read as this one
    /// starts: it then starts a harness on an API key alone (`keys::decide_shared`). A runner with no owner is
    /// everyone's, and so is shared.
    shared: Arc<AtomicBool>,
    /// The turns under way, task to agent, for closing them if the runner is stopped.
    running: Arc<Mutex<HashMap<String, String>>>,
    /// The person whose computer this is, who answers what its agents ask. None for a runner that is the org's, and where
    /// the switchboard is from before it took answers.
    owner: Arc<Mutex<Option<String>>>,
    /// Where the answers to what a turn asks go, by its task.
    answers: Waiting,
    /// Whether the switchboard takes them: one from before it did does not say so.
    takes_answers: Arc<AtomicBool>,
    /// Those in `names` who are people, by id.
    people: Arc<Mutex<HashSet<String>>>,
    /// Everyone in the org, id to handle, as the stream last gave them. For telling an agent who wrote to it.
    names: Arc<Mutex<HashMap<String, String>>>,
}

type Waiting = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<acp::Answer>>>>;

/// The place of one turn among those that may be answered, given up when the turn ends.
struct Answers(Waiting, String);

impl Answers {
    fn of(waiting: &Waiting, task: &str) -> (Self, mpsc::UnboundedReceiver<acp::Answer>) {
        let (tx, rx) = mpsc::unbounded_channel();
        waiting.lock().unwrap().insert(task.to_owned(), tx);
        (Self(waiting.clone(), task.to_owned()), rx)
    }
}

impl Drop for Answers {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

impl Setup {
    /// Whether this computer's owner reads the conversation this task is in, and so what its turn asks. Where that cannot
    /// be learnt now they are asked: a turn does not fail over it.
    async fn owner_reads(&self, api: &Client, job: &Job) -> bool {
        let Some(owner) = self.owner.lock().unwrap().clone() else { return false };
        if job.by == owner {
            return true;
        }
        let Ok(task) = api.get(&format!("/v1/tasks/{}", job.task)).await else { return true };
        let Ok(all) = api.get("/v1/conversations").await else { return true };
        all["conversations"].as_array().into_iter().flatten().any(|c| {
            c["id"] == task["conversation"] && c["members"].as_array().is_some_and(|m| m.contains(&json!(owner)))
        })
    }

    fn name(&self, id: &str) -> String {
        self.names.lock().unwrap().get(id).cloned().unwrap_or("someone".into())
    }
}

async fn run(api: Client, setup: Setup) -> Result<()> {
    // The tasks someone has asked to stop. Every worker watches it.
    let stops: Stops = watch::channel(HashSet::new()).0;
    let lock = Arc::new(Lock::new()?);
    let (keys, sent) = mpsc::unbounded_channel();
    tokio::spawn(take_keys(api.clone(), lock.clone(), sent));
    let mut hosted = Hosted {
        api: api.clone(),
        setup,
        stops,
        runner: String::new(),
        lock,
        keys,
        queues: HashMap::new(),
        here: HashSet::new(),
        warned: String::new(),
        waiting: false,
    };
    // A runner started while the issuer's word for its owner has run out waits for it: its token is good.
    let mut told = false;
    loop {
        let Err(e) = hosted.learn().await else { break };
        let Some(why) = waiting(&e) else { return Err(e.context("could not sign in to the switchboard")) };
        if !std::mem::replace(&mut told, true) {
            say!("runner: waiting to sign in: {why}");
        }
        tokio::time::sleep(proof_wait()).await;
    }
    let _only = procs::only_copy(&hosted.runner)?;
    if let Ok(v) = api.get("/v1/version").await
        && let Some(theirs) = v["protocol"].as_u64().filter(|p| *p > u64::from(PROTOCOL))
    {
        say!(
            "runner: this switchboard speaks protocol {theirs}, newer than this runner's {PROTOCOL}; update the runner"
        );
    }
    // Said once, here, where whoever started the runner reads it: a kept key that cannot be read, or a harness a
    // shared runner does not start, fails every turn.
    let shared = hosted.setup.shared.load(Ordering::Relaxed);
    if shared {
        say!(
            "runner: shared with the space: its agents are started on API keys alone, never on what is signed in here"
        );
    }
    if let Ok(now) = hosted.setup.conf.now()
        && let Err(e) =
            keys::given(&acp::command(&now.harness), keys::Shared { shared, stated: now.harness_key.as_deref() })
    {
        say!("runner: turns on {} fail as things are: {e:#}", now.harness);
    }
    // The settings file is read again when it changes. Each agent takes what changed at its next turn.
    let conf = hosted.setup.conf.clone();
    tokio::spawn(async move {
        let mut stay = procs::Stay::default();
        loop {
            stay.now(conf.now().map(|s| s.stay_awake).unwrap_or_default());
            tokio::time::sleep(settings_poll()).await;
            if conf.reload() {
                say!("runner: the settings changed; each agent takes them up at its next turn");
            }
        }
    });
    // A runner that stays connected for months is still looked at now and then, so its token does not run out.
    if hosted.setup.renews {
        let (api, conf) = (api.clone(), hosted.setup.conf.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
                if let Ok(me) = api.get("/v1/me").await
                    && let Err(e) = login::renew(&api, &conf, &me).await
                {
                    say!("runner: its token is close to running out and could not be replaced: {e:#}");
                }
            }
        });
    }
    if hosted.here.is_empty() {
        say!(
            "runner: hosting no agents yet; one made for this runner (`harbor agent <handle>`) is picked up as it is made"
        );
    }

    let mut seen = HashSet::new();
    let mut last: Option<i64> = None;
    loop {
        let token = api.token();
        let Err(e) = follow(&api, &mut hosted, &mut seen, &mut last).await else { continue };
        if let Some(why) = waiting(&e) {
            // Said once for each time it happens, however long the wait.
            if !std::mem::replace(&mut hosted.waiting, true) {
                say!("runner: {why}. Its token is good; trying again until then");
            }
            tokio::time::sleep(proof_wait()).await;
            continue;
        }
        let Some(refused) = refusal(&e) else {
            say!("runner: stream dropped ({e:#}); reconnecting");
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        };
        if api.token() != token {
            // The runner replaced its own token while the stream was open, and the old one was revoked under it.
            say!("runner: signing in again with its new token");
            continue;
        }
        if !api.can_renew() {
            return Err(e.context("give the runner a new token in HARBOR_RUNNER_TOKEN"));
        }
        if !api.renew(&token) {
            // A refused token stays refused, so the switchboard is not asked again: only the file is watched.
            say!(
                "runner: {refused}. Waiting for a new runner_token in .harbor.json. A token that has expired or been revoked cannot make its own replacement, so `harbor rotate` will not work now: the switchboard's admin makes a new one (POST /v1/admin/orgs/<org id>/tokens)"
            );
            while !api.renew(&token) {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        say!("runner: signing in again with the new token in .harbor.json");
    }
}

/// What a key sent to this runner came with.
struct SentKey {
    /// This runner's id.
    runner: String,
    body: Value,
    /// Whether the runner was shared with the org then.
    shared: bool,
    at: Instant,
}

/// How long after it came a key is still taken up. The switchboard tells whoever sent it that it failed soon after, and one
/// kept later than that could take the place of a newer one.
const KEY_GOOD_FOR: Duration = Duration::from_secs(12);

/// Keep each API key that is sent to this runner, or one no longer, and say what became of it. What went wrong is for whoever
/// sent it, who is its owner: the switchboard has seen to that. It is done here, one after the other, and not where the
/// stream is read: a keychain can wait for somebody to unlock it, and the agents' tasks do not wait with it.
async fn take_keys(api: Client, lock: Arc<Lock>, mut sent: mpsc::UnboundedReceiver<SentKey>) {
    while let Some(SentKey { runner, body, shared, at }) = sent.recv().await {
        let (Some(id), Some(name)) = (body["id"].as_str(), body["name"].as_str()) else { continue };
        if at.elapsed() > KEY_GOOD_FOR {
            say!("runner: a key its owner sent was not taken: it waited too long behind another");
            continue;
        }
        let gave = body["sealed"].as_str().map(str::to_owned);
        let (lock, word, set) = (lock.clone(), name.to_owned(), gave.is_some());
        let (tell, done) = tokio::sync::oneshot::channel();
        // A thread of its own, which a runner that stops does not wait for, as it would for one of tokio's.
        std::thread::spawn(move || {
            let _ = tell.send(match gave {
                Some(_) if shared && keys::no_use_shared(&word).is_some() => {
                    Err(anyhow::anyhow!(keys::no_use_shared(&word).unwrap_or_default()))
                }
                Some(sealed) => lock
                    .open(&sealed, &harbor_sdk::sealed::for_key(&runner, &word))
                    .context("the key did not arrive whole. Send it again")
                    .and_then(|key| keys::keep(&word, &key)),
                None => keys::forget(&word),
            });
        });
        let done = done.await.unwrap_or_else(|e| Err(e.into()));
        let said = match &done {
            Ok(name) => {
                say!("runner: its owner {} {name}", if set { "gave it" } else { "took away" });
                json!({"name": name, "set_there": keys::set_there(name, shared, keys::in_env)})
            }
            Err(e) => {
                say!("runner: a key its owner sent was not taken: {e:#}");
                json!({"error": format!("{e:#}")})
            }
        };
        let path = format!("/v1/runner-keys/{id}");
        // Nobody waits for it much longer than this.
        let told = tokio::time::timeout(Duration::from_secs(15), api.post(&path, &said)).await;
        if let Some(why) = told.map_or(Some("it took too long".to_owned()), |r| r.err().map(|e| e.to_string())) {
            say!("runner: could not say what became of that key: {why}");
        }
    }
}

/// The agents this runner hosts. Each has its own queue and its own harness session, and takes one turn at a time.
struct Hosted {
    api: Client,
    setup: Setup,
    stops: Stops,
    /// This runner's own id.
    runner: String,
    /// What a key sent to this runner is sealed to. Another each time it starts.
    lock: Arc<Lock>,
    /// The keys it is sent (`take_keys`).
    keys: mpsc::UnboundedSender<SentKey>,
    /// By agent id.
    queues: HashMap<String, mpsc::UnboundedSender<Ask>>,
    /// The ids of the agents it hosts now. One that was moved away keeps its queue, and its tasks are another's.
    here: HashSet<String>,
    /// The token last checked for its expiry, so that each is warned about once.
    warned: String,
    /// The switchboard is waiting on the issuer's word for this runner's owner, and that has been said.
    waiting: bool,
}

impl Hosted {
    /// Read who is in the org and which agents this runner hosts. This is done on every connect, for whatever
    /// changed while the runner was away. After that the stream says what changes.
    async fn learn(&mut self) -> Result<()> {
        let me = self.api.get("/v1/me").await?;
        self.runner = me["runner"].as_str().context("that token is not a runner's")?.to_owned();
        *self.setup.owner.lock().unwrap() =
            me["owner"].as_str().filter(|_| me["takes_answers"] == true).map(str::to_owned);
        self.setup.takes_answers.store(me["takes_answers"] == true, Ordering::Relaxed);
        self.setup.shared.store(me["owner"].is_null() || me["open_to_org"] == true, Ordering::Relaxed);
        let renewed = self.setup.renews
            && login::renew(&self.api, &self.setup.conf, &me).await.unwrap_or_else(|e| {
                say!("runner: its token is close to running out and could not be replaced: {e:#}");
                false
            });
        let token = self.api.token();
        if renewed {
            self.warned = token.clone();
        }
        if self.warned != token {
            if let Some(warning) = expiring(&me) {
                say!("runner: {warning}");
            }
            self.warned = token;
        }
        let dir = self.api.get("/v1/directory").await?;
        for a in dir["actors"].as_array().into_iter().flatten() {
            self.actor(a, false);
        }
        let mine = |id: &str| {
            dir["actors"].as_array().into_iter().flatten().any(|a| a["id"] == id && a["runner"] == self.runner.as_str())
        };
        memory::keep_only(&self.runner, mine);
        Ok(())
    }

    /// An actor as the directory or an `actor.changed` event gives it. A new agent this runner hosts gets a worker.
    fn actor(&mut self, a: &Value, changed: bool) {
        if let Some((id, jobs)) = self.note(a, changed) {
            let handle = self.setup.name(&id);
            self.setup.conf.note(&id, &handle);
            // Made now, so that what it is to work on can be put there before its first turn.
            match self.setup.conf.folder(&id) {
                Ok(folder) => say!("runner: hosting @{handle} in {}", folder.display()),
                Err(e) => say!("runner: hosting @{handle}, whose folder is not ready: {e:#}"),
            }
            let memory = Memory::of(&self.runner, &id);
            tokio::spawn(worker(self.api.clone(), id, memory, jobs, self.setup.clone(), self.stops.subscribe()));
        }
    }

    /// Note an actor's handle. If it is an agent this runner hosts, a new one gets a queue, returned with its id for
    /// a worker to take, and one that `changed` starts its next turn in a new session.
    fn note(&mut self, a: &Value, changed: bool) -> Option<(String, mpsc::UnboundedReceiver<Ask>)> {
        let (id, handle) = (a["id"].as_str()?, a["handle"].as_str()?);
        self.setup.names.lock().unwrap().insert(id.to_owned(), handle.to_owned());
        if a["kind"] == "person" {
            self.setup.people.lock().unwrap().insert(id.to_owned());
        }
        if a["runner"] != self.runner.as_str() {
            // One that was moved to another runner leaves no harness here. Its queue stays, as it may be moved back while
            // its turn here is still under way, and it takes one at a time.
            if self.here.remove(id) {
                let _ = self.queues[id].send(Ask::Leave);
            }
            return None;
        }
        self.here.insert(id.to_owned());
        if self.queues.contains_key(id) {
            if changed {
                self.setup.changed.lock().unwrap().insert(id.to_owned());
            }
            return None;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        self.queues.insert(id.to_owned(), tx);
        Some((id.to_owned(), rx))
    }
}

/// Hold the stream open. On connect, pick up what was already waiting; after that, take tasks as they open.
async fn follow(api: &Client, hosted: &mut Hosted, seen: &mut HashSet<String>, last: &mut Option<i64>) -> Result<()> {
    // Said with the stream: the switchboard lets others ask a shared runner's agents only while it has said this.
    let mut ws = api.stream_with_lock(*last, hosted.lock.public()).await?;
    // `hello` says where the stream starts, and nothing after it is missed. A switchboard before 0.3.1 may start it a
    // moment after it opens, so what is read below, for what came while this runner was away, waits for `hello`.
    loop {
        let frame = api.heard(&mut ws).await.map_err(anyhow::Error::msg)?;
        if let Some(refused) = harbor_sdk::refused(&frame) {
            return Err(refused.into());
        }
        let Some(e) = frame.to_text().ok().and_then(|t| serde_json::from_str::<Value>(t).ok()) else { continue };
        if e["kind"] == "hello" {
            // Where to carry on from if this stream drops before it brings anything. One that is resuming keeps its
            // own place: what it missed has yet to come.
            *last = last.or(e["seq"].as_i64());
            break;
        }
    }
    hosted.learn().await?;
    if std::mem::take(&mut hosted.waiting) {
        say!("runner: signed in again");
    }
    let stops = hosted.stops.clone();

    // The inbox: tasks opened while this runner was away, and ones an earlier run of it was working when it ended.
    for id in &hosted.here {
        for t in api.get(&format!("/v1/tasks?assignee={id}")).await?["tasks"].as_array().into_iter().flatten() {
            let task = t["id"].as_str().unwrap_or_default().to_owned();
            // Asked to stop while this runner was away.
            if !t["stop_seq"].is_null() {
                stops.send_modify(|s| _ = s.insert(task.clone()));
            }
            if seen.contains(&task) {
                continue;
            }
            let opened = t["opened_seq"].as_i64().unwrap_or(0);
            let events = api.get(&format!("/v1/events?after={}&limit=1", opened - 1)).await?;
            let e = &events["events"][0];
            let by = e["actor"].as_str().unwrap_or_default().to_owned();
            let from = hosted.setup.name(&by);
            // Only now that it can be worked: one whose message could not be read is read again at the next connect.
            seen.insert(task.clone());
            let _ = hosted.queues[id].send(Ask::Work(Job {
                task,
                from,
                by_person: hosted.setup.people.lock().unwrap().contains(&by),
                by,
                text: e["body"]["text"].as_str().unwrap_or_default().to_owned(),
                interrupted: t["state"] == "running",
            }));
        }
    }

    loop {
        let frame = api.heard(&mut ws).await.map_err(anyhow::Error::msg)?;
        // The token was revoked or expired while the stream was open.
        if let Some(refused) = harbor_sdk::refused(&frame) {
            return Err(refused.into());
        }
        let Ok(text) = frame.to_text() else { continue };
        let Ok(e) = serde_json::from_str::<Value>(text) else { continue };
        if let Some(seq) = e["seq"].as_i64().filter(|s| *s > 0) {
            *last = Some(seq);
        }
        if e["kind"] == "task.stop"
            && let Some(task) = e["task"].as_str().filter(|t| seen.contains(*t))
        {
            stops.send_modify(|s| _ = s.insert(task.to_owned()));
        }
        // The switchboard has seen to who may give it.
        if e["kind"] == "task.answer"
            && let (Some(task), Some(ask)) = (e["task"].as_str(), e["body"]["ask"].as_str())
            && let Some(turn) = hosted.setup.answers.lock().unwrap().get(task)
        {
            let said = match e["body"]["option"].as_str() {
                Some(option) => acp::Said::Option(option.to_owned()),
                None => acp::Said::Form(e["body"]["form"].clone()),
            };
            let _ = turn.send((ask.to_owned(), said));
        }
        // Its owner gives it an API key, or takes one away.
        if e["kind"] == "runner.key" {
            let _ = hosted.keys.send(SentKey {
                runner: hosted.runner.clone(),
                body: e["body"].clone(),
                shared: hosted.setup.shared.load(Ordering::Relaxed),
                at: Instant::now(),
            });
        }
        // Someone joined the org, or was renamed or changed. It comes before any message that concerns them.
        if e["kind"] == "actor.changed" {
            hosted.actor(&e["body"], true);
        }
        if e["kind"] != "message" {
            continue;
        }
        for open in e["body"]["opens"].as_array().into_iter().flatten() {
            let (Some(assignee), Some(task)) = (open["assignee"].as_str(), open["task"].as_str()) else { continue };
            if !hosted.here.contains(assignee) {
                continue;
            }
            if seen.insert(task.to_owned()) {
                let by = e["actor"].as_str().unwrap_or_default().to_owned();
                let from = hosted.setup.name(&by);
                let _ = hosted.queues[assignee].send(Ask::Work(Job {
                    task: task.to_owned(),
                    from,
                    by_person: hosted.setup.people.lock().unwrap().contains(&by),
                    by,
                    text: e["body"]["text"].as_str().unwrap_or_default().to_owned(),
                    interrupted: false,
                }));
            }
        }
    }
}

/// The ids of the tasks someone has asked to stop.
type Stops = watch::Sender<HashSet<String>>;

/// One agent's turns, one at a time. The switchboard is told the agent's id; its handle is only for this runner's log.
async fn worker(
    api: Client,
    agent: String,
    mut memory: Memory,
    mut jobs: mpsc::UnboundedReceiver<Ask>,
    setup: Setup,
    stops: watch::Receiver<HashSet<String>>,
) {
    let mut session: Option<Session> = None;
    loop {
        // One that can be taken up again is not kept running for an agent that has nothing to do.
        let rests = memory.sure() && session.as_ref().is_some_and(|s| s.harness.reopens.is_some());
        let wait = if rests { idle() } else { Duration::MAX };
        let Ok(ask) = tokio::time::timeout(wait, jobs.recv()).await else {
            session = None;
            continue;
        };
        let Some(ask) = ask else { return };
        // What was asked and not begun is worked when this runner is started again.
        if procs::ending() {
            return;
        }
        let Ask::Work(job) = ask else {
            session = None;
            memory.forget();
            continue;
        };
        let (t0, handle) = (Instant::now(), setup.name(&agent));
        setup.running.lock().unwrap().insert(job.task.clone(), agent.clone());
        let (reply, how) = match turn(&api, &agent, &job, &mut session, &mut memory, &setup, &stops).await {
            Ok(done) => {
                // What the harness took in of a turn that was stopped is not known.
                match done.0["stopped"] == true {
                    true => memory.tried = false,
                    false => memory.went(true),
                }
                done
            }
            Err(e) => {
                // The harness may be in any state now, so the next turn starts a new one. The one who asked is told,
                // which also closes the task, so they are not left waiting on a turn that will never finish.
                say!("runner: @{handle} failed a turn: {e:#}");
                session = None;
                // A sign-in, a key or a model that is missing is not the session's doing, and nor is the runner's end.
                let set_wrong = e.is::<keys::Told>() || e.is::<acp::NoModel>();
                if stops.borrow().contains(&job.task) || set_wrong || procs::ending() {
                    memory.tried = false;
                }
                memory.went(false);
                match stops.borrow().contains(&job.task) {
                    true => (closing(&agent, &job.task, String::new(), true), "was stopped answering"),
                    false => (
                        json!({"as": agent, "closes": job.task, "failed": true, "text": failed_text(&e)}),
                        "failed a turn for",
                    ),
                }
            }
        };
        // The runner is stopping and has closed this task itself.
        if setup.running.lock().unwrap().remove(&job.task).is_none() {
            continue;
        }
        match close(&api, reply, close_for()).await {
            Ok(()) => say!("runner: @{handle} {how} @{} in {} ms", job.from, t0.elapsed().as_millis()),
            Err(e) => say!(
                "runner: @{handle} could not post its reply to @{}, so task {} stays open until this runner is started again: {e}",
                job.from,
                job.task
            ),
        }
    }
}

/// An agent's harness with a session open in it.
struct Session {
    harness: Harness,
    id: String,
    /// What it was started with: the folder and the settings that a harness takes only when it starts.
    began_with: String,
    /// The harness's command line, before the sandbox was put around it.
    cmd: Vec<String>,
    given: acp::Given,
    /// What the agent is told before the next message, until a turn has gone through with it.
    preface: String,
    /// It took the place of one that was lost, and the reply says so, until one has gone through.
    afresh: bool,
}

/// Work one task. Returns the reply that closes it, and how it went, for the log.
async fn turn(
    api: &Client,
    agent: &str,
    job: &Job,
    session: &mut Option<Session>,
    memory: &mut Memory,
    setup: &Setup,
    stops: &watch::Receiver<HashSet<String>>,
) -> Result<(Value, &'static str)> {
    // Asked to stop before its turn came: the task is closed and nothing is run.
    if stops.borrow().contains(&job.task) {
        return Ok((
            json!({"as": agent, "closes": job.task, "stopped": true, "text": "(Stopped before I started.)"}),
            "was stopped before answering",
        ));
    }
    // An earlier run of this runner was working this turn when it ended. How far it got is not known, and it may
    // have acted already, so it is not run a second time. The one who asked is told, and can ask again.
    if job.interrupted {
        return Ok((
            json!({"as": agent, "closes": job.task, "failed": true, "text": "My runner restarted while I was working on this, so I did not finish. Ask me again if you still need it."}),
            "closed an interrupted turn for",
        ));
    }
    let mut unheard = false;
    let started = loop {
        match api.post(&format!("/v1/tasks/{}/start", job.task), &json!({"as": agent})).await {
            // The switchboard is waiting on the issuer's word for the runner's owner. The ask is kept until it has it.
            Err(harbor_sdk::Error::Waiting(_)) => tokio::time::sleep(proof_wait()).await,
            Err(e) if out_of_reach(&e) => {
                unheard = true;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            // It may have been started by one of those, whose answer never came.
            Err(e) if unheard && e.status() == Some(409) => match api.get(&format!("/v1/tasks/{}", job.task)).await {
                Ok(task) if task["state"] == "running" => break Ok(Value::Null),
                Err(e) if out_of_reach(&e) => tokio::time::sleep(Duration::from_secs(1)).await,
                _ => break Err(e),
            },
            done => break done,
        }
    };
    // What the agent's modules add to this turn. A switchboard that has none, or is older, says nothing of it.
    let before = started.as_ref().map(added).unwrap_or_default();
    if let Err(e) = started {
        // The stop came after the check above but before the start: the switchboard refuses to start a task asked to
        // stop, and it is closed as though the stop had come first.
        if e.status() == Some(409) && !api.get(&format!("/v1/tasks/{}", job.task)).await?["stop_seq"].is_null() {
            return Ok((
                json!({"as": agent, "closes": job.task, "stopped": true, "text": "(Stopped before I started.)"}),
                "was stopped before answering",
            ));
        }
        return Err(e.into());
    }

    // The agent was renamed or given new instructions, a new harness or a new model: begin again with those.
    if setup.changed.lock().unwrap().remove(agent) {
        *session = None;
    }
    // So do a folder or a setting changed since: the session begins again with what holds now, a moment ago included.
    setup.conf.reload();
    let now = setup.conf.now()?;
    let cwd = &setup.conf.folder(agent)?;
    // And a key kept or removed since, or the key its owner says a command line runs on: a harness holds what it was
    // started with.
    let shared = setup.shared.load(Ordering::Relaxed);
    let whose = keys::Shared { shared, stated: now.harness_key.as_deref().filter(|_| shared) };
    let began_with = format!(
        "{cwd:?} {} {} {:?} {} {:?} {:?} {whose:?}",
        now.sandbox,
        now.tools,
        // A harness keeps what it was always allowed for as long as its session lasts.
        now.approve(agent),
        now.harness,
        now.model,
        keys::changed()
    );
    if session.as_mut().is_some_and(|s| s.began_with != began_with || s.harness.ended()) {
        *session = None;
    }
    if session.is_none() {
        // A new session starts with who this agent is, on the harness and the model it asks for.
        let startup = loop {
            match api.get(&format!("/v1/agents/{agent}/startup")).await {
                Err(e) if out_of_reach(&e) => tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                    _ = asked_to_stop(stops, &job.task) => bail!("it was stopped before its harness was started"),
                },
                done => break done?,
            }
        };
        let cmd = harness(&startup, &acp::command(&now.harness))?;
        let given = keys::given(&cmd, whose)?;
        let hidden = sandbox::own_files(setup.conf.file.as_deref(), &now.token);
        // First, as it makes the folder for the copies, which the sandbox has to find there.
        let reach = (now.sandbox && sandbox::keeps_in()).then(|| Reach::of(agent, &cmd, cwd, &hidden)).transpose()?;
        let copies = reach.as_ref().map(|r| r.to.clone());
        let mut h = Harness::spawn(
            &if now.sandbox { sandbox::wrap(&cmd, cwd, copies.as_deref(), &hidden, given.plan)? } else { cmd.clone() },
            cwd,
            &given,
        )?;
        if let Some(reach) = reach {
            h.outside = Some(Outside::open(reach).await?);
        }
        h.clarifies = setup.takes_answers.load(Ordering::Relaxed);
        // The runner's own model goes with its own harness.
        let its_own = keys::same_harness(&cmd, &acp::command(&now.harness));
        h.model = startup["model"].as_str().map(str::to_owned).or(now.model.clone().filter(|_| its_own));
        tokio::select! {
            done = tokio::time::timeout(STARTS_IN, h.initialize()) => {
                done.context("the harness did not answer initialize")??;
            }
            _ = asked_to_stop(stops, &job.task) => bail!("it was stopped while its harness was starting"),
        }
        // The tools of the agent's connections, where its runner allows it tools at all.
        h.tools = if now.tools { tools::Tools::of(&startup, api, agent).await? } else { None };
        if let Some(tools) = h.tools.take_if(|_| !h.takes_servers) {
            let name = setup.name(agent);
            say!(
                "runner: @{name}'s program takes no MCP server at an address, so it goes without the tools of {}",
                tools.names()
            );
        }
        let earlier = memory.note().filter(|_| h.reopens.is_some());
        let fits = earlier.as_ref().filter(|note| note.fits(&cmd, cwd, shared));
        memory.tried = fits.is_some();
        let opening = h.open_session(cwd, fits.map(|note| note.session.as_str()));
        let opened = tokio::select! {
            done = tokio::time::timeout(Duration::from_secs(60), opening) => {
                done.context("the harness did not open a session")?
            }
            _ = asked_to_stop(stops, &job.task) => bail!("it was stopped while its session was opening"),
        };
        let (id, same) =
            opened.map_err(|e| match h.model.as_deref().and_then(|m| keys::no_key_for(&cmd, m, &given)) {
                Some(why) if e.is::<acp::NoModel>() => e.context(keys::Told(why)),
                _ => key_refused(signed_out(e, given.plan.then_some(&cmd[..])), &cmd, h.model.as_deref(), &given),
            })?;
        let mut preface = String::new();
        let instructions = startup["instructions"].as_str().unwrap_or_default();
        let afresh = if let Some(note) = fits.filter(|_| same) {
            preface.push_str(REOPENED);
            match (note.told && note.instructions == instructions, instructions.is_empty()) {
                (true, _) => {}
                (_, true) => preface.push_str("Any instructions you were given before hold no longer.\n\n"),
                _ => {
                    preface.push_str(&format!("Your instructions are now these, and no others:\n\n{instructions}\n\n"))
                }
            }
            note.afresh
        } else {
            if !instructions.is_empty() {
                preface = format!("{instructions}\n\n");
            }
            h.reopens.is_some() && spoke_before(api, agent, &job.task).await
        };
        if h.reopens.is_some() {
            let note = Note {
                session: id.clone(),
                cmd: cmd.clone(),
                folder: cwd.clone(),
                shared,
                instructions: instructions.to_owned(),
                told: fits.is_some_and(|note| same && note.told && note.instructions == instructions),
                afresh,
                failed: fits.filter(|_| same).map_or(0, |note| note.failed),
                failed_at: fits.filter(|_| same).map_or(0, |note| note.failed_at),
            };
            memory.opened(note, fits.is_some(), same);
        } else {
            memory.forget();
        }
        // What its modules say as a session begins. One taken up again is told it anew, as it may have changed.
        preface.push_str(&added(&startup));
        if h.outside.is_some() {
            preface.push_str(&outside::told(cwd));
        }
        *session = Some(Session { harness: h, id, began_with, cmd, given, preface, afresh });
    }
    let Session { harness, id, cmd, given, preface, afresh, .. } = session.as_mut().unwrap();
    if let Some(tools) = &harness.tools {
        tools.turn(&job.task);
    }
    // Each turn goes by what holds as it begins.
    harness.approve = now.approve(agent);
    let takes = setup.takes_answers.load(Ordering::Relaxed);
    // Looked up only where something may be asked that the owner alone answers.
    harness.owner_reads = (harness.approve == Approve::Ask || harness.outside.is_some() || !job.by_person)
        && setup.owner_reads(api, job).await;
    harness.someone_reads = job.by_person || harness.owner_reads;
    let (_answers, answers) = takes.then(|| Answers::of(&setup.answers, &job.task)).unzip();
    harness.answers = answers;
    let prompt = format!("{preface}{before}@{} says: {}", job.from, job.text);

    // While the harness works, pass on what it reports: text as deltas a few times a second, steps as they happen.
    // A step is stored, so one the switchboard is too busy for is sent again. A delta is not: it is only worth
    // showing now, and the reply carries the whole text anyway.
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (api2, agent2, task) = (api.clone(), agent.to_owned(), job.task.clone());
    let unasked = setup.answers.lock().unwrap().get(&job.task).cloned();
    let relay = tokio::spawn(async move {
        let (mut full, mut pending) = (String::new(), String::new());
        let mut tick = tokio::time::interval(Duration::from_millis(80));
        loop {
            tokio::select! {
                u = rx.recv() => match u {
                    Some(Update::Text(t)) => { full.push_str(&t); pending.push_str(&t); }
                    // The turn waits on a question, so one that does not get through is sent again while the turn lasts, and so is
                    // word that one stands no longer. After two minutes nobody is going to be asked, and the harness is told no.
                    Some(Update::Step(step)) if ["permission", "form", "permission_update"].iter().any(|t| step["type"] == *t) => {
                        let (path, started) = (format!("/v1/tasks/{task}/steps"), Instant::now());
                        while let Err(e) = api2.post(&path, &json!({"as": agent2, "step": step})).await {
                            let refused = !matches!(e, harbor_sdk::Error::Waiting(_))
                                && e.status().is_some_and(|s| (400..500).contains(&s) && s != 429);
                            if refused || started.elapsed() > Duration::from_secs(120) {
                                if let (Some(turn), Some(ask)) = (&unasked, step["id"].as_str()) {
                                    let _ = turn.send((ask.to_owned(), acp::Said::Nothing));
                                }
                                break;
                            }
                            if rx.is_closed() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                    }
                    Some(Update::Step(step)) => { let _ = api2.post(&format!("/v1/tasks/{task}/steps"), &json!({"as": agent2, "step": step})).await; }
                    None => break,
                },
                _ = tick.tick(), if !pending.is_empty() => {
                    let _ = api2.post_once(&format!("/v1/tasks/{task}/deltas"), &json!({"as": agent2, "text": std::mem::take(&mut pending)})).await;
                }
            }
        }
        full
    });
    if *afresh {
        let _ = tx.send(Update::Text(AFRESH.to_owned()));
    }
    memory.tried = true;
    let awake = now.keep_awake.then(procs::awake);
    let ended = harness.prompt(id, &prompt, &tx, asked_to_stop(stops, &job.task)).await;
    drop(awake);
    drop(tx);
    let full = relay.await?;
    let stopped = match ended {
        Ok(reason) if reason == "cancelled" => {
            // The reply says it already.
            *afresh = false;
            true
        }
        Ok(_) => {
            (*preface, *afresh) = (String::new(), false);
            false
        }
        // The harness was told to stop and did not, or broke while stopping. It is dropped, which kills it, and the
        // task is still closed as stopped.
        Err(_) if stops.borrow().contains(&job.task) => {
            *session = None;
            // Nobody has another way out of a session that hangs at every turn.
            memory.went(false);
            true
        }
        Err(e) => {
            let e = signed_out(e, harness.on_its_sign_in().then_some(&cmd[..]));
            return Err(key_refused(e, cmd, harness.model.as_deref(), given));
        }
    };
    Ok((closing(agent, &job.task, full, stopped), if stopped { "was stopped answering" } else { "answered" }))
}

/// Whether this agent has said something before in the conversation of this task: on another computer, or before this
/// runner noted sessions. Where that cannot be learnt, nothing is said of it.
async fn spoke_before(api: &Client, agent: &str, task: &str) -> bool {
    let Ok(task) = api.get(&format!("/v1/tasks/{task}")).await else { return false };
    let (Some(conversation), Some(opened)) = (task["conversation"].as_str(), task["opened_seq"].as_i64()) else {
        return false;
    };
    let path = format!("/v1/events?conversation={conversation}&before={opened}&limit=60");
    let Ok(events) = api.get(&path).await else { return false };
    // Not what its runner said for it, as that it is not signed in.
    let said = |e: &Value| e["body"]["failed"] != true && e["body"]["stopped"] != true;
    events["events"].as_array().into_iter().flatten().any(|e| e["kind"] == "message" && e["actor"] == agent && said(e))
}

/// Finishes once someone asks this task to stop.
async fn asked_to_stop(stops: &watch::Receiver<HashSet<String>>, task: &str) {
    if stops.clone().wait_for(|s| s.contains(task)).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// What whoever asked is told of a turn that failed. What a harness said is in its own words, and the rest, which is for
/// whoever looks into it, is in the runner's log.
fn failed_text(e: &anyhow::Error) -> String {
    let mut all: Vec<String> = Vec::new();
    for cause in e.chain() {
        let said = cause.downcast_ref::<acp::Refused>().map_or_else(|| cause.to_string(), |r| r.said().to_owned());
        if all.last() != Some(&said) {
            all.push(said);
        }
    }
    let text = all.join(": ");
    if !e.is::<keys::Told>() {
        return format!("My harness failed on this turn: {text}");
    }
    let mut letters = text.chars();
    letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default()
}

/// A provider's refusal of the API key as what the agent says of it. Any other error is passed on as it is.
fn key_refused(e: anyhow::Error, cmd: &[String], model: Option<&str>, given: &acp::Given) -> anyhow::Error {
    // With a key, "authentication required" is about that. With none, what was refused is a sign-in.
    let of_the_key =
        |r: &acp::Refused| !given.plan && (r.of_the_key() || (r.not_signed_in() && keys::has_key(cmd, given)));
    if !e.downcast_ref::<acp::Refused>().is_some_and(of_the_key) {
        return e;
    }
    e.context(keys::Told(format!("{}. What my harness said", keys::refused_key(cmd, model, given))))
}

/// A harness's "authentication required" as what the agent says of it: how to give it a key or sign it in. `cmd`
/// is the harness's command line if it was started with no key. Any other error is passed on as it is, and so is
/// this one from a harness that was given a key: the key is what was refused, and the harness says why.
fn signed_out(e: anyhow::Error, cmd: Option<&[String]>) -> anyhow::Error {
    match (cmd, e.downcast_ref::<acp::Refused>()) {
        (Some(cmd), Some(refused)) if refused.not_signed_in() => keys::Told(keys::not_signed_in(cmd)).into(),
        _ => e,
    }
}

/// What the agent's modules added to a reply of the switchboard's (`context`), as it goes before what the agent
/// reads next: each text, then an empty line.
fn added(reply: &Value) -> String {
    let texts = reply["context"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str());
    texts.map(str::trim).filter(|t| !t.is_empty()).map(|t| format!("{t}\n\n")).collect()
}

/// The command for an agent's session: the harness its startup names, looked up among the known ones, or the
/// runner's own. The name comes from the switchboard, so it is never run as a command.
fn harness(startup: &Value, default: &[String]) -> Result<Vec<String>> {
    match startup["harness"].as_str() {
        Some(name) => acp::known(name).with_context(|| {
            format!(
                "I am set to run on the harness `{name}`, which my runner does not know; it knows {}",
                acp::HARNESSES.map(|(n, _)| n).join(", ")
            )
        }),
        None => Ok(default.to_vec()),
    }
}

/// The reply that closes a task. A stopped turn's reply is as far as it got.
fn closing(agent: &str, task: &str, full: String, stopped: bool) -> Value {
    let text = match (full.trim().is_empty(), stopped) {
        (true, true) => "(Stopped.)".to_owned(),
        (true, false) => "(no reply)".to_owned(),
        _ => full,
    };
    let mut reply = json!({"as": agent, "closes": task, "text": text});
    if stopped {
        reply["stopped"] = json!(true);
    }
    reply
}

/// Writes one line of the log: see `say!`.
fn log_line(line: std::fmt::Arguments) {
    static STAMPED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let journal = || on_journal(std::env::var("JOURNAL_STREAM").ok().as_deref(), stderr_id());
    let line = match *STAMPED.get_or_init(|| !journal()) {
        true => format!("{} {line}\n", utc(std::time::SystemTime::now())),
        false => format!("{line}\n"),
    };
    // When the app that started this runner goes away nobody reads this any more, and `eprintln!` would panic: the runner
    // has its agents to stop then, and whoever asked them to tell.
    let _ = std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes());
}

/// Whether stderr is journald's stream, which times each line itself. `JOURNAL_STREAM` (`device:inode`) names the
/// stream systemd gave a service, and is inherited by whatever it starts: a desktop session's apps have it too, with
/// their stderr somewhere else. So it counts only if it is the stream stderr is, as systemd.exec(5) says to check.
fn on_journal(stream: Option<&str>, stderr: Option<(u64, u64)>) -> bool {
    let (Some((dev, ino)), Some(at)) = (stream.and_then(|s| s.split_once(':')), stderr) else { return false };
    (dev.parse().ok(), ino.parse().ok()) == (Some(at.0), Some(at.1))
}

/// The device and inode of what stderr writes to, where journald is: on Linux.
fn stderr_id() -> Option<(u64, u64)> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata("/proc/self/fd/2").ok().map(|m| (m.dev(), m.ino()))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// A time as RFC 3339 in UTC, to the second: 2026-12-24T23:13:27Z.
fn utc(at: std::time::SystemTime) -> String {
    let secs = at.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days since 1970-01-01 to a date in the proleptic Gregorian calendar (Howard Hinnant's civil_from_days).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rest / 3_600, rest % 3_600 / 60, rest % 60)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    #[test]
    fn what_connections_added_goes_before_the_message_each_with_an_empty_line_after() {
        let reply = json!({"seq": 4, "context": [{"connection": "a", "text": " one \n"}, {"connection": "b", "text": ""}, {"connection": "c", "text": "two"}]});
        assert_eq!(added(&reply), "one\n\ntwo\n\n");
        assert_eq!(added(&json!({"seq": 4})), "", "an older switchboard, or no connection");
    }

    fn args(line: &str) -> Args {
        Args(line.split_whitespace().map(str::to_owned).collect())
    }

    #[rstest]
    #[case(0, "1970-01-01T00:00:00Z")]
    #[case(951_782_400, "2000-02-29T00:00:00Z")]
    #[case(1_798_154_007, "2026-12-24T23:13:27Z")]
    fn a_log_line_s_time_is_in_utc_to_the_second(#[case] secs: u64, #[case] want: &str) {
        assert_eq!(utc(std::time::UNIX_EPOCH + Duration::from_secs(secs)), want);
    }

    #[test]
    fn a_flag_and_a_value_are_taken_out_wherever_they_are() {
        let mut a = args("--no-tools run --model m1 --cwd /tmp");
        assert_eq!((a.flag("--no-tools"), a.value("--model"), a.flag("--trace")), (true, Some("m1".into()), false));
        assert_eq!(a.0, vec!["run", "--cwd", "/tmp"]);
    }

    #[test]
    fn a_value_flag_at_the_end_with_nothing_after_it_is_dropped() {
        let mut a = args("run --model");
        assert_eq!(a.value("--model"), None);
        assert_eq!(a.0, vec!["run"]);
    }

    #[rstest]
    #[case::given_over_the_file("run --url http://flag", Some("t-given"), ("http://flag", "t-given", false))]
    #[case::the_file_fills_what_is_left_out("run", Some("t-given"), ("http://saved", "t-given", false))]
    #[case::the_token_from_the_file("run --url http://flag", None, ("http://flag", "t-runner", true))]
    #[case::an_empty_variable_is_unset("run", Some(""), ("http://saved", "t-runner", true))]
    #[case::the_file_alone("run", None, ("http://saved", "t-runner", true))]
    fn sign_in_takes_what_is_given_then_the_saved_file(
        #[case] line: &str,
        #[case] given: Option<&str>,
        #[case] want: (&str, &str, bool),
    ) {
        let saved = json!({"url": "http://saved", "person_token": "t-person", "runner_token": "t-runner"});
        let (url, token, from_file) = sign_in(&mut args(line), &saved, given.map(str::to_owned)).unwrap();
        assert_eq!((url.as_str(), token.as_str(), from_file), want);
    }

    #[test]
    fn a_runs_flags_become_settings_for_that_run() {
        let mut a = args("run --unrestricted --harness codex --allow-tools --no-keep-awake --model");
        assert_eq!(
            overrides(&mut a),
            vec![("harness", "codex".to_owned()), ("sandbox", "off".to_owned()), ("keep_awake", "off".to_owned())]
        );
        assert_eq!(a.0, vec!["run"]);
    }

    #[test]
    fn the_version_says_the_protocol_too() {
        assert_eq!(version(false), format!("runner {VERSION} (protocol {PROTOCOL})"));
        let v: Value = serde_json::from_str(&version(true)).unwrap();
        assert_eq!(
            (&v["version"], &v["protocol"], &v["harnesses"][1]),
            (&json!(VERSION), &json!(PROTOCOL), &json!("claude"))
        );
    }

    #[rstest]
    #[case::plenty_left(90, None)]
    #[case::over_two_weeks(15, None)]
    #[case::two_weeks_left(14, Some("expires in 14 days"))]
    #[case::its_last_day(1, Some("expires within a day;"))]
    fn a_token_close_to_expiring_is_warned_about(#[case] days: i64, #[case] want: Option<&str>) {
        let got = expiring(&json!({"token": {"expires_in_days": days}}));
        assert_eq!(got.is_some(), want.is_some(), "{got:?}");
        if let (Some(got), Some(want)) = (got, want) {
            assert!(got.contains(want) && got.contains("harbor rotate"), "{got}");
        }
    }

    #[rstest]
    #[case::no_url("run", Some("t"), "no --url")]
    #[case::no_token("run --url http://flag", None, "no HARBOR_RUNNER_TOKEN")]
    fn sign_in_without_a_url_or_a_token_says_which(
        #[case] line: &str,
        #[case] given: Option<&str>,
        #[case] want: &str,
    ) {
        let e = sign_in(&mut args(line), &Value::Null, given.map(str::to_owned)).unwrap_err().to_string();
        assert!(e.contains(want), "{e}");
    }

    /// A person's token in the file is never taken for the runner's.
    #[test]
    fn sign_in_does_not_use_a_persons_token() {
        assert!(sign_in(&mut args("run"), &json!({"url": "http://saved", "person_token": "t-person"}), None).is_err());
    }

    #[test]
    fn an_agent_that_names_no_harness_runs_on_the_runners_own() {
        let own = vec!["my-harness".to_owned(), "--acp".to_owned()];
        assert_eq!(harness(&json!({"harness": null}), &own).unwrap(), own);
    }

    #[test]
    fn an_agent_that_names_a_known_harness_runs_on_it() {
        assert_eq!(harness(&json!({"harness": "codex"}), &[]).unwrap(), acp::known("codex").unwrap());
    }

    /// The switchboard allows `/` and `.` in a harness label, so a path gets this far, and must stop here.
    #[rstest]
    #[case::a_path("/bin/sh")]
    #[case::a_relative_path("./mock-harness")]
    #[case::a_program_on_the_path("bash")]
    fn an_agent_that_names_an_unknown_harness_is_refused_not_run(#[case] name: &str) {
        let e = harness(&json!({"harness": name}), &["fallback".to_owned()]).unwrap_err().to_string();
        assert!(
            e.contains(&format!(
                "`{name}`, which my runner does not know; it knows mock, claude, codex, gemini, opencode"
            )),
            "{e}"
        );
    }

    #[rstest]
    #[case::an_answer("all done", false, json!({"as": "a1", "closes": "t1", "text": "all done"}))]
    #[case::nothing_said(" \n", false, json!({"as": "a1", "closes": "t1", "text": "(no reply)"}))]
    #[case::stopped_partway("half wa", true, json!({"as": "a1", "closes": "t1", "text": "half wa", "stopped": true}))]
    #[case::stopped_before_saying_anything("", true, json!({"as": "a1", "closes": "t1", "text": "(Stopped.)", "stopped": true}))]
    fn the_closing_reply(#[case] full: &str, #[case] stopped: bool, #[case] want: Value) {
        assert_eq!(closing("a1", "t1", full.into(), stopped), want);
    }

    fn hosted() -> Hosted {
        let api = Client::new("", "", None);
        let conf = Conf::new(None, Settings::default(), vec![], Some(PathBuf::new())).unwrap();
        let setup = Setup {
            renews: false,
            conf: Arc::new(conf),
            changed: Arc::default(),
            shared: Arc::default(),
            names: Arc::default(),
            answers: Arc::default(),
            owner: Arc::default(),
            takes_answers: Arc::default(),
            people: Arc::default(),
            running: Arc::default(),
        };
        Hosted {
            api,
            setup,
            stops: watch::channel(HashSet::new()).0,
            runner: "r1".into(),
            lock: Arc::new(Lock::new().unwrap()),
            keys: mpsc::unbounded_channel().0,
            queues: HashMap::new(),
            here: HashSet::new(),
            warned: String::new(),
            waiting: false,
        }
    }

    fn changed(h: &Hosted) -> HashSet<String> {
        h.setup.changed.lock().unwrap().clone()
    }

    #[test]
    fn a_new_agent_this_runner_hosts_gets_a_queue_and_starts_fresh() {
        let mut h = hosted();
        let (id, _jobs) = h.note(&json!({"id": "a1", "handle": "fox", "runner": "r1"}), true).unwrap();
        assert_eq!((id.as_str(), h.queues.len(), h.setup.name("a1")), ("a1", 1, "fox".into()));
        assert_eq!(changed(&h), HashSet::new(), "a new agent has no session to begin again");
    }

    #[rstest]
    #[case::another_runners_agent(json!({"id": "a2", "handle": "owl", "runner": "r2"}))]
    #[case::a_person(json!({"id": "p1", "handle": "me", "runner": null}))]
    fn someone_this_runner_does_not_host_is_only_named(#[case] a: Value) {
        let mut h = hosted();
        assert!(h.note(&a, true).is_none());
        assert_eq!(
            (h.queues.len(), h.setup.name(a["id"].as_str().unwrap())),
            (0, a["handle"].as_str().unwrap().to_owned())
        );
    }

    #[test]
    fn a_hosted_agent_that_changes_begins_its_next_turn_in_a_new_session() {
        let mut h = hosted();
        let _jobs = h.note(&json!({"id": "a1", "handle": "fox", "runner": "r1"}), false);
        assert!(
            h.note(&json!({"id": "a1", "handle": "fox", "runner": "r1"}), false).is_none(),
            "the directory read again on reconnect changes nothing"
        );
        assert_eq!(changed(&h), HashSet::new());
        assert!(h.note(&json!({"id": "a1", "handle": "vixen", "runner": "r1"}), true).is_none());
        assert_eq!(
            (changed(&h), h.queues.len(), h.setup.name("a1")),
            (HashSet::from(["a1".to_owned()]), 1, "vixen".into())
        );
    }

    #[test]
    fn an_agent_that_is_moved_away_is_not_hosted_and_keeps_its_one_queue() {
        let mut h = hosted();
        let fox = |runner: &str| json!({"id": "a1", "handle": "fox", "runner": runner});
        let (_, mut jobs) = h.note(&fox("r1"), true).unwrap();
        for _ in 0..2 {
            assert!(h.note(&fox("r2"), true).is_none());
            assert_eq!((h.here.len(), h.queues.len()), (0, 1));
        }
        assert!(matches!(jobs.try_recv(), Ok(Ask::Leave)) && jobs.try_recv().is_err(), "it is told once");
        assert!(h.note(&fox("r1"), true).is_none(), "it has a worker");
        assert!(h.here.contains("a1"));
    }

    #[test]
    fn an_actor_without_an_id_or_a_handle_is_ignored() {
        let mut h = hosted();
        assert!(h.note(&json!({"handle": "fox", "runner": "r1"}), false).is_none());
        assert!(h.note(&json!({"id": "a1", "runner": "r1"}), false).is_none());
        assert_eq!((h.queues.len(), h.setup.names.lock().unwrap().len()), (0, 0));
    }

    #[rstest]
    #[case::the_journal_s_stream(Some("8:123"), Some((8, 123)), true)]
    #[case::another_stream_inherited(Some("8:123"), Some((8, 124)), false)]
    #[case::no_journal(None, Some((8, 123)), false)]
    #[case::nonsense(Some("journal"), Some((8, 123)), false)]
    #[case::stderr_unknown(Some("8:123"), None, false)]
    fn a_line_goes_untimed_only_to_the_journal_s_own_stream(
        #[case] stream: Option<&str>,
        #[case] stderr: Option<(u64, u64)>,
        #[case] journal: bool,
    ) {
        assert_eq!(on_journal(stream, stderr), journal);
    }

    #[test]
    fn a_failed_turn_is_told_in_words_and_not_in_json() {
        let refused = |message: &str| -> anyhow::Error {
            acp::Refused::new(
                "session/prompt",
                json!({"code": -32603, "data": {"service": "session"}, "message": message}),
            )
            .into()
        };
        let e = refused("Internal error: it is overloaded");
        assert_eq!(failed_text(&e), "My harness failed on this turn: it is overloaded");
        assert!(format!("{e:#}").contains("-32603"), "the log has all of it");

        let cmd = acp::known("opencode").unwrap();
        let kept = acp::Given { keys: vec![("ANTHROPIC_API_KEY".into(), "k".into())], ..Default::default() };
        let bad = || refused("Internal error: invalid x-api-key");
        let said = failed_text(&key_refused(bad(), &cmd, Some("anthropic/claude-haiku-5-5"), &kept));
        assert!(said.starts_with("My model's provider did not accept the API key"), "{said}");
        assert!(
            said.contains("`harbor key set ANTHROPIC_API_KEY`")
                && said.ends_with("What my harness said: invalid x-api-key"),
            "{said}"
        );
        let said = failed_text(&key_refused(bad(), &cmd, None, &acp::Given::default()));
        assert!(!said.contains("harbor key set"), "one it was started with is not replaced so: {said}");
        // Nor is another provider's.
        let other = acp::Given { keys: vec![("OPENROUTER_API_KEY".into(), "k".into())], ..Default::default() };
        let said = failed_text(&key_refused(bad(), &cmd, Some("anthropic/claude-haiku-5-5"), &other));
        assert!(!said.contains("harbor key set"), "{said}");

        // Claude's and codex's programs say no more than this of a key, and as much of a sign-in.
        let bare = || -> anyhow::Error {
            acp::Refused::new("session/prompt", json!({"code": -32000, "message": "Authentication required"})).into()
        };
        let cmd = acp::known("codex").unwrap();
        let kept = acp::Given { keys: vec![("CODEX_API_KEY".into(), "k".into())], ..Default::default() };
        assert!(failed_text(&key_refused(bare(), &cmd, None, &kept)).contains("`harbor key set CODEX_API_KEY`"));
        let plan = acp::Given { plan: true, ..Default::default() };
        assert!(!failed_text(&key_refused(bad(), &cmd, None, &plan)).contains("API key on"), "a sign-in is no key");

        let e = acp::Refused::new(
            "session/new",
            json!({"code": -32603, "message": "Internal error", "data": {"details": "Unknown model foo"}}),
        );
        assert_eq!(failed_text(&e.into()), "My harness failed on this turn: Unknown model foo");
    }
}
