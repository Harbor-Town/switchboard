//! `harbor`: the one command for everything of Harbor's on a machine, whichever of its installers put it there.
//!
//! A word after it has one owner (`harbor_sdk::commands`). A person's is done here (`person`). `harbor runner ...` is
//! handed to the runner on this machine, and the switchboard's own commands to the switchboard on this machine, in its
//! container; each is run in this program's place, so its output, its questions and its exit code are its own.
//! Where the one a word is for is not installed, it says so and how to have it.

mod acp;
mod connections;
mod org;
mod person;
mod seat;
mod setup;
mod talk;
mod trial;
mod update;

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Result, bail};
use harbor_sdk::commands::{Owner, owner};

/// Where the switchboard's installer keeps what it made. Only root can look inside, but anyone can see it is there.
const SWITCHBOARD: &str = "/opt/harbor-switchboard";
/// Where the runner's installer puts the runner.
const RUNNER: &str = if cfg!(windows) { r"C:\Program Files\Harbor\bin" } else { "/opt/harbor/bin" };
/// Where it keeps that runner's settings and token on Windows, where only administrators can look.
const WINDOWS_SETTINGS: &str = r"C:\ProgramData\Harbor";
/// The switchboard's container, as its installer names it.
const CONTAINER: &str = "harbor-switchboard-switchboard-1";

const USAGE: &str = "\
harbor <command>

Start here:
  harbor setup                               make this computer a home for an agent of yours: sign in, and talk to it

You:
  harbor login [--url <your switchboard>]    sign in, or sign up; logout, whoami
  harbor agents                              the agents you can talk to, and what each is doing
  harbor ask <agent> <text...>               ask an agent and print its answer: `git diff | harbor ask fox review this`
  harbor chat <agent>                        talk with an agent
  harbor say <person or group> <text...>     send a message; in a group, those named with an @ are asked
  harbor log <agent, person or group>        what was said
  harbor stop <agent or task>                stop what you asked an agent for; --all, others' too
  harbor acp [--agent <agent>]               Harbor in an editor that speaks ACP: the command to give the editor
  A script or a build server sets HARBOR_URL and HARBOR_TOKEN instead of signing in (`harbor token new`).

Your space:
  harbor agent <handle> [--runner <name>]    make an agent on a runner of yours
  harbor set <handle>, rename <old> <new>    change an agent
  harbor identity <agent> [<text> or -]      who an agent of yours is and what it is for; with text, change it
  harbor groups                              the groups you are in
  harbor group new|add|remove|leave <group>  make one, and change who is in it
  harbor computers                           the computers agents run on
  harbor computer add|remove <name>          the line that makes another computer yours, or take one away
  harbor key set|remove <claude, openai...>  the API key a computer of yours runs its agents on; --computer <name>
  harbor connections                         what agents here are given from outside: extensions and modules
  harbor connection add|remove|on|off|show   add one, and switch it on for an agent of yours
  harbor people, role, remove                the people in your space
  harbor invite <email>, invites             let someone in, and who was
  harbor tokens, token new|revoke, rotate    the tokens you are signed in with
  harbor account delete                      delete your own account here
  harbor tail, get <path>                    the space's events as they happen, and any API path
  harbor init, send <agent> <text...>        for a switchboard being developed on: sign in through a .harbor.json in
                                             this folder, and watch every event of a turn. Where you are signed in
                                             too, `harbor <command> --here` uses the folder's

This machine:
  harbor update [--check] [--to <version>]   bring what is Harbor's here to the newest release, settings and all

The runner on this machine, which hosts agents:
  harbor runner login|logout|run|config|key|sign-in|probe

The switchboard on this machine, for whoever runs the server (with sudo):
  harbor org add <slug> [--name <name>]      make a space
  harbor admin|member add <email>... --org <slug or id> [--bring-back]
                                             let them in; --bring-back, those who were removed too
  harbor audit export [--day <yyyy-mm-dd>]   print the audit log
  harbor telemetry show|forget               the usage report

  harbor --version";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(args) {
        eprintln!("harbor: {}", harbor_sdk::shown(&format!("{e:#}")));
        std::process::exit(1);
    }
}

fn run(args: Vec<String>) -> Result<()> {
    let Some(word) = args.first().map(String::as_str) else {
        println!("{USAGE}");
        return Ok(());
    };
    match word {
        "help" | "--help" | "-h" => println!("{USAGE}"),
        "version" | "--version" => println!("harbor {} (protocol {})", harbor_sdk::VERSION, harbor_sdk::PROTOCOL),
        _ => match owner(word) {
            Some(Owner::Person) => return person::run(args),
            Some(Owner::Runner) => {
                let Some(program) = runner() else {
                    bail!(
                        "there is no runner on this machine. To host agents here: https://harbor.town/docs. On a Mac it comes with the Harbor app"
                    );
                };
                let mut command = Command::new(&program);
                // What it starts needs Node, which may be one that only Harbor's installer knows of.
                if cfg!(unix) {
                    command.env("PATH", setup::path());
                }
                // The machine's own runner on Windows, not one of whoever types this.
                if cfg!(windows)
                    && program.starts_with(RUNNER)
                    && std::env::var_os("HARBOR_HOME").is_none_or(|home| home.is_empty())
                {
                    command.env("HARBOR_HOME", WINDOWS_SETTINGS).env("HARBOR_TOKEN_STORE", "file");
                }
                return become_(command.args(&args[1..]));
            }
            Some(Owner::Switchboard) => {
                if !folder("HARBOR_SWITCHBOARD_DIR", SWITCHBOARD).is_dir() {
                    bail!(
                        "`harbor {word}` is for the server a switchboard runs on, and there is none on this machine. To run one: https://harbor.town/docs/switchboard"
                    );
                }
                // It has one help for all its commands.
                let help = args.iter().any(|a| a == "--help" || a == "-h");
                let args = if help { vec!["--help".into()] } else { args };
                return become_(Command::new("docker").args(["exec", CONTAINER, "switchboard"]).args(args));
            }
            None => bail!("there is no command `{word}`. `harbor help` lists them"),
        },
    }
    Ok(())
}

/// One of the folders below, or the one a test names in its place.
fn folder(variable: &str, installed: &str) -> PathBuf {
    std::env::var_os(variable).map_or_else(|| installed.into(), PathBuf::from)
}

/// The runner on this machine: the one beside this program, as in its download, else where its installer puts it.
/// Never one only found on the path: another program may be called `runner`, and this may be root's.
fn runner() -> Option<PathBuf> {
    let name = format!("runner{}", std::env::consts::EXE_SUFFIX);
    let beside = std::env::current_exe().ok().and_then(|e| e.canonicalize().ok()).map(|e| e.with_file_name(&name));
    beside.into_iter().chain([folder("HARBOR_RUNNER_DIR", RUNNER).join(&name)]).find(|p| p.is_file())
}

/// Run a program in this one's place.
fn become_(command: &mut Command) -> Result<()> {
    let name = command.get_program().to_string_lossy().into_owned();
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Comes back only when it could not start.
        Err(anyhow::Error::from(command.exec()).context(format!("could not start {name}")))
    }
    #[cfg(not(unix))]
    {
        use anyhow::Context;
        let ended = command.status().with_context(|| format!("could not start {name}"))?;
        std::process::exit(ended.code().unwrap_or(1));
    }
}
