//! What a running runner goes by: its settings file, read again whenever it changes, with this run's flags laid over
//! it. And `harbor runner config`, which shows and edits that file.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use harbor_sdk::settings::{self, Agent, Approve, Folders, OPTIONS, Settings};

/// The flags of `harbor runner run` that override a setting for one run, with the setting and the value each stands for.
/// A flag whose value is None takes the next argument.
pub const FLAGS: &[(&str, &str, Option<&str>)] = &[
    ("--url", "url", None),
    ("--harness", "harness", None),
    ("--model", "model", None),
    ("--unrestricted", "sandbox", Some("off")),
    ("--no-tools", "tools", Some("off")),
    ("--no-keep-awake", "keep_awake", Some("off")),
];

pub struct Conf {
    /// The settings file, if this run has one. Without one nothing is saved.
    pub file: Option<PathBuf>,
    /// The file as it was last read or written, and when it was last changed on disk.
    saved: Mutex<(Settings, Option<SystemTime>)>,
    /// This run's flags, as settings and their values.
    over: Vec<(&'static str, String)>,
    /// `--cwd`: every agent works in this folder, whatever the file says.
    cwd: Option<PathBuf>,
    /// Which agent each folder on this computer is.
    folders: Folders,
}

fn changed_at(file: &Path) -> Option<SystemTime> {
    std::fs::metadata(file).and_then(|m| m.modified()).ok()
}

impl Conf {
    pub fn new(
        file: Option<PathBuf>,
        saved: Settings,
        over: Vec<(&'static str, String)>,
        cwd: Option<PathBuf>,
    ) -> Result<Self> {
        let at = file.as_deref().and_then(changed_at);
        let folders = Folders::of(settings::dir());
        let conf = Self { file, saved: Mutex::new((saved, at)), over, cwd, folders };
        conf.now()?;
        Ok(conf)
    }

    /// The settings in force: the file's, with this run's flags over them.
    pub fn now(&self) -> Result<Settings> {
        let mut s = self.saved.lock().unwrap().0.clone();
        for (key, value) in &self.over {
            s.set(key, value).with_context(|| format!("the flag for `{key}`"))?;
        }
        Ok(s)
    }

    /// Read the file again if it changed on disk. True if it did.
    pub fn reload(&self) -> bool {
        self.read_again(&mut self.saved.lock().unwrap())
    }

    fn read_again(&self, saved: &mut (Settings, Option<SystemTime>)) -> bool {
        let Some(file) = &self.file else { return false };
        let at = changed_at(file);
        if at == saved.1 {
            return false;
        }
        match Settings::load(file) {
            Ok(new) => {
                let differs = new != saved.0;
                *saved = (new, at);
                differs
            }
            Err(e) => {
                say!("runner: the settings file changed and cannot be read, so the settings stay as they were: {e}");
                saved.1 = at;
                false
            }
        }
    }

    /// Agent `id` is called this now. A person names it so to `harbor runner config`, which reads the file, so the file says
    /// it too.
    pub fn called(&self, id: &str, handle: &str) {
        let mut saved = self.saved.lock().unwrap();
        self.read_again(&mut saved);
        let Some(file) = &self.file else { return };
        if saved.0.agents.get(id).is_none_or(|a| a.handle.as_deref() == Some(handle)) {
            return;
        }
        let renamed = Settings::change(file, false, |s| {
            if let Some(agent) = s.agents.get_mut(id) {
                agent.handle = Some(handle.to_owned());
            }
            Ok(s.clone())
        });
        match renamed {
            Ok(now) => *saved = (now, None),
            Err(e) => say!("runner: that an agent is called @{handle} now could not be written down: {e}"),
        }
    }

    /// The folder agent `id` works in, made if it is not there. An agent seen for the first time is given one, and
    /// the file is told so that it keeps it.
    pub fn folder(&self, id: &str, handle: &str) -> Result<PathBuf> {
        let folder = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => {
                let mut saved = self.saved.lock().unwrap();
                // What was changed in the file a moment ago, from the app or `harbor runner config`, is kept: the file is
                // written from what it says now, not from what it said when it was last looked at.
                self.read_again(&mut saved);
                if let Some(agent) = saved.0.agents.get(id) {
                    // One it has is its own, whether or not that can be written down.
                    let _ = self.folders.give(&saved.0, id, handle);
                    agent.folder.clone()
                } else {
                    self.new_folder(&mut saved, id, handle)
                        .with_context(|| format!("no folder can be given to @{handle}"))?
                }
            }
        };
        crate::sandbox::make_folder(&folder)
            .with_context(|| format!("could not make the folder {}", folder.display()))?;
        Ok(folder)
    }

    /// Give a new agent its folder, and have the settings file say so. It is picked under the file's lock, from what the
    /// file says then, so a change made at that moment by the app or `harbor runner config` is kept too.
    fn new_folder(
        &self,
        saved: &mut (Settings, Option<SystemTime>),
        id: &str,
        handle: &str,
    ) -> std::io::Result<PathBuf> {
        let Some(file) = &self.file else { return place(&self.folders, &mut saved.0, id, handle) };
        let kept = Settings::change(file, false, |s| Ok((place(&self.folders, s, id, handle)?, s.clone())))
            // No file yet: it is made from what this runner runs with.
            .or_else(|e| match e.kind() {
                std::io::ErrorKind::NotFound => Settings::change(file, true, |s| {
                    *s = saved.0.clone();
                    Ok((place(&self.folders, s, id, handle)?, s.clone()))
                }),
                _ => Err(e),
            });
        match kept {
            Ok((folder, now)) => {
                // With no time, so that it is read again: someone may have changed it since.
                *saved = (now, None);
                Ok(folder)
            }
            Err(e) => {
                let folder = place(&self.folders, &mut saved.0, id, handle)?;
                say!(
                    "runner: @{handle} works in {} for now; it could not be kept in {}: {e}",
                    folder.display(),
                    file.display()
                );
                Ok(folder)
            }
        }
    }
}

/// Give agent `id` a folder in these settings, unless they have one for it.
fn place(folders: &Folders, s: &mut Settings, id: &str, handle: &str) -> std::io::Result<PathBuf> {
    let (folder, kept) = folders.give(s, id, handle)?;
    if let Err(e) = kept {
        say!("runner: that {} is @{handle}'s could not be written down: {e}", folder.display());
    }
    let agent = || Agent { handle: Some(handle.to_owned()), folder: folder.clone(), approve: Approve::Allow };
    s.agents.entry(id.to_owned()).or_insert_with(agent);
    Ok(folder)
}

/// The settings file a command works on: the one `--config` names, or this user's own.
pub fn file(given: Option<String>) -> PathBuf {
    given.map(PathBuf::from).unwrap_or_else(harbor_sdk::settings::default_file)
}

/// The file's settings, or the defaults if there is no file yet.
pub fn load_or_new(file: &Path) -> Result<Settings> {
    match Settings::load(file) {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(e.into()),
    }
}

fn written(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => "(not set)".into(),
        serde_json::Value::Bool(true) => "on".into(),
        serde_json::Value::Bool(false) => "off".into(),
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `harbor runner config [show [--json] | path | set KEY VALUE | agent ID FOLDER | approve ID allow|ask|deny]`
pub fn command(file: &Path, words: &[String], json: bool) -> Result<()> {
    let s = load_or_new(file)?;
    match words.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] | ["show"] if json => println!("{}", serde_json::to_string_pretty(&s.describe())?),
        [] | ["show"] => {
            println!("{}", file.display());
            match (&s.runner, &s.name) {
                (Some(id), name) => println!(
                    "  signed in as runner {} ({id}) of {}, its token in {}",
                    name.as_deref().unwrap_or("?"),
                    s.org.as_deref().unwrap_or("?"),
                    s.token
                ),
                _ => println!("  not signed in: `harbor runner login --url <switchboard>`"),
            }
            let d = s.describe();
            for o in d["options"].as_array().into_iter().flatten() {
                let flag = o["flag"].as_str().map(|f| format!("  [{f}]")).unwrap_or_default();
                println!(
                    "  {:<11} {}{flag}",
                    o["key"].as_str().unwrap_or_default(),
                    written(if o["value"].is_null() && o["key"] == "folder" { &o["default"] } else { &o["value"] })
                );
            }
            for (id, a) in &s.agents {
                println!("  @{:<10} {}  ({id})", a.handle.as_deref().unwrap_or("?"), a.folder.display());
            }
        }
        ["path"] => println!("{}", file.display()),
        ["set", key, value] => Settings::change(file, true, |s| s.set(key, value))?,
        ["approve", who, approve] => {
            let approve: Approve = approve.parse()?;
            Settings::change(file, false, |s| {
                let handle = Some(who.trim_start_matches('@'));
                let named: Vec<_> = s
                    .agents
                    .iter()
                    .filter(|(id, a)| *id == who || a.handle.as_deref() == handle)
                    .map(|(id, _)| id.clone())
                    .collect();
                if named.len() > 1 {
                    return Err(std::io::Error::other(format!(
                        "more than one agent here was called {who}: name it by its id ({})",
                        named.join(", ")
                    )));
                }
                let agent = named.first().and_then(|id| s.agents.get_mut(id)).ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!("this runner has no agent called {who}: give it a folder first (`config agent <id> <folder>`)"),
                    )
                })?;
                agent.approve = approve;
                Ok(())
            })?;
            println!("{who} is set to {}.", words[2]);
            // One that was started by an older release cannot read this, and goes on as it was.
            println!(
                "If this runner has been running since before Harbor was last updated, restart it for this to hold."
            );
        }
        ["agent", who, folder] => {
            let folder = std::path::absolute(folder)?;
            Settings::change(file, true, |s| {
                let id = s
                    .agents
                    .iter()
                    .find(|(id, a)| id == who || a.handle.as_deref() == Some(who.trim_start_matches('@')))
                    .map(|(id, _)| id.clone());
                match id {
                    Some(id) => s.agents.get_mut(&id).unwrap().folder = folder,
                    // Not hosted yet. An id is taken at its word, so a folder can be chosen before an agent's first turn.
                    None if who.len() == 36 && who.chars().all(|c| c.is_ascii_hexdigit() || c == '-') => {
                        _ = s.agents.insert(who.to_string(), Agent { handle: None, folder, approve: Approve::Allow })
                    }
                    None => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!("this runner has not hosted an agent called {who} yet; name it by its id"),
                        ));
                    }
                }
                Ok(())
            })?;
        }
        _ => bail!(
            "usage: harbor runner config [show [--json] | path | set <{}> <value> | agent <handle or id> <folder> | approve <handle or id> <allow|ask|deny>]",
            OPTIONS.iter().map(|o| o.key).collect::<Vec<_>>().join("|")
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harbor-conf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Keeps what it writes down of folders in `dir` too.
    fn conf(dir: &Path, file: &Path, saved: Settings, over: Vec<(&'static str, String)>) -> Conf {
        let conf = Conf::new(Some(file.to_owned()), saved, over, None).unwrap();
        Conf { folders: Folders::of(dir.to_owned()), ..conf }
    }

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn a_runs_flags_lie_over_the_file_and_are_never_saved_to_it() {
        let dir = tmp("over");
        let file = dir.join("runner.toml");
        Settings { url: "http://saved".into(), folder: Some(dir.join("agents")), ..Settings::default() }
            .save(&file)
            .unwrap();
        let conf = conf(
            &dir,
            &file,
            Settings::load(&file).unwrap(),
            vec![("sandbox", "off".into()), ("harness", "mock".into())],
        );
        let now = conf.now().unwrap();
        assert_eq!((now.sandbox, now.harness.as_str(), now.url.as_str()), (false, "mock", "http://saved"));
        // An agent's folder is saved, and the flags are not saved with it.
        conf.folder("a1", "fox").unwrap();
        let saved = Settings::load(&file).unwrap();
        assert_eq!((saved.sandbox, saved.harness.as_str(), saved.agents.len()), (true, "claude", 1));
    }

    #[test]
    fn an_agent_gets_a_folder_of_its_own_that_is_made_and_saved() {
        let dir = tmp("folder");
        let file = dir.join("runner.toml");
        let conf = conf(&dir, &file, Settings { folder: Some(dir.join("agents")), ..Settings::default() }, vec![]);
        let fox = conf.folder("a1", "fox").unwrap();
        assert_eq!((fox.clone(), fox.is_dir()), (dir.join("agents/fox"), true));
        assert_eq!(conf.folder("a1", "vixen").unwrap(), fox, "a renamed agent keeps its folder");
        assert_eq!(Settings::load(&file).unwrap().agents["a1"].folder, fox);
        // While the list of whose each folder is says nothing, an agent goes on in the one it has, and a new one gets none.
        std::fs::write(dir.join("folders.toml"), "not a list").unwrap();
        assert_eq!(conf.folder("a1", "fox").unwrap(), fox);
        assert!(conf.folder("a2", "owl").is_err());
    }

    #[test]
    fn a_setting_changed_a_moment_before_an_agent_gets_its_folder_is_kept() {
        let dir = tmp("kept");
        let file = dir.join("runner.toml");
        Settings { folder: Some(dir.join("agents")), ..Settings::default() }.save(&file).unwrap();
        let conf = conf(&dir, &file, Settings::load(&file).unwrap(), vec![]);
        // Changed from outside, and not yet seen by the runner when it writes the file itself.
        command(&file, &words("set harness codex"), false).unwrap();
        let later = SystemTime::now() + std::time::Duration::from_secs(2);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(later).unwrap();
        conf.folder("a1", "fox").unwrap();
        let saved = Settings::load(&file).unwrap();
        assert_eq!((saved.harness.as_str(), saved.agents.len()), ("codex", 1));
        assert_eq!(conf.now().unwrap().harness, "codex");
    }

    #[test]
    fn with_one_folder_named_for_the_run_every_agent_works_there_and_nothing_is_saved() {
        let dir = tmp("cwd");
        let conf =
            Conf::new(Some(dir.join("runner.toml")), Settings::default(), vec![], Some(dir.join("here"))).unwrap();
        assert_eq!(
            (conf.folder("a1", "fox").unwrap(), conf.folder("a2", "owl").unwrap()),
            (dir.join("here"), dir.join("here"))
        );
        assert!(!dir.join("runner.toml").exists());
    }

    #[test]
    fn a_file_changed_on_disk_is_read_again() {
        let file = tmp("reload").join("runner.toml");
        Settings::default().save(&file).unwrap();
        let conf = Conf::new(Some(file.clone()), Settings::load(&file).unwrap(), vec![], None).unwrap();
        assert!(!conf.reload());
        command(&file, &words("set tools off"), false).unwrap();
        // Some filesystems keep times to the second.
        let later = SystemTime::now() + std::time::Duration::from_secs(2);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(later).unwrap();
        assert!(conf.reload());
        assert!(!conf.now().unwrap().tools);
        assert!(!conf.reload());
    }

    #[test]
    fn config_sets_a_setting_and_an_agents_folder() {
        let file = tmp("command").join("runner.toml");
        // A whole path on this system: on Windows, one with a drive.
        let work = if cfg!(windows) { r"C:\work" } else { "/work" };
        command(&file, &words("set sandbox off"), false).unwrap();
        command(&file, &words(&format!("agent 0190a0c8-1111-7222-8333-444455556666 {work}/fox")), false).unwrap();
        let s = Settings::load(&file).unwrap();
        assert_eq!(
            (s.sandbox, s.agents["0190a0c8-1111-7222-8333-444455556666"].folder.clone()),
            (false, Path::new(work).join("fox"))
        );
        assert!(
            command(&file, &words(&format!("agent fox {work}/other")), false).is_err(),
            "an agent never hosted is named by its id"
        );
        assert!(command(&file, &words("set token harbor_r_x"), false).is_err());
    }
}
