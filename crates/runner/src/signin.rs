//! `harbor runner sign-in`: signing a harness in to whoever serves its models, by the ways the harness itself offers.
//!
//! The runner knows no provider's sign-in. It starts the harness, reads the `authMethods` it answers `initialize`
//! with, and does the one asked for, as an editor that speaks the Agent Client Protocol does. The harness keeps what
//! comes of it in its own folder, or the keychain; the runner never sees it. A harness signed in so is what an agent
//! runs on when the runner has no key for it (`keys`).
//!
//! The harness is started outside the sandbox agents are kept in, by the person at the machine, since a sign-in is
//! written where the sandbox lets nothing be written.

use std::io::IsTerminal;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::acp::{self, Given, Harness};
use crate::procs;

/// How long a harness has to start and answer `initialize`: the first run of one downloads it.
const STARTS_IN: Duration = Duration::from_secs(180);

/// One way a harness offers to be signed in.
#[derive(Debug, PartialEq)]
struct Method {
    id: String,
    name: String,
    description: String,
    how: How,
}

#[derive(Debug, PartialEq)]
enum How {
    /// The harness does it when asked to `authenticate`: it opens a browser and waits for the answer.
    Itself,
    /// A login command of the harness's own, run for it.
    Command(Vec<String>),
    /// An API key, which is `harbor runner key`'s to keep.
    Key,
    /// Something the runner does not do: a gateway to set up.
    Other,
}

impl Method {
    fn kind(&self) -> &'static str {
        match self.how {
            How::Itself => "sign-in",
            How::Command(_) => "command",
            How::Key => "key",
            How::Other => "other",
        }
    }
}

/// Gemini's sign-in with Google, by the id it gives it. It names it for everyone, and Google has taken it from
/// business accounts alone since June 18, 2026, so what a person reads of it is ours.
const GOOGLE: (&str, &str, &str) = (
    "oauth-personal",
    "Google, for business accounts",
    "For Gemini Code Assist Standard or Enterprise. Any other Google account needs an API key",
);

/// The ways a harness started as `cmd` said it can be signed in, from its answer to `initialize`.
fn methods(info: &Value, cmd: &[String]) -> Vec<Method> {
    let text = |v: &Value| v.as_str().unwrap_or_default().trim().to_owned();
    let words = |v: &Value| -> Vec<String> {
        v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
    };
    info["authMethods"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["id"].is_string())
        .map(|m| {
            let (id, mut name, mut description) = (text(&m["id"]), text(&m["name"]), text(&m["description"]));
            if id == GOOGLE.0 {
                (name, description) = (GOOGLE.1.to_owned(), GOOGLE.2.to_owned());
            }
            let terminal = &m["_meta"]["terminal-auth"];
            // A key by its id, when the harness does not mark it as one. What it is described as is not gone by:
            // a sign-in may well say that it needs no API key.
            let says_key = id.to_lowercase().replace(['-', '_'], " ").contains("api key");
            let how = if let Some(program) = terminal["command"].as_str() {
                How::Command(program_of(program, cmd).into_iter().chain(words(&terminal["args"])).collect())
            } else if m["type"] == "terminal" {
                // Without a command of its own, it is the harness's with these words after it.
                How::Command(cmd.iter().cloned().chain(words(&m["args"])).collect())
            } else if m["_meta"]["gateway"].is_object() || id.to_lowercase().contains("vertex") {
                // Vertex AI is set up with Google Cloud's own tools: the runner keeps no key for it.
                How::Other
            } else if m["_meta"]["api-key"].is_object() || m["type"] == "env_var" || says_key {
                How::Key
            } else {
                How::Itself
            };
            Method { id, name, description, how }
        })
        .collect()
}

/// How to run `program`, which a harness named as its login command. One given by a path is run as it is. A bare
/// name is a program of the harness's own package, and may be nowhere on the path when the harness is run with `npx`:
/// it is run from that package, as the harness is.
fn program_of(program: &str, cmd: &[String]) -> Vec<String> {
    let package = cmd.iter().skip(1).find(|word| !word.starts_with('-'));
    match package {
        Some(package) if cmd[0] == "npx" && !program.contains(['/', '\\']) => {
            ["npx", "-y", "-p", package, program].map(str::to_owned).to_vec()
        }
        _ => vec![program.to_owned()],
    }
}

/// `harbor runner sign-in HARNESS [--list] [METHOD]`. `parent_pipe` is as for `harbor runner run`: the program that started this
/// one holds its standard input, and closing it stops the sign-in.
pub async fn command(words: &[String], json: bool, parent_pipe: bool) -> Result<()> {
    let (list, words): (Vec<&str>, Vec<&str>) = words.iter().map(String::as_str).partition(|w| *w == "--list");
    const USAGE: &str =
        "usage: harbor runner sign-in <harness> --list [--json] | harbor runner sign-in <harness> <method>";
    let (name, method) = match words.as_slice() {
        [name] => (*name, None),
        [name, method] if list.is_empty() && !json => (*name, Some(*method)),
        _ => bail!(USAGE),
    };
    let cmd = acp::command(name);
    if cmd.is_empty() {
        bail!(USAGE);
    }
    // `--json` asks for the list, with or without `--list`.
    let list = !list.is_empty() || json;
    let done = async {
        // No key is handed over: this is about what the harness is signed in to with none.
        let given = Given { keys: Vec::new(), plan: true, shared: false, lent: crate::keys::lent_no_more() };
        let mut harness = Harness::spawn(&cmd, &std::env::temp_dir(), &given)?;
        harness.signs_in = true;
        let info = tokio::time::timeout(STARTS_IN, harness.initialize())
            .await
            .with_context(|| format!("{name} did not answer in {} seconds", STARTS_IN.as_secs()))??;
        let methods = methods(&info, &cmd);
        let Some(id) = method else {
            if json {
                let methods: Vec<Value> = methods
                    .iter()
                    .map(|m| json!({"id": m.id, "name": m.name, "description": m.description, "kind": m.kind()}))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&json!({"harness": name, "methods": methods}))?);
                return Ok(());
            }
            for m in &methods {
                let note = match m.how {
                    How::Itself | How::Command(_) => format!("harbor runner sign-in {name} {}", m.id),
                    How::Key => "a key: harbor runner key set".to_owned(),
                    How::Other => "not done from here".to_owned(),
                };
                println!("  {:<24} {:<28} {note}", m.id, m.name);
            }
            if methods.is_empty() {
                println!("{name} offers no way to sign in.");
            }
            if !list {
                bail!("say which way to sign {name} in");
            }
            return Ok(());
        };
        let Some(method) = methods.into_iter().find(|m| m.id == id) else {
            bail!("{name} offers no `{id}`: `harbor runner sign-in {name} --list` shows what it does");
        };
        match method.how {
            How::Key => bail!("`{id}` is an API key, which the runner keeps: `harbor runner key set {name}`"),
            How::Other => bail!("`{id}` is not a sign-in the runner can do"),
            How::Itself => {
                eprintln!("Signing {name} in ({}). It opens your browser; finish there.", method.name);
                harness.request("authenticate", json!({"methodId": id}), None).await?;
            }
            How::Command(line) => {
                // The login command is the harness's own program started afresh; this copy is not needed for it.
                drop(harness);
                run(&line).await?;
            }
        }
        println!("{name} is signed in on this machine. Agents with no key for it run on that from their next task.");
        Ok(())
    };
    let ended = tokio::select! {
        ended = done => ended,
        why = procs::quit(parent_pipe) => Err(anyhow::anyhow!("the sign-in was stopped, because {why}")),
    };
    // However it ended, no harness is left waiting on a browser, holding the port the next sign-in needs.
    procs::stop_all();
    ended
}

/// Run a harness's login command to its end, as a harness is run: as the agents' user where there is one, and
/// without the runner's own secrets. At a terminal it has the terminal, to ask for what it needs. Started by a
/// program it is in a group of its own, so that it can be stopped with everything it started, and has nothing to
/// read: one that asks a question ends there, and does not wait for an answer nobody can give.
async fn run(line: &[String]) -> Result<()> {
    let mut command = tokio::process::Command::new(acp::program(&line[0]));
    command.args(&line[1..]);
    for secret in acp::SECRETS {
        command.env_remove(secret);
    }
    crate::sandbox::run_apart(&mut command)?;
    let said = || format!("`{}`", line.join(" "));
    let ok = if std::io::stdin().is_terminal() {
        // It is in the terminal's group, which Ctrl-C reaches. Stopped another way, it is killed with this.
        command.kill_on_drop(true);
        command.status().await.with_context(|| format!("could not start {}", said()))?.success()
    } else {
        procs::own_group(&mut command);
        command.stdin(std::process::Stdio::null());
        let mut child = command.spawn().with_context(|| format!("could not start {}", said()))?;
        let _group = procs::Group::of(&child);
        child.wait().await?.success()
    };
    if !ok {
        bail!("{} did not sign in", said());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn line(words: &str) -> Vec<String> {
        words.split_whitespace().map(str::to_owned).collect()
    }

    /// What the four harnesses answered `initialize` with on 2026-12-10, cut down to what is read.
    #[test]
    fn each_way_a_harness_offers_is_told_apart_by_how_it_is_done() {
        let claude = json!({"authMethods": [
            {"id": "claude-ai-login", "name": "Claude Subscription", "description": "Use Claude subscription ", "type": "terminal",
             "args": ["--cli", "auth", "login", "--claudeai"],
             "_meta": {"terminal-auth": {"command": "/usr/bin/node", "args": ["/npx/claude-agent-acp", "--cli", "auth", "login", "--claudeai"]}}},
        ]});
        let codex = json!({"authMethods": [
            {"id": "api-key", "name": "API Key", "description": "Use an API key to authenticate", "_meta": {"api-key": {"provider": "openai"}}},
            {"id": "chat-gpt", "name": "ChatGPT", "description": "Use ChatGPT to authenticate"},
        ]});
        let gemini = json!({"authMethods": [
            {"id": "oauth-personal", "name": "Log in with Google", "description": "Log in with your Google account"},
            {"id": "vertex-ai", "name": "Vertex AI", "description": "Use an API key with Vertex AI GenAI API"},
            {"id": "gateway", "name": "AI API Gateway", "description": "Use a custom AI API Gateway", "_meta": {"gateway": {"protocol": "google"}}},
        ]});
        let opencode = json!({"authMethods": [
            {"id": "opencode-login", "name": "Login with opencode", "description": "Run `opencode auth login` in the terminal",
             "_meta": {"terminal-auth": {"command": "opencode", "args": ["auth", "login"]}}},
            {"id": "plain", "name": "Its own", "type": "terminal", "args": ["login"]},
            {"name": "no id"},
        ]});
        let how = |info: &Value, cmd: &str| -> Vec<(String, How)> {
            methods(info, &line(cmd)).into_iter().map(|m| (m.id, m.how)).collect()
        };
        assert_eq!(
            how(&claude, "npx -y @agentclientprotocol/claude-agent-acp@0.113.0"),
            [(
                "claude-ai-login".to_owned(),
                How::Command(line("/usr/bin/node /npx/claude-agent-acp --cli auth login --claudeai"))
            )]
        );
        assert_eq!(how(&codex, "codex-acp"), [("api-key".to_owned(), How::Key), ("chat-gpt".to_owned(), How::Itself)]);
        assert_eq!(
            how(&gemini, "gemini --acp"),
            [
                ("oauth-personal".to_owned(), How::Itself),
                ("vertex-ai".to_owned(), How::Other),
                ("gateway".to_owned(), How::Other)
            ]
        );
        // Its own name for it promises a sign-in that Google takes from business accounts alone.
        let google = methods(&gemini, &line("gemini --acp")).remove(0);
        assert_eq!(google.name, "Google, for business accounts");
        assert!(google.description.contains("needs an API key"), "{}", google.description);
        assert_eq!(
            how(&opencode, "npx -y opencode-ai@1.19.6 acp"),
            [
                ("opencode-login".to_owned(), How::Command(line("npx -y -p opencode-ai@1.19.6 opencode auth login"))),
                ("plain".to_owned(), How::Command(line("npx -y opencode-ai@1.19.6 acp login"))),
            ]
        );
        // Not run with npx, a bare name is looked for on the path as any program is.
        assert_eq!(how(&opencode, "opencode acp")[0].1, How::Command(line("opencode auth login")));
    }
}
