//! What a running runner goes by: its settings file, read again whenever it changes, with this run's flags laid over
//! it. And `runner config`, which shows and edits that file.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use harbor_sdk::settings::{OPTIONS, Settings};

/// The flags of `runner run` that override a setting for one run, with the setting and the value each stands for.
/// A flag whose value is None takes the next argument.
pub const FLAGS: &[(&str, &str, Option<&str>)] = &[
    ("--url", "url", None),
    ("--harness", "harness", None),
    ("--model", "model", None),
    ("--unrestricted", "sandbox", Some("off")),
    ("--no-tools", "tools", Some("off")),
    ("--no-keep-awake", "keep_awake", Some("off")),
    ("--signed-in", "signed_in", Some("on")),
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
        let conf = Self { file, saved: Mutex::new((saved, at)), over, cwd };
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
                eprintln!(
                    "runner: the settings file changed and cannot be read, so the settings stay as they were: {e}"
                );
                saved.1 = at;
                false
            }
        }
    }

    /// The folder agent `id` works in, made if it is not there. An agent seen for the first time is given one, and
    /// the file is told so that it keeps it.
    pub fn folder(&self, id: &str, handle: &str) -> Result<PathBuf> {
        let folder = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => {
                let mut saved = self.saved.lock().unwrap();
                // What was changed in the file a moment ago, from the app or `runner config`, is kept: the file is
                // written from what it says now, not from what it said when it was last looked at.
                self.read_again(&mut saved);
                let (folder, new) = saved.0.folder_of(id, handle);
                match (new, &self.file) {
                    // Written under the file's lock, from what the file says then, so a change made at that moment
                    // by the app or `runner config` is kept too.
                    (true, Some(file)) => {
                        match Settings::change(file, false, |s| Ok((s.folder_of(id, handle).0, s.clone())))
                            // No file yet: it is made from what this runner runs with, which now has the folder.
                            .or_else(|e| match e.kind() {
                                std::io::ErrorKind::NotFound => Settings::change(file, true, |s| {
                                    *s = saved.0.clone();
                                    Ok((folder.clone(), s.clone()))
                                }),
                                _ => Err(e),
                            }) {
                            Ok((kept, now)) => {
                                *saved = (now, changed_at(file));
                                kept
                            }
                            Err(e) => {
                                eprintln!(
                                    "runner: @{handle} works in {} for now; it could not be kept in {}: {e}",
                                    folder.display(),
                                    file.display()
                                );
                                folder
                            }
                        }
                    }
                    _ => folder,
                }
            }
        };
        crate::sandbox::make_folder(&folder)
            .with_context(|| format!("could not make the folder {}", folder.display()))?;
        Ok(folder)
    }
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

/// `runner config [show [--json] | path | set KEY VALUE | agent ID FOLDER]`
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
                _ => println!("  not signed in: `runner login --url <switchboard>`"),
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
                        _ = s.agents.insert(who.to_string(), harbor_sdk::settings::Agent { handle: None, folder })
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
            "usage: runner config [show [--json] | path | set <{}> <value> | agent <handle or id> <folder>]",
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

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn a_runs_flags_lie_over_the_file_and_are_never_saved_to_it() {
        let dir = tmp("over");
        let file = dir.join("runner.json");
        Settings { url: "http://saved".into(), folder: Some(dir.join("agents")), ..Settings::default() }
            .save(&file)
            .unwrap();
        let conf = Conf::new(
            Some(file.clone()),
            Settings::load(&file).unwrap(),
            vec![("sandbox", "off".into()), ("harness", "mock".into())],
            None,
        )
        .unwrap();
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
        let file = dir.join("runner.json");
        let conf = Conf::new(
            Some(file.clone()),
            Settings { folder: Some(dir.join("agents")), ..Settings::default() },
            vec![],
            None,
        )
        .unwrap();
        let fox = conf.folder("a1", "fox").unwrap();
        assert_eq!((fox.clone(), fox.is_dir()), (dir.join("agents/fox"), true));
        assert_eq!(conf.folder("a1", "vixen").unwrap(), fox, "a renamed agent keeps its folder");
        assert_eq!(Settings::load(&file).unwrap().agents["a1"].folder, fox);
    }

    #[test]
    fn a_setting_changed_a_moment_before_an_agent_gets_its_folder_is_kept() {
        let dir = tmp("kept");
        let file = dir.join("runner.json");
        Settings { folder: Some(dir.join("agents")), ..Settings::default() }.save(&file).unwrap();
        let conf = Conf::new(Some(file.clone()), Settings::load(&file).unwrap(), vec![], None).unwrap();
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
            Conf::new(Some(dir.join("runner.json")), Settings::default(), vec![], Some(dir.join("here"))).unwrap();
        assert_eq!(
            (conf.folder("a1", "fox").unwrap(), conf.folder("a2", "owl").unwrap()),
            (dir.join("here"), dir.join("here"))
        );
        assert!(!dir.join("runner.json").exists());
    }

    #[test]
    fn a_file_changed_on_disk_is_read_again() {
        let file = tmp("reload").join("runner.json");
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
        let file = tmp("command").join("runner.json");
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
