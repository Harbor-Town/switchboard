//! What a running runner goes by: its settings file, read again whenever it changes, with this run's flags laid over
//! it. And `harbor runner config`, which shows and edits that file.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use harbor_sdk::settings::{Approve, OPTIONS, Settings, agent_folder};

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
                say!("runner: the settings file changed and cannot be read, so the settings stay as they were: {e}");
                saved.1 = at;
                false
            }
        }
    }

    /// The folder agent `id` works in, made if it is not there.
    pub fn folder(&self, id: &str) -> Result<PathBuf> {
        let folder = self.cwd.clone().map_or_else(|| agent_folder(id), Ok)?;
        // Anything it leads to would be open to the agent.
        anyhow::ensure!(self.cwd.is_some() || !folder.is_symlink(), "{} is a link, and not a folder", folder.display());
        crate::sandbox::make_folder(&folder)
            .with_context(|| format!("could not make the folder {}", folder.display()))?;
        Ok(folder)
    }

    /// Have the settings file name an agent seen for the first time, so that a person can say there what it may do.
    pub fn note(&self, id: &str, handle: &str) {
        let Some(file) = self.file.as_ref().filter(|_| self.cwd.is_none()) else { return };
        let mut saved = self.saved.lock().unwrap();
        if saved.0.agents.contains_key(id) {
            return;
        }
        let was = saved.0.clone();
        let kept = Settings::change(file, true, |s| {
            // No file yet: it is made from what this runner runs with.
            if s.url.is_empty() {
                *s = was;
            }
            s.agents.entry(id.to_owned()).or_default().handle = Some(handle.to_owned());
            Ok(s.clone())
        });
        match kept {
            // With no time, so that it is read again: someone may have changed it since.
            Ok(now) => *saved = (now, None),
            Err(e) => say!("runner: @{handle} could not be written down in {}: {e}", file.display()),
        }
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

/// `harbor runner config [show [--json] | path | set KEY VALUE | approve ID allow|ask|deny]`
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
                println!("  {:<11} {}{flag}", o["key"].as_str().unwrap_or_default(), written(&o["value"]));
            }
            for (id, a) in &s.agents {
                println!("  @{:<10} {}", a.handle.as_deref().unwrap_or("?"), agent_folder(id)?.display());
            }
        }
        ["path"] => println!("{}", file.display()),
        ["set", key, value] => Settings::change(file, true, |s| s.set(key, value))?,
        ["approve", who, approve] => {
            let approve: Approve = approve.parse()?;
            Settings::change(file, true, |s| {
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
                let id = match named.first() {
                    Some(id) => id.clone(),
                    // Not seen yet. An id is taken at its word, so this can be said before an agent's first turn.
                    None if who.len() == 36 && who.chars().all(|c| c.is_ascii_hexdigit() || c == '-') => {
                        who.to_string()
                    }
                    None => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!("this runner has not hosted an agent called {who} yet; name it by its id"),
                        ));
                    }
                };
                s.agents.entry(id).or_default().approve = approve;
                Ok(())
            })?;
            println!("{who} is set to {}.", words[2]);
            // One that was started by an older release cannot read this, and goes on as it was.
            println!(
                "If this runner has been running since before Harbor was last updated, restart it for this to hold."
            );
        }
        _ => bail!(
            "usage: harbor runner config [show [--json] | path | set <{}> <value> | approve <handle or id> <allow|ask|deny>]",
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
        let file = tmp("over").join("runner.toml");
        Settings { url: "http://saved".into(), ..Settings::default() }.save(&file).unwrap();
        let over = vec![("sandbox", "off".into()), ("harness", "mock".into())];
        let conf = Conf::new(Some(file.clone()), Settings::load(&file).unwrap(), over, None).unwrap();
        let now = conf.now().unwrap();
        assert_eq!((now.sandbox, now.harness.as_str(), now.url.as_str()), (false, "mock", "http://saved"));
        // An agent is written down, and the flags are not saved with it.
        conf.note("a1", "fox");
        let saved = Settings::load(&file).unwrap();
        assert_eq!((saved.sandbox, saved.harness.as_str(), saved.agents.len()), (true, "claude", 1));
    }

    #[test]
    fn a_setting_changed_a_moment_before_an_agent_is_written_down_is_kept() {
        let file = tmp("kept").join("runner.toml");
        Settings { url: "http://saved".into(), ..Settings::default() }.save(&file).unwrap();
        let conf = Conf::new(Some(file.clone()), Settings::load(&file).unwrap(), vec![], None).unwrap();
        // Changed from outside, and not yet seen by the runner when it writes the file itself.
        command(&file, &words("set harness codex"), false).unwrap();
        conf.note("a1", "fox");
        let saved = Settings::load(&file).unwrap();
        assert_eq!((saved.harness.as_str(), saved.agents["a1"].handle.as_deref()), ("codex", Some("fox")));
        assert_eq!(conf.now().unwrap().harness, "codex");
    }

    #[test]
    fn with_one_folder_named_for_the_run_every_agent_works_there_and_nothing_is_saved() {
        let dir = tmp("cwd");
        let conf =
            Conf::new(Some(dir.join("runner.toml")), Settings::default(), vec![], Some(dir.join("here"))).unwrap();
        conf.note("a1", "fox");
        assert_eq!((conf.folder("a1").unwrap(), conf.folder("a2").unwrap()), (dir.join("here"), dir.join("here")));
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
    fn config_sets_a_setting_and_what_an_agent_may_do() {
        let file = tmp("command").join("runner.toml");
        let id = "0190a0c8-1111-7222-8333-444455556666";
        command(&file, &words("set sandbox off"), false).unwrap();
        command(&file, &words(&format!("approve {id} ask")), false).unwrap();
        let s = Settings::load(&file).unwrap();
        assert_eq!((s.sandbox, s.agents[id].approve), (false, Approve::Ask));
        // One never hosted is named by its id, and where agents work is not anyone's to choose.
        for no in ["approve fox ask", "agent fox /work/fox", "set folder /work", "set token harbor_r_x"] {
            assert!(command(&file, &words(no), false).is_err(), "{no}");
        }
    }
}
