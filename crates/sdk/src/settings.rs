//! A runner's settings file: the one place that says which switchboard it signs in to, where its token is kept, how
//! its agents run, and what each may do. The runner reads it, and so does whatever sits on top of the
//! runner (its own `harbor runner config` commands, the Harbor app's settings screen): both write the same file, and a
//! running runner picks up a change within a few seconds.
//!
//! `OPTIONS` describes every setting a person can change, so a screen can draw them all without knowing them.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::secret::{Kept, write_private};

fn yes() -> bool {
    true
}

fn default_harness() -> String {
    "claude".into()
}

fn in_env() -> Kept {
    Kept::Env
}

/// What `bwrap` is given to see whether the sandbox agents run in on Linux starts here, as some systems keep it from
/// starting. `install/computer.sh` tries the same.
pub const TRIES_BUBBLEWRAP: [&str; 8] = ["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "true"];

/// The settings file's format, written in every file as `version`. It goes up when a file written by this program
/// could be misread by an older one, and a file that says a later one is refused instead of being guessed at.
/// 3 says no more where an agent works: that is always `agent_folder`. A release up to 0.5.0-rc.14 needs it said, and
/// would let an agent read everything.
pub const VERSION: u32 = 3;

fn first_version() -> u32 {
    1
}

fn no(yes: &bool) -> bool {
    !yes
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// The format of this file: see `VERSION`.
    #[serde(default = "first_version")]
    pub version: u32,
    /// The switchboard.
    #[serde(default)]
    pub url: String,
    /// The runner this file is for, as the switchboard knows it: its id and name, and its org's id and short name. The
    /// short name is for people and for naming folders: an org can be given another, and its old one can become
    /// another org's. A file made by 0.4.2 or before has no `org_id`; its org is the one that has the runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    /// Where the runner's token is kept. Never the token itself.
    #[serde(default = "in_env")]
    pub token: Kept,
    /// The harness and the model for an agent that names none of its own.
    #[serde(default = "default_harness")]
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Agents run inside the machine's sandbox: they write only in their own folder.
    #[serde(default = "yes")]
    pub sandbox: bool,
    /// Agents may use their tools without asking.
    #[serde(default = "yes")]
    pub tools: bool,
    /// The machine is kept from sleeping while a task runs.
    #[serde(default = "yes")]
    pub keep_awake: bool,
    /// The machine is also kept from sleeping between tasks, so that its agents can be asked at any time. A release up
    /// to 0.5.0 does not know of it, and leaves it out of a file that it writes.
    #[serde(default)]
    pub stay_awake: StayAwake,
    /// The API key a command line of the owner's own runs on, by its name (one of `SHARED_KEYS`). A runner shared
    /// with the org starts such a command line only once this is said; one that is a person's own does not read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_key: Option<String>,
    /// The person stopped this runner, so whatever starts it for them (the Harbor app, when it opens) leaves it
    /// stopped until they start it again. `harbor runner run` is the person starting it, and does not read this.
    #[serde(default, skip_serializing_if = "no")]
    pub stopped: bool,
    /// The agents this runner has seen, by id.
    #[serde(default)]
    pub agents: BTreeMap<String, Agent>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Agent {
    /// The agent's handle when it was last seen: only so that a person reading the file knows who this is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// What is answered when its program asks before it does something.
    #[serde(default, skip_serializing_if = "Approve::is_allow")]
    pub approve: Approve,
}

/// Who answers when an agent's program asks permission: Harbor says yes, the computer's owner is asked, or Harbor says no.
///
/// Not to be confused with the program's mode (Claude's is `auto`, where it decides most things itself). The mode is the
/// program's own, and Harbor never changes it. This blocks nothing either: what the program does not ask, it does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Approve {
    /// Yes, without asking anyone.
    #[default]
    Allow,
    /// What the computer's owner says.
    Ask,
    /// No.
    Deny,
}

impl Approve {
    fn is_allow(&self) -> bool {
        *self == Self::Allow
    }
}

impl std::str::FromStr for Approve {
    type Err = io::Error;
    fn from_str(s: &str) -> io::Result<Self> {
        match s {
            "allow" => Ok(Self::Allow),
            "ask" => Ok(Self::Ask),
            "deny" => Ok(Self::Deny),
            _ => Err(bad(format!("`{s}` is none of allow, ask and deny"))),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: VERSION,
            url: String::new(),
            runner: None,
            name: None,
            org: None,
            org_id: None,
            token: Kept::Env,
            harness: default_harness(),
            model: None,
            sandbox: true,
            tools: true,
            keep_awake: true,
            stay_awake: StayAwake::Off,
            harness_key: None,
            stopped: false,
            agents: BTreeMap::new(),
        }
    }
}

/// Harbor's one place on a computer for what agents work on and read: `~/Harbor`. `HARBOR_AGENTS` is for a machine set up
/// for the purpose, such as the runner's container image.
pub fn place() -> PathBuf {
    std::env::var_os("HARBOR_AGENTS").filter(|d| !d.is_empty()).map_or_else(|| home().join("Harbor"), PathBuf::from)
}

/// The folder agent `id` works in, and the only one: nobody chooses another. It is named by the id, which never changes
/// and is never another's.
pub fn agent_folder(id: &str) -> io::Result<PathBuf> {
    of(id, "agents")
}

/// Where agent `id` finds what a person let it read from elsewhere, as copies that it cannot change.
pub fn outside_folder(id: &str) -> io::Result<PathBuf> {
    of(id, "outside")
}

/// Where the program that agent `id` runs on keeps what is the agent's: its saved conversations first of all.
pub fn programs_folder(id: &str) -> io::Result<PathBuf> {
    of(id, "programs")
}

fn of(id: &str, kind: &str) -> io::Result<PathBuf> {
    // The switchboard gives the id, and a path in its place would have an agent work anywhere.
    match !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        true => Ok(place().join(kind).join(id)),
        false => Err(bad(format!("`{id}` is not an agent's id"))),
    }
}

/// When a machine is kept awake though nothing is asked of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StayAwake {
    /// Never.
    #[default]
    Off,
    /// While it is on mains power.
    Plugged,
    /// On its battery too.
    Always,
}

/// One setting a person can change.
pub struct Opt {
    /// Its name in the file and in `harbor runner config set`.
    pub key: &'static str,
    /// The flag of `harbor runner run` that overrides it for one run, if there is one.
    pub flag: Option<&'static str>,
    /// `switch`, `text` or `choice`: how a screen should draw it.
    pub kind: &'static str,
    pub choices: &'static [&'static str],
    pub title: &'static str,
    pub help: &'static str,
}

pub const OPTIONS: &[Opt] = &[
    Opt {
        key: "url",
        flag: Some("--url"),
        kind: "text",
        choices: &[],
        title: "Switchboard",
        help: "The address of the switchboard this runner signs in to.",
    },
    Opt {
        key: "sandbox",
        flag: Some("--unrestricted"),
        kind: "switch",
        choices: &[],
        title: "Sandbox",
        help: "Agents run inside this machine's sandbox: they work in a folder of their own, and read your other files only when you say yes. Off is unrestricted: an agent can do anything you can.",
    },
    Opt {
        key: "tools",
        flag: Some("--no-tools"),
        kind: "switch",
        choices: &[],
        title: "Allow tools",
        help: "Agents may run commands and edit files, each as it is set to. Off, every tool an agent asks for is refused.",
    },
    Opt {
        key: "harness",
        flag: Some("--harness"),
        kind: "choice",
        choices: &["claude", "codex", "gemini", "opencode", "mock"],
        title: "Default agent program",
        help: "What runs an agent that names no program of its own.",
    },
    Opt {
        key: "model",
        flag: Some("--model"),
        kind: "text",
        choices: &[],
        title: "Default model",
        help: "The model for an agent that names none. Empty leaves it to the agent program.",
    },
    Opt {
        key: "keep_awake",
        flag: Some("--no-keep-awake"),
        kind: "switch",
        choices: &[],
        title: "Keep this computer awake",
        help: "The computer does not go to sleep while an agent is working on a task.",
    },
    Opt {
        key: "stay_awake",
        flag: None,
        kind: "choice",
        choices: &["off", "plugged", "always"],
        title: "Keep this Mac awake between tasks",
        help: "So that your agents can be asked at any time: while it is plugged in, or always, which uses up its battery. The screen can be locked, and the lid has to stay open. Off lets it sleep when no agent is working.",
    },
    Opt {
        key: "harness_key",
        flag: None,
        kind: "choice",
        choices: SHARED_KEYS,
        title: "Key for your own agent program",
        help: "For a runner shared with the space whose agent program is a command line of your own: the API key that program runs on. A shared runner does not start it until you say which. Empty says none.",
    },
];

/// What a runner shared with the org may start a harness on, by the names the harnesses read them from: API keys,
/// and the switches that say the key is a cloud provider's own. Never what a harness is signed in to itself on the
/// machine, which is one person's plan, and never a token that stands for a sign-in (`ANTHROPIC_AUTH_TOKEN`).
pub const SHARED_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "GEMINI_API_KEY",
];

fn home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Where Harbor keeps its files for this user, the app and the runner alike: the app's sign-in, every runner's
/// settings, and the tokens kept in files. It is the place each system gives an app's settings, named for the Mac
/// app's bundle id: `~/Library/Application Support/town.harbor.Harbor` on a Mac, `~/.config/harbor` (or
/// `$XDG_CONFIG_HOME/harbor`) on Linux, `%LOCALAPPDATA%\Harbor\config` on Windows. One library (`directories`) says
/// where on each, and nothing here names a system. `HARBOR_HOME` moves it, for a test or a second copy.
///
/// It is the folder kept on this machine, not one that follows the person to others (Windows' roaming AppData): what
/// is in it, a runner registered here, its folders here and its token, belongs to this machine alone. On a Mac and
/// Linux there is only the one.
pub fn dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("HARBOR_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    // No organization: the bundle id is still town.harbor.Harbor, and Windows has Harbor rather than harbor\Harbor.
    directories::ProjectDirs::from("town.harbor", "", "Harbor")
        .map_or_else(|| home().join(".harbor"), |dirs| dirs.config_local_dir().to_owned())
}

/// Hold the lock on a settings file while it is read and written again, so that two programs changing it at once
/// (the app, `harbor runner config`, a running runner) each keep the other's change. It is a file beside it, released
/// when what this returns is dropped.
fn lock(file: &Path) -> io::Result<std::fs::File> {
    if let Some(dir) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let held = options.open(file.with_extension("lock"))?;
    held.lock()?;
    Ok(held)
}

/// The settings file of the runner a person starts without naming one.
pub fn default_file() -> PathBuf {
    dir().join("runner.toml")
}

fn bad(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

fn switch(value: &str) -> io::Result<bool> {
    match value {
        "on" | "true" | "yes" | "1" => Ok(true),
        "off" | "false" | "no" | "0" => Ok(false),
        _ => Err(bad(format!("`{value}` is neither on nor off"))),
    }
}

impl Settings {
    /// Read the file. A missing file is an error of kind `NotFound`.
    pub fn load(file: &Path) -> io::Result<Self> {
        let text = std::fs::read_to_string(file)?;
        let not_settings = |e: toml::de::Error| bad(format!("{} is not a settings file: {e}", file.display()));
        // The version is read on its own first: a later format may not read as this one's settings at all.
        #[derive(Deserialize)]
        struct Versioned {
            #[serde(default = "first_version")]
            version: u32,
        }
        let Versioned { version } = toml::from_str(&text).map_err(not_settings)?;
        if version > VERSION {
            return Err(bad(format!(
                "{} was written by a newer Harbor (its settings are version {version}, and this one reads up to {VERSION}): update this one",
                file.display()
            )));
        }
        let s: Self = toml::from_str(&text).map_err(not_settings)?;
        // What is written back is in this program's format, whichever earlier one the file was in.
        Ok(Self { version: VERSION, ..s })
    }

    /// Change the file: read it as it is now, under its lock, let `change` change it, and write it back. A file that
    /// cannot be read is left as it is and this fails, so a file someone is in the middle of editing is never written
    /// over with settings older than theirs. A missing file starts from the defaults if `new`, and fails if not.
    pub fn change<T>(file: &Path, new: bool, change: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<T> {
        let _held = lock(file)?;
        let mut s = match Self::load(file) {
            Err(e) if new && e.kind() == io::ErrorKind::NotFound => Self::default(),
            read => read?,
        };
        let out = change(&mut s)?;
        s.save(file)?;
        Ok(out)
    }

    /// Write the file whole, readable by its owner alone. Anything that may run beside another writer uses `change`.
    pub fn save(&self, file: &Path) -> io::Result<()> {
        write_private(file, &toml::to_string(self).map_err(|e| bad(format!("these settings cannot be written: {e}")))?)
    }

    /// What agent `id` is answered when it asks. Where tools are off, every agent is refused.
    pub fn approve(&self, id: &str) -> Approve {
        match self.agents.get(id) {
            _ if !self.tools => Approve::Deny,
            Some(agent) => agent.approve,
            None => Approve::Allow,
        }
    }

    /// Change one setting from its written form, as `harbor runner config set` and a settings screen give it.
    pub fn set(&mut self, key: &str, value: &str) -> io::Result<()> {
        let text = || Some(value.trim().to_owned()).filter(|v| !v.is_empty());
        match key {
            "url" => {
                self.url = text()
                    .ok_or_else(|| bad("the switchboard's address cannot be empty"))?
                    .trim_end_matches('/')
                    .to_owned()
            }
            "sandbox" => self.sandbox = switch(value)?,
            "tools" => self.tools = switch(value)?,
            "keep_awake" => self.keep_awake = switch(value)?,
            "stay_awake" => {
                self.stay_awake = match text().as_deref() {
                    None | Some("off") => StayAwake::Off,
                    Some("plugged") => StayAwake::Plugged,
                    Some("always") => StayAwake::Always,
                    Some(other) => return Err(bad(format!("`{other}` is none of off, plugged and always"))),
                }
            }
            "harness" => self.harness = text().ok_or_else(|| bad("name an agent program"))?,
            "model" => self.model = text(),
            "harness_key" => {
                let name = text().map(|name| name.to_ascii_uppercase());
                if let Some(name) = name.as_deref().filter(|name| !SHARED_KEYS.contains(name)) {
                    return Err(bad(format!(
                        "`{name}` is not a key a shared runner runs on; those are {}",
                        SHARED_KEYS.join(", ")
                    )));
                }
                self.harness_key = name;
            }
            _ => {
                return Err(bad(format!(
                    "there is no setting `{key}`; there are {}",
                    OPTIONS.iter().map(|o| o.key).collect::<Vec<_>>().join(", ")
                )));
            }
        }
        Ok(())
    }

    /// Every setting a person can change, with what it is now: what a settings screen draws.
    pub fn describe(&self) -> Value {
        let now = serde_json::to_value(self).expect("settings are JSON");
        let defaults = serde_json::to_value(Settings::default()).expect("settings are JSON");
        let options: Vec<Value> = OPTIONS.iter().map(|o| json!({"key": o.key, "flag": o.flag, "kind": o.kind, "choices": o.choices, "title": o.title, "help": o.help, "value": now[o.key], "default": defaults[o.key]})).collect();
        let mut agents = now["agents"].clone();
        for (id, agent) in agents.as_object_mut().into_iter().flatten() {
            agent["folder"] = json!(agent_folder(id).ok());
        }
        json!({"options": options, "agents": agents, "url": self.url, "runner": self.runner, "name": self.name, "org": self.org, "org_id": self.org_id, "token": now["token"]})
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    #[test]
    fn a_file_with_only_an_address_is_sandboxed_with_tools_allowed() {
        let s: Settings = toml::from_str(r#"url = "https://switchboard.example""#).unwrap();
        assert_eq!(s, Settings { version: 1, url: "https://switchboard.example".into(), ..Settings::default() });
        assert_eq!(
            (s.sandbox, s.tools, s.keep_awake, s.harness.as_str(), s.token),
            (true, true, true, "claude", Kept::Env)
        );
    }

    #[test]
    fn settings_are_written_and_read_back() {
        let file = std::env::temp_dir().join(format!("harbor-settings-{}/runner.toml", std::process::id()));
        let mut s = Settings {
            url: "http://here".into(),
            runner: Some("r1".into()),
            token: Kept::Keychain { item: "runner-r1".into() },
            sandbox: false,
            ..Settings::default()
        };
        s.agents.insert("a1".into(), Agent { handle: Some("fox".into()), approve: Approve::Allow });
        s.save(&file).unwrap();
        assert_eq!(Settings::load(&file).unwrap(), s);
        assert_eq!(Settings::load(&file.with_file_name("none.toml")).unwrap_err().kind(), io::ErrorKind::NotFound);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_file_is_written_as_toml_with_its_version_first() {
        let mut s = Settings {
            url: "http://here".into(),
            runner: Some("r1".into()),
            token: Kept::Keychain { item: "runner-r1".into() },
            stopped: true,
            ..Settings::default()
        };
        s.agents.insert("a1".into(), Agent { handle: Some("fox".into()), approve: Approve::Allow });
        assert_eq!(
            toml::to_string(&s).unwrap(),
            r#"version = 3
url = "http://here"
runner = "r1"
harness = "claude"
sandbox = true
tools = true
keep_awake = true
stay_awake = "off"
stopped = true

[token]
in = "keychain"
item = "runner-r1"

[agents.a1]
handle = "fox"
"#
        );
    }

    #[test]
    fn a_file_from_a_newer_harbor_is_refused_and_left_as_it_is() {
        let file = std::env::temp_dir().join(format!("harbor-settings-{}-newer/runner.toml", std::process::id()));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // Its `token` is no longer what this program reads: it is still told to update, not that the file is broken.
        let newer = format!("version = {}\nurl = \"http://here\"\ntoken = \"keychain\"\n", VERSION + 1);
        std::fs::write(&file, &newer).unwrap();
        let e = Settings::load(&file).unwrap_err().to_string();
        assert!(e.contains("written by a newer Harbor"), "{e}");
        assert!(Settings::change(&file, true, |s| s.set("sandbox", "off")).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), newer);
        std::fs::write(&file, "version = 0\nurl = \"http://here\"\n").unwrap();
        Settings::change(&file, false, |s| s.set("sandbox", "off")).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().starts_with(&format!("version = {VERSION}\n")));
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn what_an_agent_is_answered_is_as_it_is_set_and_no_without_tools() {
        let mut s = Settings::default();
        s.agents.insert("a1".into(), Agent { handle: None, approve: Approve::Ask });
        assert_eq!((s.approve("a1"), s.approve("another")), (Approve::Ask, Approve::Allow));
        s.tools = false;
        assert_eq!(s.approve("another"), Approve::Deny, "no tools is no for every agent");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_written_over() {
        let file = std::env::temp_dir().join(format!("harbor-settings-{}-broken/runner.toml", std::process::id()));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "url = \"http://half-typed").unwrap();
        assert!(Settings::change(&file, true, |s| s.set("sandbox", "off")).is_err());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "url = \"http://half-typed",
            "what someone is typing stays"
        );
        assert_eq!(
            Settings::change(&file.with_file_name("none.toml"), false, |_| Ok(())).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        Settings::change(&file.with_file_name("new.toml"), true, |s| s.set("sandbox", "off")).unwrap();
        assert!(!Settings::load(&file.with_file_name("new.toml")).unwrap().sandbox);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn an_agents_folder_is_named_by_its_id_and_a_path_in_its_place_is_not_followed() {
        let (fox, outside) = (agent_folder("0190a0c8-1111").unwrap(), outside_folder("0190a0c8-1111").unwrap());
        assert!(fox.ends_with("agents/0190a0c8-1111") && outside.ends_with("outside/0190a0c8-1111"), "{fox:?}");
        for id in ["../../code", "/code", "", ".."] {
            assert!(agent_folder(id).is_err(), "{id}");
        }
    }

    #[rstest]
    #[case("sandbox", "off", |s: &Settings| !s.sandbox)]
    #[case("tools", "no", |s: &Settings| !s.tools)]
    #[case("keep_awake", "false", |s: &Settings| !s.keep_awake)]
    #[case("stay_awake", "plugged", |s: &Settings| s.stay_awake == StayAwake::Plugged)]
    #[case("stay_awake", "off", |s: &Settings| s.stay_awake == StayAwake::Off)]
    #[case("harness", "codex", |s: &Settings| s.harness == "codex")]
    #[case("model", " opus ", |s: &Settings| s.model.as_deref() == Some("opus"))]
    #[case("url", "http://here/", |s: &Settings| s.url == "http://here")]
    #[case("harness_key", "openai_api_key", |s: &Settings| s.harness_key.as_deref() == Some("OPENAI_API_KEY"))]
    fn a_setting_is_changed_from_its_written_form(
        #[case] key: &str,
        #[case] value: &str,
        #[case] holds: fn(&Settings) -> bool,
    ) {
        let mut s = Settings::default();
        s.set(key, value).unwrap();
        assert!(holds(&s), "{s:?}");
    }

    #[rstest]
    #[case("sandbox", "maybe", "neither on nor off")]
    #[case("stay_awake", "never", "none of off, plugged and always")]
    #[case("token", "harbor_r_x", "there is no setting `token`")]
    #[case("url", " ", "cannot be empty")]
    #[case("harness_key", "ANTHROPIC_AUTH_TOKEN", "is not a key a shared runner runs on")]
    fn a_bad_change_is_refused(#[case] key: &str, #[case] value: &str, #[case] why: &str) {
        let e = Settings::default().set(key, value).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
    }

    #[test]
    fn every_setting_is_described_with_what_it_is_now() {
        let mut s = Settings { org: Some("acme".into()), ..Settings::default() };
        s.set("sandbox", "off").unwrap();
        let d = s.describe();
        let keys: Vec<&str> = d["options"].as_array().unwrap().iter().map(|o| o["key"].as_str().unwrap()).collect();
        assert_eq!(
            keys,
            vec!["url", "sandbox", "tools", "harness", "model", "keep_awake", "stay_awake", "harness_key"]
        );
        assert_eq!(
            (&d["options"][1]["value"], &d["options"][1]["default"], &d["options"][1]["flag"]),
            (&json!(false), &json!(true), &json!("--unrestricted"))
        );
        // Every option can be set from what `describe` says of it.
        for o in OPTIONS {
            assert!(matches!(o.kind, "switch" | "text" | "choice"), "{}", o.key);
        }
    }
}
