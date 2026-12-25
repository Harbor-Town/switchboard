//! What a bridge keeps between runs: how far it has read the log, and which agent each account last wrote to.
//!
//! One JSON file, written whole to a file beside it and moved into place, so a bridge that is stopped mid-write
//! starts again from the last whole one. Nothing in it is a secret.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
struct Kept {
    /// The seq the bridge has carried everything up to. None until it first asks the switchboard where the log is.
    cursor: Option<i64>,
    /// For each account, by the app's id for it, the id of the agent it last wrote to.
    #[serde(default)]
    talking_to: BTreeMap<String, String>,
}

pub struct State {
    /// None keeps it in memory alone.
    file: Option<PathBuf>,
    kept: Mutex<Kept>,
}

impl State {
    /// Kept nowhere: a bridge with this starts from where the log is each time it starts.
    pub fn in_memory() -> Self {
        Self { file: None, kept: Mutex::default() }
    }

    /// What `file` holds, or a new state if there is no file yet. A file that is there and cannot be read is an
    /// error: starting over in its place would skip, or send again, what the bridge was in the middle of.
    pub fn load(file: PathBuf) -> std::io::Result<Self> {
        let kept = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: {e}", file.display()))
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Kept::default(),
            Err(e) => return Err(e),
        };
        Ok(Self { file: Some(file), kept: Mutex::new(kept) })
    }

    pub fn cursor(&self) -> Option<i64> {
        self.kept.lock().unwrap().cursor
    }

    pub fn set_cursor(&self, seq: i64) {
        self.change(|k| k.cursor = Some(seq));
    }

    pub fn talking_to(&self, account: &str) -> Option<String> {
        self.kept.lock().unwrap().talking_to.get(account).cloned()
    }

    /// The agent `account` writes to from now on when it names none, or no agent.
    pub fn talk_to(&self, account: &str, agent: Option<&str>) {
        self.change(|k| match agent {
            Some(agent) => drop(k.talking_to.insert(account.to_owned(), agent.to_owned())),
            None => drop(k.talking_to.remove(account)),
        });
    }

    /// A state that could not be saved is still right in memory: the bridge goes on, and says so. If it then stops,
    /// it starts again from the last save, and what it carried since is carried once more.
    fn change(&self, change: impl FnOnce(&mut Kept)) {
        let mut kept = self.kept.lock().unwrap();
        change(&mut kept);
        let Some(file) = &self.file else { return };
        let beside = file.with_extension("writing");
        let written = std::fs::write(&beside, serde_json::to_vec_pretty(&*kept).expect("a state is JSON"))
            .and_then(|()| std::fs::rename(&beside, file));
        if let Err(e) = written {
            eprintln!("harbor-bridge: could not save {}: {e}", file.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_is_read_back_as_it_was_left() {
        let file = std::env::temp_dir().join(format!("harbor-bridge-state-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let state = State::load(file.clone()).unwrap();
        assert_eq!((state.cursor(), state.talking_to("U1")), (None, None));
        state.set_cursor(7);
        state.talk_to("U1", Some("fox"));
        state.talk_to("U2", Some("hen"));
        state.talk_to("U2", None);
        let again = State::load(file.clone()).unwrap();
        assert_eq!(
            (again.cursor(), again.talking_to("U1"), again.talking_to("U2")),
            (Some(7), Some("fox".into()), None)
        );
        std::fs::write(&file, "{").unwrap();
        assert!(State::load(file.clone()).is_err(), "a file that cannot be read is not started over");
        std::fs::remove_file(&file).unwrap();
    }
}
