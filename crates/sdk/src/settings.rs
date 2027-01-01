//! A runner's settings file: the one place that says which switchboard it signs in to, where its token is kept, how
//! its agents run, and which folder each works in. The runner reads it, and so does whatever sits on top of the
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
pub const VERSION: u32 = 1;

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
/// Releases up to 0.5.0 write no such file and do not read it, so what other runners' settings here say counts too.
pub struct Folders {
    dir: PathBuf,
}

#[derive(Default, Serialize, Deserialize)]
struct Owners {
    #[serde(default = "this_version")]
    version: u32,
    /// The agent's id, by its folder.
    #[serde(default)]
    folders: BTreeMap<String, String>,
}

impl Folders {
    /// Those kept in `dir`, Harbor's folder (`dir()`).
    pub fn of(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The folder agent `id` is to work in, by `settings`: the one they have for it, or else the one it had here
    /// before, or else a new one. It is the agent's from then on, and no other agent is given it.
    pub fn give(&self, settings: &Settings, id: &str, handle: &str) -> io::Result<PathBuf> {
        let file = self.dir.join("folders.toml");
        let _held = lock(&file)?;
        let mut owners: Owners = match std::fs::read_to_string(&file) {
            Ok(text) => toml::from_str(&text).map_err(|e| bad(format!("{} cannot be read: {e}", file.display())))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Owners { version: VERSION, ..Owners::default() },
            Err(e) => return Err(e),
        };
        if owners.version > VERSION {
            return Err(bad(format!("{} was written by a newer Harbor: update this one", file.display())));
        }
        let name = |folder: &Path| folder.to_string_lossy().into_owned();
        let folder = match settings.agents.get(id) {
            Some(agent) => agent.folder.clone(),
            None => {
                let base = settings.base();
                let before = owners.folders.iter().find(|(f, of)| *of == id && Path::new(f).parent() == Some(&base));
                match before {
                    Some((folder, _)) => PathBuf::from(folder),
                    None => {
                        let others = self.in_settings();
                        settings.free_folder(id, handle, |folder| {
                            owners.folders.get(&name(folder)).or_else(|| others.get(folder)).cloned()
                        })
                    }
                }
            }
        };
        // Two agents that were given one folder before this was kept, or by hand, go on sharing it: it is the first's.
        if let std::collections::btree_map::Entry::Vacant(free) = owners.folders.entry(name(&folder)) {
            free.insert(id.to_owned());
            write_private(&file, &toml::to_string(&owners).map_err(|e| bad(e.to_string()))?)?;
        }
        Ok(folder)
    }

    /// The agents' folders in every runner's settings here: the one of `default_file`, and those the app keeps, each in
    /// a folder of its own a few down. What cannot be read says nothing.
    fn in_settings(&self) -> BTreeMap<PathBuf, String> {
        fn look(dir: &Path, deep: u8, found: &mut BTreeMap<PathBuf, String>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let (path, kind) = (entry.path(), entry.file_type());
                if kind.as_ref().is_ok_and(|k| k.is_dir()) {
                    if deep > 0 {
                        look(&path, deep - 1, found);
                    }
                } else if (entry.file_name() == "runner.toml" || entry.file_name() == "settings.toml")
                    && let Ok(settings) = Settings::load(&path)
                {
                    found.extend(settings.agents.into_iter().map(|(id, agent)| (agent.folder, id)));
                }
            }
        }
        let mut found = BTreeMap::new();
        look(&self.dir, 3, &mut found);
        found
    }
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
        help: "Agents may run commands and edit files without asking. Off, every tool an agent asks for is refused.",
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

    /// Where new agents' folders are made.
    pub fn base(&self) -> PathBuf {
        // `HARBOR_AGENTS` is for a machine set up for the purpose, such as the runner's container image.
        let set_up = || std::env::var_os("HARBOR_AGENTS").filter(|d| !d.is_empty()).map(PathBuf::from);
        self.folder
            .clone()
            .or_else(set_up)
            .unwrap_or_else(|| home().join("Harbor").join(self.org.as_deref().unwrap_or("agents")))
    }

    /// The folder a new agent works in, named for its handle: the first that is no other agent's, of this file's or,
    /// as `owner` says by agent id, of any on this computer.
    pub fn free_folder(&self, id: &str, handle: &str, owner: impl Fn(&Path) -> Option<String>) -> PathBuf {
        let base = self.base();
        let taken = |folder: &Path| {
            self.agents.iter().any(|(other, a)| other != id && a.folder == folder)
                || owner(folder).is_some_and(|other| other != id)
        };
        let names = std::iter::once(handle.to_owned()).chain((2..).map(|n| format!("{handle}-{n}")));
        names.map(|name| base.join(name)).find(|folder| !taken(folder)).expect("there is always another name")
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
        s.agents.insert("a1".into(), Agent { handle: Some("fox".into()), folder: "/work/fox".into() });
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
        s.agents.insert("a1".into(), Agent { handle: Some("fox".into()), folder: "/work/fox".into() });
        assert_eq!(
            toml::to_string(&s).unwrap(),
            r#"version = 1
url = "http://here"
runner = "r1"
harness = "claude"
sandbox = true
tools = true
keep_awake = true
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

    /// A folder to keep Harbor's files in, and settings as a runner of the org `acme` has them.
    fn a_computer(name: &str) -> (PathBuf, Settings) {
        let dir = std::env::temp_dir().join(format!("harbor-folders-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (dir, Settings { folder: Some("/work/acme".into()), ..Settings::default() })
    }

    #[test]
    fn an_agent_keeps_its_folder_and_no_other_is_given_it_in_any_space() {
        let (dir, mut acme) = a_computer("spaces");
        let folders = Folders::of(dir.clone());
        let fox = folders.give(&acme, "a1", "fox").unwrap();
        assert_eq!(fox, Path::new("/work/acme/fox"));
        acme.agents.insert("a1".into(), Agent { handle: None, folder: fox.clone() });
        assert_eq!(folders.give(&acme, "a1", "vixen").unwrap(), fox, "renamed");
        assert_eq!(folders.give(&acme, "a2", "fox").unwrap(), Path::new("/work/acme/fox-2"));
        // Another space that has the short name now: nothing in its settings says that the folder is taken. And the
        // first again, set up anew.
        let (_, other) = a_computer("none");
        assert_eq!(folders.give(&other, "b1", "fox").unwrap(), Path::new("/work/acme/fox-3"));
        assert_eq!(folders.give(&other, "a1", "renamed").unwrap(), fox);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_folder_that_an_older_release_gave_out_is_known_from_that_runners_settings() {
        let (dir, mut acme) = a_computer("older");
        acme.agents.insert("a1".into(), Agent { handle: None, folder: "/work/acme/fox".into() });
        acme.save(&dir.join("hosted/switchboard.example/r1/settings.toml")).unwrap();
        let (_, other) = a_computer("none");
        let given = Folders::of(dir.clone()).give(&other, "b1", "fox").unwrap();
        assert_eq!(given, Path::new("/work/acme/fox-2"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_list_of_folders_that_cannot_be_read_is_not_written_over() {
        let (dir, acme) = a_computer("newer");
        std::fs::create_dir_all(&dir).unwrap();
        for text in [format!("version = {}\n", VERSION + 1), "not a list".into()] {
            std::fs::write(dir.join("folders.toml"), &text).unwrap();
            assert!(Folders::of(dir.clone()).give(&acme, "a1", "fox").is_err());
            assert_eq!(std::fs::read_to_string(dir.join("folders.toml")).unwrap(), text);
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
        assert_eq!(keys, vec!["url", "sandbox", "tools", "harness", "model", "folder", "keep_awake", "harness_key"]);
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
