//! What a bridge keeps between runs: how far it has read the log, which agent each account last wrote to, and where
//! to write to each, for an app that does not say when asked.
//!
//! One JSON file, written whole to a file beside it and moved into place, so a bridge that is stopped mid-write
//! starts again from the last whole one. Nothing in it is a secret.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
struct Kept {
    /// The seq the bridge has carried everything up to. None until it first asks the switchboard where the log is.
    cursor: Option<i64>,
    /// For each account, by the app's id for it, the id of the agent it last wrote to.
    #[serde(default)]
    talking_to: BTreeMap<String, String>,
    /// For each account, where to write to it.
    #[serde(default)]
    places: BTreeMap<String, Place>,
}

/// Where an account is written to: a conversation, and the address of the service it is at.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub service: String,
    pub conversation: String,
}

/// One state, however often it is cloned: an adapter that keeps places shares its bridge's.
#[derive(Clone)]
pub struct State {
    /// None keeps it in memory alone.
    file: Option<PathBuf>,
    kept: Arc<Mutex<Kept>>,
}

impl State {
    /// Kept nowhere: a bridge with this starts from where the log is each time it starts.
    pub fn in_memory() -> Self {
        Self { file: None, kept: Arc::default() }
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
        Ok(Self { file: Some(file), kept: Arc::new(Mutex::new(kept)) })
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

    /// Where `account` is written to, if it was ever noted.
    pub fn place(&self, account: &str) -> Option<Place> {
        self.kept.lock().unwrap().places.get(account).cloned()
    }

    /// Note where `account` is written to from now on. Nothing is saved when that is where it was.
    pub fn set_place(&self, account: &str, place: Place) {
        if self.place(account).as_ref() != Some(&place) {
            self.change(|k| drop(k.places.insert(account.to_owned(), place)));
        }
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
        let place = Place { service: "https://a".into(), conversation: "c".into() };
        state.clone().set_place("U1", place.clone());
        let again = State::load(file.clone()).unwrap();
        assert_eq!(
            (again.cursor(), again.talking_to("U1"), again.talking_to("U2")),
            (Some(7), Some("fox".into()), None)
        );
        assert_eq!((again.place("U1"), again.place("U2")), (Some(place), None));
        std::fs::write(&file, "{").unwrap();
        assert!(State::load(file.clone()).is_err(), "a file that cannot be read is not started over");
        std::fs::remove_file(&file).unwrap();
    }
}
