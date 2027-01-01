//! A runner's settings file: the one place that says which switchboard it signs in to, where its token is kept, how
//! its agents run, and which folder each works in. The runner reads it, and so does whatever sits on top of the
//! runner (its own `harbor runner config` commands, the Harbor app's settings screen): both write the same file, and a
//! running runner picks up a change within a few seconds.
//!
//! `OPTIONS` describes every setting a person can change, so a screen can draw them all without knowing them.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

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
pub const VERSION: u32 = 1;

/// The format of a file in which an agent asks first or is refused (`Agent::approve`). A release up to 0.5.0-rc.11 would
/// pass over that and let the agent do anything, so a file that says it is one that they refuse. All others go on
/// being written as `VERSION`.
const WITH_APPROVE: u32 = 2;

fn this_version() -> u32 {
    VERSION
}

fn no(yes: &bool) -> bool {
    !yes
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// The format of this file: see `VERSION`.
    #[serde(default = "this_version")]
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
    /// Where a new agent's folder is made. None is `~/Harbor/<org>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
    /// The API key a command line of the owner's own runs on, by its name (one of `SHARED_KEYS`). A runner shared
    /// with the org starts such a command line only once this is said; one that is a person's own does not read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_key: Option<String>,
    /// The person stopped this runner, so whatever starts it for them (the Harbor app, when it opens) leaves it
    /// stopped until they start it again. `harbor runner run` is the person starting it, and does not read this.
    #[serde(default, skip_serializing_if = "no")]
    pub stopped: bool,
    /// By agent id, so that an agent keeps its folder when it is renamed.
    #[serde(default)]
    pub agents: BTreeMap<String, Agent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Agent {
    /// The agent's handle when it was last seen: only so that a person reading the file knows who this is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// The folder the agent works in.
    pub folder: PathBuf,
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
            folder: None,
            harness_key: None,
            stopped: false,
            agents: BTreeMap::new(),
        }
    }
}

/// Which agent each folder on this computer is, whatever space it is in: `folders.toml` in Harbor's folder. Folders are
/// named for people to find, by an org's short name and an agent's handle, and both can become another's. What a runner's
/// own settings say is not enough, as they are gone once it is forgotten and the folder stays.
///
/// Releases up to 0.5.0 write no such file and do not read it, so what every runner's settings here say counts too.
pub struct Folders {
    dir: PathBuf,
    /// What every runner's settings here say was written down since this program started.
    gathered: AtomicBool,
}

#[derive(Default, Serialize, Deserialize)]
struct Owners {
    #[serde(default = "this_version")]
    version: u32,
    /// The folder each agent last worked in, by `one_agent`.
    #[serde(default)]
    agents: BTreeMap<String, PathBuf>,
    /// The agent each folder is, by `one_name`: also one it worked in before.
    #[serde(default)]
    folders: BTreeMap<String, String>,
}

/// One name for a folder, however it is written: links in it followed as far as it is there, and in small letters where
/// the system takes those for the same.
fn one_name(folder: &Path) -> String {
    let there = folder.ancestors().find_map(|up| Some((up, up.canonicalize().ok()?)));
    let whole = match there {
        Some((up, real)) => real.join(folder.strip_prefix(up).unwrap_or(Path::new(""))),
        None => folder.to_owned(),
    };
    // Put together from its parts, as `a//b` and, on Windows, `a/b` are written otherwise.
    let name = whole.components().collect::<PathBuf>().to_string_lossy().into_owned();
    if cfg!(any(target_os = "macos", windows)) { name.to_lowercase() } else { name }
}

/// One name for an agent: its id, and the switchboard that gave it. One that runs on a copy of another's database has
/// agents of the same ids, and none of them is the other's.
fn one_agent(url: &str, id: &str) -> String {
    format!("{id} {}", url.trim_end_matches('/').to_lowercase())
}

/// Whether a handle or an org's short name is no more than a name, as every switchboard holds them to: a path in its
/// place would have an agent write anywhere.
fn only_a_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Owners {
    /// Say that an agent works in a folder. Two that share one from before this was kept, or by hand, go on sharing it:
    /// it is the first's. Gives whether anything of it is new.
    fn add(&mut self, agent: &str, folder: &Path) -> bool {
        let name = one_name(folder);
        if self.agents.get(agent).is_some_and(|f| f == folder) && self.folders.contains_key(&name) {
            return false;
        }
        self.folders.entry(name).or_insert_with(|| agent.to_owned());
        self.agents.insert(agent.to_owned(), folder.to_owned());
        true
    }
}

impl Folders {
    /// Those kept in `dir`, Harbor's folder (`dir()`).
    pub fn of(dir: PathBuf) -> Self {
        Self { dir, gathered: AtomicBool::new(false) }
    }

    /// The folder agent `id` is to work in, by `settings`: the one they have for it, or else the one it last had here,
    /// or else a new one named for its handle, and never one that is another agent's. It is written down as the agent's;
    /// why that could not be done comes with it, as where Harbor's folder can only be read. Whose the folders are not
    /// being known is an error, and no folder is given.
    pub fn give(&self, settings: &Settings, id: &str, handle: &str) -> io::Result<(PathBuf, io::Result<()>)> {
        let file = self.dir.join("folders.toml");
        let held = lock(&file);
        let unread = |why: String| bad(format!("{} cannot be read: {why}", file.display()));
        let mut owners: Owners = match std::fs::read_to_string(&file) {
            Ok(text) => toml::from_str(&text).map_err(|e| unread(e.to_string()))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Owners { version: VERSION, ..Owners::default() },
            Err(e) => return Err(unread(e.to_string())),
        };
        if owners.version > VERSION {
            return Err(unread("it was written by a newer Harbor. Update this one".into()));
        }
        let me = one_agent(&settings.url, id);
        let mut new = false;
        let gather = !settings.agents.contains_key(id) || !self.gathered.load(Ordering::Relaxed);
        let in_settings = if gather { self.in_settings()? } else { Vec::new() };
        // Kept from now on, as the settings of a runner that is forgotten go, and its agents' folders stay.
        for (agent, folder) in &in_settings {
            if !owners.agents.contains_key(agent) {
                new |= owners.add(agent, folder);
            }
        }
        let folder = match settings.agents.get(id) {
            Some(agent) => agent.folder.clone(),
            None => {
                if !only_a_name(handle) {
                    return Err(bad(format!("`{handle}` is not a handle")));
                }
                let here = settings.agents.iter().map(|(id, a)| (one_agent(&settings.url, id), &a.folder));
                let there = in_settings.iter().map(|(agent, folder)| (agent.clone(), folder));
                let last = owners.agents.iter().map(|(agent, folder)| (agent.clone(), folder));
                // Named anew each time, as a link may have come in the way of one since.
                let others = here.chain(there).chain(last).map(|(agent, folder)| (agent, one_name(folder)));
                let before = owners.folders.iter().map(|(name, agent)| (agent.clone(), name.clone()));
                let taken: BTreeSet<String> =
                    others.chain(before).filter(|(agent, _)| *agent != me).map(|(_, name)| name).collect();
                let base = settings.base();
                let names = std::iter::once(handle.to_owned()).chain((2..).map(|n| format!("{handle}-{n}")));
                let last = owners.agents.get(&me).filter(|folder| folder.is_dir()).cloned();
                let mut all = last.into_iter().chain(names.map(|name| base.join(name)));
                all.find(|folder| !taken.contains(&one_name(folder))).expect("there is always another name")
            }
        };
        new |= owners.add(&me, &folder);
        let kept = match new {
            true => {
                held.and_then(|_held| write_private(&file, &toml::to_string(&owners).map_err(|e| bad(e.to_string()))?))
            }
            false => Ok(()),
        };
        if gather && kept.is_ok() {
            self.gathered.store(true, Ordering::Relaxed);
        }
        Ok((folder, kept))
    }

    /// Every agent that a runner's settings here name, with its folder: the settings of `default_file`, and those the
    /// app keeps, each in a folder of its own a few down. Any that are there and cannot be read are an error.
    fn in_settings(&self) -> io::Result<Vec<(String, PathBuf)>> {
        fn look(dir: &Path, deep: u8, found: &mut Vec<(String, PathBuf)>) -> io::Result<()> {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    if deep > 0 {
                        look(&path, deep - 1, found)?;
                    }
                } else if entry.file_name() == "runner.toml" || entry.file_name() == "settings.toml" {
                    match Settings::load(&path) {
                        Ok(s) => {
                            found.extend(s.agents.into_iter().map(|(id, a)| (one_agent(&s.url, &id), a.folder)));
                        }
                        // Forgotten this moment.
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(bad(format!("{}: {e}", path.display()))),
                    }
                }
            }
            Ok(())
        }
        let mut found = Vec::new();
        look(&self.dir, 3, &mut found)?;
        Ok(found)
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
    /// `switch`, `text`, `choice` or `folder`: how a screen should draw it.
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
        help: "Agents run inside this machine's sandbox: they can write only in their own folder and cannot read your keys. Off is unrestricted: an agent can do anything you can.",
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
        key: "folder",
        flag: None,
        kind: "folder",
        choices: &[],
        title: "Agents folder",
        help: "Where a new agent's folder is made. Each agent gets its own folder inside it.",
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
            #[serde(default = "this_version")]
            version: u32,
        }
        let Versioned { version } = toml::from_str(&text).map_err(not_settings)?;
        if version > WITH_APPROVE {
            return Err(bad(format!(
                "{} was written by a newer Harbor (its settings are version {version}, and this one reads up to {WITH_APPROVE}): update this one",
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
        let version = if self.agents.values().all(|a| a.approve == Approve::Allow) { VERSION } else { WITH_APPROVE };
        let written = Self { version, ..self.clone() };
        write_private(
            file,
            &toml::to_string(&written).map_err(|e| bad(format!("these settings cannot be written: {e}")))?,
        )
    }

    /// Where new agents' folders are made.
    pub fn base(&self) -> PathBuf {
        // `HARBOR_AGENTS` is for a machine set up for the purpose, such as the runner's container image.
        let set_up = || std::env::var_os("HARBOR_AGENTS").filter(|d| !d.is_empty()).map(PathBuf::from);
        self.folder.clone().or_else(set_up).unwrap_or_else(|| {
            let org = self.org.as_deref().filter(|org| only_a_name(org));
            home().join("Harbor").join(org.unwrap_or("agents"))
        })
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
            "folder" => self.folder = text().map(PathBuf::from),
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
        let mut out = json!({"options": options, "agents": now["agents"], "url": self.url, "runner": self.runner, "name": self.name, "org": self.org, "org_id": self.org_id, "token": now["token"]});
        out["options"][5]["default"] = json!(Settings { org: self.org.clone(), ..Settings::default() }.base());
        out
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
        assert_eq!(s, Settings { url: "https://switchboard.example".into(), ..Settings::default() });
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
        s.agents.insert(
            "a1".into(),
            Agent { handle: Some("fox".into()), folder: "/work/fox".into(), approve: Approve::Allow },
        );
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
        s.agents.insert(
            "a1".into(),
            Agent { handle: Some("fox".into()), folder: "/work/fox".into(), approve: Approve::Allow },
        );
        assert_eq!(
            toml::to_string(&s).unwrap(),
            r#"version = 1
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
folder = "/work/fox"
"#
        );
    }

    #[test]
    fn a_file_from_a_newer_harbor_is_refused_and_left_as_it_is() {
        let file = std::env::temp_dir().join(format!("harbor-settings-{}-newer/runner.toml", std::process::id()));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // Its `token` is no longer what this program reads: it is still told to update, not that the file is broken.
        let newer = format!("version = {}\nurl = \"http://here\"\ntoken = \"keychain\"\n", WITH_APPROVE + 1);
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

    /// An older release passes over what it does not know, and would let an agent that asks do anything.
    #[test]
    fn a_file_in_which_an_agent_asks_is_one_an_older_release_refuses() {
        let dir = std::env::temp_dir().join(format!("harbor-approve-{}", std::process::id()));
        let file = dir.join("runner.toml");
        let mut s = Settings::default();
        let fox = |approve| Agent { handle: None, folder: "/work/fox".into(), approve };
        for (approve, version) in [(Approve::Allow, 1), (Approve::Ask, 2), (Approve::Deny, 2), (Approve::Allow, 1)] {
            s.agents.insert("a1".into(), fox(approve));
            s.save(&file).unwrap();
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.starts_with(&format!("version = {version}\n")), "{text}");
            assert_eq!(Settings::load(&file).unwrap(), s);
            assert_eq!((s.approve("a1"), s.approve("another")), (approve, Approve::Allow));
        }
        s.agents.insert("a1".into(), fox(Approve::Ask));
        s.tools = false;
        assert_eq!(s.approve("a1"), Approve::Deny, "no tools is no for every agent");
        std::fs::remove_dir_all(dir).unwrap();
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

    /// A computer with nothing of Harbor's on it: where its files go, and settings of a runner whose agents are in `acme`.
    fn a_computer(name: &str) -> (PathBuf, Folders, Settings) {
        let dir = std::env::temp_dir().join(format!("harbor-folders-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("acme")).unwrap();
        let settings = Settings { folder: Some(dir.join("acme")), ..Settings::default() };
        (dir.clone(), Folders::of(dir.join("harbor")), settings)
    }

    fn has(settings: &Settings, id: &str, folder: &Path) -> Settings {
        let mut settings = settings.clone();
        settings.agents.insert(id.into(), Agent { handle: None, folder: folder.to_owned(), approve: Approve::Allow });
        settings
    }

    /// The folder given, written down, and made as a runner makes it.
    fn given(folders: &Folders, settings: &Settings, id: &str, handle: &str) -> PathBuf {
        let (folder, kept) = folders.give(settings, id, handle).unwrap();
        kept.unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn an_agent_keeps_its_folder_and_no_other_is_given_it_in_any_space() {
        let (dir, folders, new) = a_computer("spaces");
        let fox = given(&folders, &new, "a1", "fox");
        assert_eq!(fox, dir.join("acme/fox"));
        let acme = has(&new, "a1", &fox);
        assert_eq!(given(&folders, &acme, "a1", "vixen"), fox, "renamed");
        assert_eq!(given(&folders, &acme, "a2", "fox"), dir.join("acme/fox-2"));
        // Another space that has the short name now: nothing in its settings says that the folder is taken.
        assert_eq!(given(&folders, &new, "b1", "fox"), dir.join("acme/fox-3"));
        // The first again, set up anew.
        assert_eq!(given(&folders, &new, "a1", "renamed"), fox);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_agent_that_was_moved_comes_back_to_where_it_was_last_and_never_to_anothers() {
        let (dir, folders, new) = a_computer("moved");
        let (fox, site) = (given(&folders, &new, "a1", "fox"), dir.join("site"));
        assert_eq!(given(&folders, &has(&new, "a1", &site), "a1", "fox"), site);
        assert_eq!(given(&folders, &new, "a1", "fox"), site);
        // Its first one is not another's for that. But one that a person gave to another since is.
        assert_eq!(given(&folders, &new, "b1", "fox"), dir.join("acme/fox-2"));
        has(&new, "b2", &site).save(&dir.join("harbor/runner.toml")).unwrap();
        assert_eq!(given(&folders, &new, "a1", "fox"), fox);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_folder_that_an_older_release_gave_out_is_known_from_that_runners_settings() {
        let (dir, folders, new) = a_computer("older");
        let file = dir.join("harbor/hosted/switchboard.example/r1/settings.toml");
        has(&new, "a1", &dir.join("acme/fox")).save(&file).unwrap();
        assert_eq!(given(&folders, &new, "b1", "fox"), dir.join("acme/fox-2"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_folders_of_a_runner_that_was_forgotten_since_are_still_its_agents() {
        let (dir, folders, new) = a_computer("forgotten");
        let (theirs, owl) = (dir.join("harbor/hosted/a/r1/settings.toml"), has(&new, "b1", &dir.join("acme/owl")));
        has(&new, "a1", &dir.join("acme/fox")).save(&theirs).unwrap();
        given(&folders, &owl, "b1", "owl");
        std::fs::remove_file(&theirs).unwrap();
        assert_eq!(given(&folders, &owl, "b2", "fox"), dir.join("acme/fox-2"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_agent_of_the_same_id_on_another_switchboard_is_another_agent() {
        let (dir, folders, new) = a_computer("copy");
        let at = |url: &str| Settings { url: url.into(), ..new.clone() };
        let fox = given(&folders, &at("https://one.example"), "a1", "fox");
        assert_eq!(given(&folders, &at("https://two.example"), "a1", "fox"), dir.join("acme/fox-2"));
        assert_eq!(given(&folders, &at("https://one.example"), "a1", "fox"), fox);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_path_in_place_of_a_name_is_not_followed() {
        let (dir, folders, new) = a_computer("path");
        for handle in ["../../code", "/code", "", ".."] {
            assert!(folders.give(&new, "a1", handle).is_err(), "{handle}");
        }
        let base = Settings { org: Some("../../code".into()), ..Settings::default() }.base();
        assert!(base.ends_with("Harbor/agents"), "{base:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_folder_written_in_another_way_is_the_same_folder() {
        let (dir, folders, new) = a_computer("names");
        given(&folders, &new, "a1", "fox");
        let mut ways = vec![format!("{}//acme/", dir.display())];
        if cfg!(any(target_os = "macos", windows)) {
            ways.push(dir.join("ACME").display().to_string());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("acme"), dir.join("link")).unwrap();
            ways.push(dir.join("link").display().to_string());
        }
        for way in ways {
            let other = Settings { folder: Some(way.clone().into()), ..Settings::default() };
            assert!(folders.give(&other, "b1", "fox").unwrap().0.ends_with("fox-2"), "{way}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn with_a_list_that_cannot_be_read_no_folder_is_given_and_it_is_not_written_over() {
        let (dir, folders, new) = a_computer("unread");
        let file = dir.join("harbor/folders.toml");
        std::fs::create_dir_all(dir.join("harbor")).unwrap();
        // Another runner's settings say as much of whose a folder is.
        for file in [file, dir.join("harbor/runner.toml")] {
            for text in [format!("version = {}\n", WITH_APPROVE + 1), "not a list".into()] {
                std::fs::write(&file, &text).unwrap();
                assert!(folders.give(&new, "a1", "fox").is_err());
                assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
            }
            std::fs::remove_file(&file).unwrap();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_list_that_can_only_be_read_still_says_whose_a_folder_is() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, folders, new) = a_computer("read-only");
        given(&folders, &new, "a1", "fox");
        let may = |mode| std::fs::set_permissions(dir.join("harbor"), PermissionsExt::from_mode(mode)).unwrap();
        std::fs::remove_file(dir.join("harbor/folders.lock")).unwrap();
        may(0o500);
        let (folder, kept) = folders.give(&new, "b1", "fox").unwrap();
        may(0o700);
        assert_eq!(folder, dir.join("acme/fox-2"));
        // Root may write all the same.
        if let Err(e) = kept {
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn without_a_folder_set_agents_live_under_the_orgs_name() {
        let s = Settings { org: Some("acme".into()), ..Settings::default() };
        assert!(s.base().ends_with("Harbor/acme"), "{:?}", s.base());
    }

    #[rstest]
    #[case("sandbox", "off", |s: &Settings| !s.sandbox)]
    #[case("tools", "no", |s: &Settings| !s.tools)]
    #[case("keep_awake", "false", |s: &Settings| !s.keep_awake)]
    #[case("stay_awake", "plugged", |s: &Settings| s.stay_awake == StayAwake::Plugged)]
    #[case("stay_awake", "off", |s: &Settings| s.stay_awake == StayAwake::Off)]
    #[case("harness", "codex", |s: &Settings| s.harness == "codex")]
    #[case("model", " opus ", |s: &Settings| s.model.as_deref() == Some("opus"))]
    #[case("folder", "/work", |s: &Settings| s.folder.as_deref() == Some(Path::new("/work")))]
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
            vec!["url", "sandbox", "tools", "harness", "model", "folder", "keep_awake", "stay_awake", "harness_key"]
        );
        assert_eq!(
            (&d["options"][1]["value"], &d["options"][1]["default"], &d["options"][1]["flag"]),
            (&json!(false), &json!(true), &json!("--unrestricted"))
        );
        assert!(Path::new(d["options"][5]["default"].as_str().unwrap()).ends_with("Harbor/acme"));
        // Every option can be set from what `describe` says of it.
        for o in OPTIONS {
            assert!(matches!(o.kind, "switch" | "text" | "choice" | "folder"), "{}", o.key);
        }
    }
}
