//! `harbor setup`: this computer, made a place where an agent of the person at it lives, in one command and one sign-in.
//!
//! It signs them in, makes this computer a runner of theirs, finds a harness here that answers (Claude Code, Codex and
//! the others), keeps the runner running from their login on, and makes an agent. Each step looks first at what is so
//! already, so running it again finishes what stopped, and changes nothing where all is well.
//!
//! The runner and its agents run as the person, in the runner's sandbox: that is what lets an agent use the harness
//! they are signed in to. A server, where agents are to have a user of their own, is what `install/install.sh` makes.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use harbor_sdk::secret::write_private;
use harbor_sdk::settings::{self, Settings};
use harbor_sdk::signin::machine;
use harbor_sdk::{Client, shown};
use serde_json::{Value, json};

use crate::person::{take, take_flag};
use crate::seat::{self, explained};

const USAGE: &str = "harbor setup [--harness claude|codex|gemini|opencode] [--agent <handle>] [--computer <name>] [--no-service] [--restart]\n       and what `harbor login` takes, for someone not signed in\n       harbor setup --remove stops the runner here and keeps it from starting again";

/// What the runner is given of the environment, here and in the service: what says where things are, and nothing
/// secret. A key only this shell has would make a harness answer now and not once the service runs it.
const KEPT: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "XDG_CONFIG_HOME",
    "HARBOR_HOME",
    "HARBOR_TOKEN_STORE",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
];

/// The harnesses looked for, the likeliest first: the program people have it as, the folder it keeps its state in, and
/// the variable its key is in.
const HARNESSES: &[(&str, &str, &str)] = &[
    ("claude", ".claude", "ANTHROPIC_API_KEY"),
    ("codex", ".codex", "OPENAI_API_KEY"),
    ("gemini", ".gemini", "GEMINI_API_KEY"),
    ("opencode", ".config/opencode", ""),
];

/// Handles for a first agent, for whoever names none.
const HANDLES: &[&str] = &["fox", "otter", "heron", "owl", "badger", "wren", "lynx", "crane"];

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from).context("HOME is not set")
}

fn step(what: &str) {
    println!("\n== {what}");
}

/// The path the runner is given: this shell's, with the Node that Harbor's installer put beside it first, where there
/// was none to use. And the folder `npx` is really in: a manager of Node versions may have put it in one that lasts as
/// long as this shell.
pub fn path() -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    let has_npx = |dir: &PathBuf| dir.join("npx").is_file();
    if let Some(own) = own_node() {
        return format!("{}:{path}", own.display());
    }
    let npx = std::env::split_paths(&path).find(has_npx).and_then(|d| d.canonicalize().ok());
    match npx {
        Some(real) if !std::env::split_paths(&path).any(|dir| dir == real) => format!("{path}:{}", real.display()),
        _ => path,
    }
}

/// Where the Node is that Harbor's installer put beside this command, if it did: .../node/bin for .../bin/harbor, with
/// links followed.
fn own_node() -> Option<PathBuf> {
    let own = std::env::current_exe().ok()?.canonicalize().ok()?.parent()?.parent()?.join("node/bin");
    own.join("npx").is_file().then_some(own)
}

/// What the service is given of this environment.
fn environment() -> Vec<(String, String)> {
    let kept = KEPT.iter().filter_map(|n| Some(((*n).to_owned(), std::env::var(n).ok()?)));
    kept.chain([("PATH".to_owned(), path())]).collect()
}

/// A command with what the service will have, and nothing else.
fn as_service(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.env_clear().envs(environment());
    command
}

fn on_path(program: &str) -> bool {
    std::env::split_paths(&path()).any(|dir| dir.join(program).is_file())
}

pub async fn setup(mut args: Vec<String>, runner: Option<PathBuf>) -> Result<()> {
    if cfg!(windows) {
        bail!(
            "`harbor setup` is for a Mac or Linux for now. On Windows, install.ps1 makes a computer a runner: https://harbor.town/docs"
        );
    }
    if harbor_sdk::secret::inside() {
        bail!("this was started inside the agents' sandbox, where nothing is set up");
    }
    if take_flag(&mut args, "--remove") {
        if !args.is_empty() {
            bail!("{USAGE}");
        }
        return remove();
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    for flag in ["--harness", "--agent", "--computer"] {
        let after = args.iter().position(|a| a == flag).map(|i| args.get(i + 1));
        if after.is_some_and(|value| value.is_none_or(|v| v.is_empty() || v.starts_with('-'))) {
            bail!("{flag} is to be followed by a name\n{USAGE}");
        }
    }
    let [harness, agent, computer] = ["--harness", "--agent", "--computer"].map(|flag| take(&mut args, flag));
    let no_service = take_flag(&mut args, "--no-service");
    // For the installer, which has just put another version in the place of the one that is running.
    let restart = take_flag(&mut args, "--restart");
    let runner = runner.context("there is no runner beside this command. To install it: https://harbor.town/docs")?;
    if run(Command::new("id").arg("-u"))?.trim() == "0" {
        bail!(
            "run this as yourself, not as root: the agents here run as whoever sets them up. For a server, where they are to have a user of their own, use the installer: https://harbor.town/docs"
        );
    }
    can_run_agents(&runner)?;
    // Harbor's installer leaves this where harbor was only for trying it. From here on the computer hosts agents, and an
    // update is to look after its runner too.
    let only = runner.parent().and_then(Path::parent).map(|place| place.join("only-harbor"));
    if let Some(only) = only.filter(|file| file.exists()) {
        std::fs::remove_file(only).context("could not write down that this computer hosts agents")?;
    }

    step("Signing in");
    // It says so where they are signed in already, and signs them in anew, in the same place, where that has ended.
    if !args.iter().any(|a| a == "--url")
        && let Some(before) = seat::signed_in().unwrap_or_default()
    {
        let new = args.iter().any(|a| a == "--organization");
        let mut again = |flag: &str, value: &Value| {
            if let Some(value) = value.as_str().filter(|_| !args.iter().any(|a| a == flag)) {
                args.extend([flag.to_owned(), value.to_owned()]);
            }
        };
        // What 0.4.2 and before kept has only its name. Someone who names a new one does not mean the one before.
        if !new {
            again("--org", if before["org_id"].is_string() { &before["org_id"] } else { &before["org"] });
        }
        if !before["url"].as_str().is_some_and(harbor_sdk::signin::is_harbors) {
            again("--url", &before["url"]);
        }
    }
    seat::login(args).await?;
    let me = seat::signed_in()?.context("you are not signed in")?;
    let text = |key: &str| me[key].as_str().unwrap_or_default();
    let api = Client::new(text("url"), text("person_token"), None);
    let who = api.get("/v1/me").await.map_err(explained)?;

    step("This computer");
    let (id, shared) = this_computer(&api, &runner, &who, computer).await?;

    step("What the agent runs on");
    let harness = answering(&runner, harness, shared)?;

    step("Keeping it running");
    let connected = here(&api, &id).await?;
    if no_service {
        println!("Not asked to. Start it with: harbor runner run");
    } else if connected && !ours() {
        println!("Something runs it here already, such as the Harbor app, so nothing was added");
    } else if connected && !restart && keeps_on(&runner) {
        // Starting it again would end the turns it is in the middle of.
        println!("It is connected, and starts when you sign in to this computer");
    } else {
        let file = write_service(&runner)?;
        stop()?;
        // The one that was stopped is not to be taken for the one about to start.
        wait_until(&api, &id, false, Duration::from_secs(10)).await?;
        start(&file)?;
        if !wait_until(&api, &id, true, Duration::from_secs(45)).await? {
            bail!("the runner was started and has not connected. It says why in: {}", log_line()?);
        }
        println!("It is connected, and starts when you sign in to this computer");
    }

    step("Your agent");
    let (handle, its_own) = first_agent(&api, &id, agent).await?;
    println!(
        "@{handle} lives here, on {}. Talk to it:\n\n  harbor chat {handle}\n\nor ask it one thing, from anywhere you are signed in:\n\n  harbor ask {handle} \"what can you do?\"",
        its_own.unwrap_or(harness)
    );
    Ok(())
}

/// Run a command to its end, for what it printed.
fn run(command: &mut Command) -> Result<String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let out = command.stdin(Stdio::null()).output().with_context(|| format!("could not start {name}"))?;
    if !out.status.success() {
        bail!("{name}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Whether this computer has what the runner needs to run any agent, said before anything is made.
fn can_run_agents(runner: &Path) -> Result<()> {
    let said = run(as_service(runner).args(["--version", "--json"]))?;
    let said: Value = serde_json::from_str(&said).context("the runner did not say what it is")?;
    match said["sandbox"].as_str() {
        Some("none") | None => bail!(
            "agents run in a sandbox, and on Linux that is bubblewrap, which is not here. Install it (sudo apt install bubblewrap, or sudo dnf install bubblewrap) and run this again"
        ),
        Some("bubblewrap") => {
            run(as_service(Path::new("bwrap")).args(harbor_sdk::settings::TRIES_BUBBLEWRAP)).context(
                "the sandbox agents run in does not start here. Ubuntu 24.04 and later keep it from starting until it has an AppArmor profile: https://harbor.town/docs",
            )?;
        }
        Some(_) => {}
    }
    Ok(())
}

/// The runner this computer is, made if it is none yet: its id, and whether everyone in the organization asks it.
async fn this_computer(api: &Client, runner: &Path, who: &Value, name: Option<String>) -> Result<(String, bool)> {
    let file = settings::default_file();
    let settings = match Settings::load(&file) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => return Err(e).with_context(|| file.display().to_string()),
    };
    let all = runners(api).await?;
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    if let Some(id) = settings.runner {
        let org = settings.org.unwrap_or_default();
        let here = settings.url.trim_end_matches('/') == api.url();
        // Found by its id: the org may have another name since this was kept.
        let Some(it) = all.iter().find(|r| here && r["id"] == id.as_str()) else {
            bail!(
                "this computer hosts agents for {org}, at {}, and is not one of the computers where you are signed in, or was removed there. `harbor runner logout`, then run this again to have it host yours here",
                settings.url
            );
        };
        if !it["owner"].is_null() && it["owner"] != who["person"]["id"] {
            bail!("this computer is someone else's in {org}. `harbor runner logout` first, to make it yours");
        }
        println!("{} is a computer of yours", shown(&text(&it["name"])));
        if name.is_some_and(|n| it["name"] != n.as_str()) {
            println!("It has that name already, and keeps it");
        }
        // One that is nobody's is everyone's to ask, and is run as one that is shared.
        return Ok((id, it["owner"].is_null() || it["open_to_org"] == true));
    }
    let taken = |name: &str| all.iter().any(|r| r["name"] == name);
    // One asked for by name is not quietly called something else.
    let name = name.unwrap_or_else(|| {
        let own = machine();
        let numbered = (2..100).map(|n| format!("{own}-{n}"));
        std::iter::once(own.clone()).chain(numbered).find(|n| !taken(n)).unwrap_or(own)
    });
    let made = api.post_once("/v1/runners", &json!({"name": name})).await.map_err(explained)?;
    let (id, token) = (made["id"].as_str().unwrap_or_default(), made["token"].as_str().unwrap_or_default());
    // The runner keeps its own token, where it alone looks for it. It is on no command line.
    let mut login = as_service(runner)
        .args(["login", "--url", api.url(), "--token-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not start the runner")?;
    // One that ended without reading it says why below.
    let _ = login.stdin.take().context("the runner's input")?.write_all(token.as_bytes());
    let out = login.wait_with_output()?;
    if !out.status.success() {
        let _ = api.post(&format!("/v1/runners/{id}/remove"), &json!({})).await;
        bail!("the runner could not be signed in: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    println!("{} is now a computer of yours", shown(&name));
    Ok((id.to_owned(), false))
}

async fn runners(api: &Client) -> Result<Vec<Value>> {
    Ok(api.get("/v1/runners").await.map_err(explained)?["runners"].as_array().cloned().unwrap_or_default())
}

async fn here(api: &Client, id: &str) -> Result<bool> {
    Ok(runners(api).await?.iter().any(|r| r["id"] == id && r["here"] == true))
}

/// A harness that answers a question from inside the sandbox, as the service will start it. It is set as the runner's
/// own, for its agents that name none.
fn answering(runner: &Path, named: Option<String>, shared: bool) -> Result<String> {
    let home = home()?;
    let kept = run(as_service(runner).args(["key", "list", "--json"])).unwrap_or_default();
    // What was chosen before is asked first, so running this again does not change it.
    let settings = Settings::load(&settings::default_file()).unwrap_or_default();
    let before = settings.harness;
    let named_one = named.is_some();
    let mut candidates: Vec<String> = match named {
        Some(name) => vec![name],
        None => HARNESSES
            .iter()
            .filter(|(name, folder, _)| on_path(name) || home.join(folder).is_dir() || keeps(&kept, name))
            .map(|(name, ..)| (*name).to_owned())
            .collect(),
    };
    // Claude is what the settings name when nobody chose, so by itself that is no sign of it here.
    if !named_one && before != Settings::default().harness && !candidates.contains(&before) {
        candidates.push(before.clone());
    }
    candidates.sort_by_key(|c| *c != before);
    if candidates.is_empty() {
        bail!(
            "there is nothing here for an agent to run on. Install Claude Code (https://claude.com/claude-code) or Codex and sign in to it, or give an API key: harbor runner key set claude. Then run this again"
        );
    }
    if !on_path("npx") && candidates.iter().any(|c| HARNESSES.iter().any(|(name, ..)| name == c)) {
        bail!(
            "agents need Node, and npx is not here. Install Node (https://nodejs.org) and run this again, or have Harbor's installer bring it: curl -fsSL https://harbor.town/install/runner | sh"
        );
    }
    let mut why = Vec::new();
    for name in candidates {
        let known = HARNESSES.iter().find(|(known, ..)| *known == name);
        println!("Asking {name} for one word, to see that it answers. The first time it is downloaded...");
        let folder = tempfile::tempdir().context("a folder to try it in")?;
        let tried = as_service(runner)
            .args(["probe", &name, "--sandbox", "--timeout", "240"])
            // As one everyone asks is run: on an API key and nothing else.
            .args(shared.then_some("--shared"))
            // The model chosen for it is part of what is to answer. One chosen for another harness is not its.
            .args(settings.model.iter().filter(|_| name == before).flat_map(|m| ["--model", m]))
            .current_dir(folder.path())
            // What the harness itself says, for when it ends without an answer.
            .env("RUNNER_HARNESS_STDERR", "1")
            .stdin(Stdio::null())
            .output()
            .context("could not start the runner")?;
        if tried.status.success() {
            if name != before {
                run(as_service(runner).args(["config", "set", "harness", &name]))?;
                if let Some(model) = &settings.model {
                    run(as_service(runner).args(["config", "set", "model", ""]))?;
                    println!("The model {} was {before}'s, so {name} is left to choose its own", shown(model));
                }
            }
            println!("{name} answers");
            return Ok(name);
        }
        let said = String::from_utf8_lossy(&tried.stdout).into_owned();
        let failed = said.lines().find_map(|l| l.trim().strip_prefix("FAILED")).unwrap_or("it gave no reason").trim();
        let mut line = format!("{name}: {}", shown(failed));
        // The first line that speaks of an error, else the last: what follows an error is where in its program it was.
        let own = String::from_utf8_lossy(&tried.stderr).into_owned();
        let mut own = own.lines().map(str::trim).filter(|l| !l.is_empty());
        if let Some(own) = own.clone().find(|l| l.to_lowercase().contains("error")).or_else(|| own.next_back()) {
            line += &format!("\n  It said: {}", shown(&own.chars().take(300).collect::<String>()));
        }
        if let Some((_, _, key)) = known
            && !key.is_empty()
            && std::env::var_os(key).is_some_and(|v| !v.is_empty())
        {
            line += &format!(
                "\n  {key} is set in this shell alone, which the runner will not have. To keep it on this computer:\n  printf %s \"${key}\" | harbor runner key set {name}"
            );
        } else if known.is_some() {
            line += &format!(
                "\n  To sign it in: harbor runner sign-in {name}. Or give it an API key: harbor runner key set {name}"
            );
        }
        why.push(line);
    }
    bail!("nothing here answered. Put one of these right and run this again:\n\n{}", why.join("\n\n"))
}

/// Whether `harbor runner key list --json` names a kept key for this harness.
fn keeps(listed: &str, harness: &str) -> bool {
    let listed: Value = serde_json::from_str(listed).unwrap_or(Value::Null);
    listed["harnesses"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|h| h["harness"] == harness && h["kept"].as_array().is_some_and(|kept| !kept.is_empty()))
}

/// The agent that lives here, made if there is none: its handle, and the harness it names for itself, if it does.
async fn first_agent(api: &Client, runner: &str, named: Option<String>) -> Result<(String, Option<String>)> {
    let dir = api.get("/v1/directory").await.map_err(explained)?;
    let actors = dir["actors"].as_array().cloned().unwrap_or_default();
    let named = named.map(|n| n.trim_start_matches('@').to_owned());
    let handle = |a: &Value| a["handle"].as_str().unwrap_or_default().to_owned();
    let mut living =
        actors.iter().filter(|a| a["kind"] == "agent" && a["runner"] == runner && a["removed_at"].is_null());
    if let Some(it) = living.find(|a| named.as_ref().is_none_or(|n| harbor_sdk::means(n, &a["id"], &a["handle"]))) {
        return Ok((handle(it), it["harness"].as_str().map(shown)));
    }
    let taken = |h: &str| actors.iter().any(|a| a["handle"] == h);
    let handle = match named {
        Some(n) if taken(&n) => bail!("there is someone called @{n} already: say another with --agent"),
        Some(n) => n,
        None => HANDLES
            .iter()
            .map(|h| (*h).to_owned())
            .chain((2..100).map(|n| format!("fox-{n}")))
            .find(|h| !taken(h))
            .context("say what to call your agent with --agent")?,
    };
    let agent = json!({"handle": handle, "name": handle, "runner": runner, "instructions": ""});
    api.post("/v1/agents", &agent).await.map_err(explained)?;
    Ok((handle, None))
}

/// Wait for the runner to be connected, or not to be. False if it did not come to that in time.
async fn wait_until(api: &Client, id: &str, connected: bool, most: Duration) -> Result<bool> {
    let since = Instant::now();
    while here(api, id).await? != connected {
        if since.elapsed() > most {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Ok(true)
}

const LABEL: &str = "town.harbor.runner";
const UNIT: &str = "harbor-runner.service";

/// The file that has this computer start the runner: a launch agent on a Mac, a user's unit of systemd on Linux.
fn service_file() -> Result<PathBuf> {
    let home = home()?;
    if cfg!(target_os = "macos") {
        return Ok(home.join("Library/LaunchAgents").join(format!("{LABEL}.plist")));
    }
    // Where systemd looks, which it settled as they signed in: a variable this shell alone has does not move it.
    let its = run(Command::new("systemctl").args(["--user", "show-environment"])).unwrap_or_default();
    let config = its.lines().find_map(|l| l.strip_prefix("XDG_CONFIG_HOME=")).filter(|p| p.starts_with('/'));
    Ok(config.map_or_else(|| home.join(".config"), PathBuf::from).join("systemd/user").join(UNIT))
}

/// Whether the runner here is one this command keeps running.
fn ours() -> bool {
    service_file().is_ok_and(|f| f.is_file())
}

/// What the path is between in the service's file.
const PATH_IS: (&str, &str) =
    if cfg!(target_os = "macos") { ("<key>PATH</key><string>", "</string>") } else { ("Environment=\"PATH=", "\"\n") };

/// The path in the service's file.
fn service_path(text: &str) -> String {
    let path = between(text, PATH_IS.0, PATH_IS.1);
    if cfg!(target_os = "macos") { path.replace("&amp;", "&") } else { path.replace("%%", "%") }
}

/// The oldest Node that every agent's program runs on: Claude's asks for it. `install/computer.sh` goes by the same.
const OLDEST_NODE: u32 = 22;

/// Whether the Node in this folder is new enough, and has the npx that starts the agents' programs.
fn good_node(dir: &Path) -> bool {
    let said = || run(Command::new(dir.join("node")).arg("--version")).ok();
    let major = |v: String| v.trim().strip_prefix('v')?.split('.').next()?.parse::<u32>().ok();
    dir.join("npx").is_file() && said().and_then(major).is_some_and(|major| major >= OLDEST_NODE)
}

/// Where the Node is that a service with this path should find first: Harbor's own, or else, where the one it finds is
/// too old, one of this shell's that is not.
fn newer_node(path: &str) -> Option<PathBuf> {
    if let Some(own) = own_node() {
        return Some(own);
    }
    let finds = std::env::split_paths(path).find(|dir| dir.join("node").is_file());
    if finds.is_some_and(|dir| good_node(&dir)) {
        return None;
    }
    let here = std::env::var("PATH").unwrap_or_default();
    // Where it really is, as `path` says.
    std::env::split_paths(&here).find(|dir| good_node(dir))?.canonicalize().ok()
}

/// The service's file with this folder first on its path, and nothing else of it changed. None where it is already.
fn led_by(text: &str, folder: &Path) -> Option<String> {
    let folder = folder.display().to_string();
    // As `plist` and `unit` write it.
    let folder = if cfg!(target_os = "macos") {
        xml(&folder)
    } else {
        let whole = quoted(&folder);
        whole[1..whole.len() - 1].to_owned()
    };
    let led = format!("{}{folder}:", PATH_IS.0);
    (!text.contains(&led)).then(|| text.replacen(PATH_IS.0, &led, 1))
}

/// Whether the service there is starts this runner, and still finds what an agent needs. What else this shell has is
/// not looked at: another terminal's path is another, and the one the service has is as good.
fn keeps_on(runner: &Path) -> bool {
    let Ok(text) = service_file().and_then(|f| Ok(std::fs::read_to_string(f)?)) else { return false };
    let config = settings::default_file();
    let starts = if cfg!(target_os = "macos") { program_line(runner, &config) } else { exec_line(runner, &config) };
    let path = service_path(&text);
    text.contains(&starts) && std::env::split_paths(&path).any(|dir| dir.join("npx").is_file())
}

fn between<'a>(text: &'a str, before: &str, after: &str) -> &'a str {
    text.split_once(before).and_then(|(_, rest)| rest.split_once(after)).map_or("", |(it, _)| it)
}

fn log_file() -> Result<PathBuf> {
    Ok(home()?.join("Library/Logs/Harbor/runner.log"))
}

fn log_line() -> Result<String> {
    Ok(if cfg!(target_os = "macos") {
        log_file()?.display().to_string()
    } else {
        format!("journalctl --user -u {UNIT}")
    })
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Inside double quotes systemd reads a backslash, a quote and a percent sign as its own.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%"))
}

// In both the settings are named, or a `.harbor.json` in the folder it is started in would make it a developer's runner.

/// What launchd starts. It can tell a clean end from another and no more, so the runner is to end cleanly when its
/// sign-in is refused: starting it again changes nothing until it is signed in anew.
fn program_line(runner: &Path, config: &Path) -> String {
    let [runner, config] = [runner, config].map(|p| xml(&p.to_string_lossy()));
    format!(
        "<key>ProgramArguments</key><array><string>{runner}</string><string>run</string><string>--config</string><string>{config}</string><string>--refused-is-done</string></array>"
    )
}

/// What systemd starts. In a command a dollar sign is its own too.
fn exec_line(runner: &Path, config: &Path) -> String {
    let [runner, config] = [runner, config].map(|p| quoted(&p.to_string_lossy()).replace('$', "$$"));
    format!("ExecStart={runner} run --config {config}\n")
}

fn plist(runner: &Path, config: &Path, env: &[(String, String)], log: &Path) -> String {
    let vars: String =
        env.iter().map(|(k, v)| format!("    <key>{}</key><string>{}</string>\n", xml(k), xml(v))).collect();
    let (starts, log) = (program_line(runner, config), xml(&log.to_string_lossy()));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  {starts}
  <key>EnvironmentVariables</key><dict>
{vars}  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>30</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#
    )
}

fn unit(runner: &Path, config: &Path, env: &[(String, String)]) -> String {
    let vars: String = env.iter().map(|(k, v)| format!("Environment={}\n", quoted(&format!("{k}={v}")))).collect();
    let starts = exec_line(runner, config);
    format!(
        "[Unit]\nDescription=Harbor runner\n\n[Service]\n{vars}{starts}Restart=always\nRestartSec=5\n# Its sign-in was refused: starting it again changes nothing until it is signed in anew.\nRestartPreventExitStatus=77\n# Without this, one harness out of memory takes the runner and every other agent's turn with it.\nOOMPolicy=continue\n\n[Install]\nWantedBy=default.target\n"
    )
}

/// Write what has this computer start the runner, and give where it is.
fn write_service(runner: &Path) -> Result<PathBuf> {
    let env = environment();
    if env.iter().any(|(_, v)| v.contains(['\n', '\r'])) {
        bail!("a variable of this shell has a line break in it, which a service cannot be given");
    }
    let mac = cfg!(target_os = "macos");
    if !mac && run(Command::new("systemctl").args(["--user", "show-environment"])).is_err() {
        bail!(
            "this computer has no systemd for you to start the runner with. Start it yourself with `harbor runner run`, and give --no-service here"
        );
    }
    let config = settings::default_file();
    let text = if mac {
        let log = log_file()?;
        std::fs::create_dir_all(log.parent().context("the log's folder")?)?;
        plist(runner, &config, &env, &log)
    } else {
        unit(runner, &config, &env)
    };
    let file = service_file()?;
    std::fs::create_dir_all(file.parent().context("the service's folder")?)?;
    write_private(&file, &text).with_context(|| format!("could not write {}", file.display()))?;
    Ok(file)
}

/// The person's own part of launchd.
fn domain() -> Result<String> {
    Ok(format!("gui/{}", run(Command::new("id").arg("-u"))?.trim()))
}

/// Stop the runner this computer keeps running, if it does.
fn stop() -> Result<()> {
    if cfg!(target_os = "macos") {
        let job = format!("{}/{LABEL}", domain()?);
        if run(Command::new("launchctl").args(["print", &job])).is_ok() {
            run(Command::new("launchctl").args(["bootout", &job]))?;
        }
    } else {
        run(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
        run(Command::new("systemctl").args(["--user", "stop", UNIT]))?;
    }
    Ok(())
}

/// Start it now, and whenever the person signs in to this computer.
fn start(file: &Path) -> Result<()> {
    if cfg!(target_os = "macos") {
        let domain = domain()?;
        // One that was just taken out is still going for a moment, and is refused until it has gone.
        let since = Instant::now();
        while let Err(e) = run(Command::new("launchctl").arg("bootstrap").arg(&domain).arg(file)) {
            if since.elapsed() > Duration::from_secs(15) {
                return Err(e.context("macOS would not start the runner"));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    } else {
        run(Command::new("systemctl").args(["--user", "enable", "-q", "--now", UNIT]))?;
        // Without this it stops when they sign out, as on a server reached by ssh.
        if run(Command::new("loginctl").arg("enable-linger")).is_err() {
            println!(
                "It stops when you sign out of this computer. To keep it running: sudo loginctl enable-linger \"$USER\""
            );
        }
    }
    Ok(())
}

/// Have the runner this command keeps running here start anew, after an update put another in its place. Where the
/// Harbor app or the person starts it, that is left to them.
pub async fn start_again(runner: Option<PathBuf>) -> Result<()> {
    let runner = runner.context("there is no runner beside this command")?;
    // The installer's note to itself that a new program waits to be started.
    let waits = runner.parent().and_then(Path::parent).map(|place| place.join("restart"));
    let done = || waits.iter().for_each(|note| drop(std::fs::remove_file(note)));
    if !ours() {
        println!("`harbor setup` keeps no runner running here. If you start it yourself, stop it and start it again");
        done();
        return Ok(());
    }
    // The service from before is kept while it still does: what it was given of its shell may not be in this one.
    let file = if keeps_on(&runner) { service_file()? } else { write_service(&runner)? };
    // But the Node it finds may be too old by now for the agents' programs, and a newer one be here.
    let text = std::fs::read_to_string(&file)?;
    if let Some(node) = newer_node(&service_path(&text))
        && let Some(text) = led_by(&text, &node)
    {
        write_private(&file, &text).with_context(|| format!("could not write {}", file.display()))?;
    }
    stop()?;
    // Whoever is signed in here can be told when it is back. A computer whose person signed out runs on all the same.
    let id = Settings::load(&settings::default_file()).ok().and_then(|s| s.runner);
    let api = seat::signed_in()
        .unwrap_or_default()
        .and_then(|me| Some(Client::new(me["url"].as_str()?, me["person_token"].as_str()?, None)));
    let watched = match (api, id) {
        (Some(api), Some(id)) if here(&api, &id).await.is_ok() => Some((api, id)),
        _ => None,
    };
    if let Some((api, id)) = &watched {
        // The one that was stopped is not to be taken for the one about to start. A switchboard that cannot say just now is
        // no reason to leave it stopped.
        let _ = wait_until(api, id, false, Duration::from_secs(10)).await;
    }
    start(&file)?;
    match &watched {
        Some((api, id)) if !matches!(wait_until(api, id, true, Duration::from_secs(45)).await, Ok(true)) => {
            bail!("the runner was started and has not been seen to connect. What it says is in: {}", log_line()?)
        }
        Some(_) => println!("The runner is started and connected"),
        None => println!("The runner is started. What it says is in: {}", log_line()?),
    }
    done();
    Ok(())
}

/// `harbor setup --remove`: stop it here, and leave everything else.
fn remove() -> Result<()> {
    let file = service_file()?;
    if !file.is_file() {
        bail!("`harbor setup` keeps no runner running here");
    }
    stop()?;
    if !cfg!(target_os = "macos") {
        run(Command::new("systemctl").args(["--user", "disable", "-q", UNIT]))?;
    }
    std::fs::remove_file(&file).with_context(|| format!("could not remove {}", file.display()))?;
    println!(
        "The runner here is stopped and does not start again. Its agents stay, and wait for it: `harbor setup` starts it again, and `harbor runner logout` with `harbor computer remove <name>` takes this computer away"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pretty_assertions::assert_eq;

    use super::{keeps, led_by, plist, unit};

    #[test]
    fn a_unit_says_what_it_is_given_whatever_is_in_it() {
        let env = [("PATH".to_owned(), r#"/a b:/c"d:/100%:/e\f"#.to_owned())];
        let unit = unit(Path::new("/opt/a $b/runner"), Path::new("/c/runner.toml"), &env);
        assert!(unit.contains(r#"Environment="PATH=/a b:/c\"d:/100%%:/e\\f""#), "{unit}");
        assert!(unit.contains(r#"ExecStart="/opt/a $$b/runner" run --config "/c/runner.toml""#), "{unit}");
    }

    #[test]
    fn a_launch_agent_is_xml_whatever_is_in_it() {
        let env = [("PATH".to_owned(), "/a&b:/<c>".to_owned())];
        let plist = plist(Path::new("/x&y/runner"), Path::new("/c"), &env, Path::new("/log"));
        assert!(plist.contains("<key>PATH</key><string>/a&amp;b:/&lt;c&gt;</string>"), "{plist}");
        assert!(plist.contains("<string>/x&amp;y/runner</string><string>run</string>"), "{plist}");
    }

    #[test]
    fn a_node_that_an_update_brought_comes_first_for_the_service_there_is() {
        let (program, config) = (Path::new("/h/bin/runner"), Path::new("/c/runner.toml"));
        let file = |path: &str| {
            let env = [("HTTPS_PROXY".to_owned(), "http://p".to_owned()), ("PATH".to_owned(), path.to_owned())];
            if cfg!(target_os = "macos") {
                plist(program, config, &env, Path::new("/log"))
            } else {
                unit(program, config, &env)
            }
        };
        let now = led_by(&file("/old/node:/bin"), Path::new("/a&b 100%/node/bin")).unwrap();
        assert_eq!(now, file("/a&b 100%/node/bin:/old/node:/bin"));
        assert_eq!(led_by(&now, Path::new("/a&b 100%/node/bin")), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_node_is_good_from_22_on_and_with_npx() {
        use std::os::unix::fs::PermissionsExt;

        use super::{good_node, newer_node};
        let all = tempfile::tempdir().unwrap();
        let node = |name: &str, says: &str| {
            let dir = all.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("node"), format!("#!/bin/sh\necho {says}\n")).unwrap();
            std::fs::set_permissions(dir.join("node"), PermissionsExt::from_mode(0o755)).unwrap();
            dir
        };
        let [old, new, bare] = [node("old", "v20.19.0"), node("new", "v22.1.0"), node("bare", "v24.0.0")];
        for dir in [&old, &new] {
            std::fs::write(dir.join("npx"), "").unwrap();
        }
        assert_eq!([&old, &new, &bare].map(|dir| good_node(dir)), [false, true, false]);
        // A service that finds a good one first is left alone, whatever is behind it.
        assert_eq!(newer_node(&format!("{}:{}", new.display(), old.display())), None);
    }

    #[test]
    fn a_harness_with_a_kept_key_is_known_by_the_runners_list() {
        let listed = r#"{"harnesses": [{"harness": "claude", "kept": ["ANTHROPIC_API_KEY"]}, {"harness": "codex", "kept": []}]}"#;
        assert_eq!([keeps(listed, "claude"), keeps(listed, "codex"), keeps("", "claude")], [true, false, false]);
    }
}
