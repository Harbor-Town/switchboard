//! Which session of its harness each agent was in, so that it is taken up again when the harness is started anew: after
//! this runner was, or after the agent had nothing to do for a while. What was said is kept by the harness itself. Here is
//! only which session it was, with the runner's own files, where no agent in the sandbox reads or changes it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::json;

/// After this many turns in a row that failed, a session is taken to be broken and another is begun. Nobody can ask for
/// that, and it would fail every turn from then on.
const BROKEN: u32 = 5;

#[derive(Clone, Serialize, Deserialize)]
pub struct Note {
    /// The harness's id of it.
    pub session: String,
    /// What started the harness: another harness knows nothing of the session.
    pub cmd: Vec<String>,
    /// The folder it is about, which a harness files it under.
    pub folder: PathBuf,
    /// Whether others in the space could ask the agent then. What its owner alone said to it is not for them.
    pub shared: bool,
    /// What the agent was told that it is.
    pub instructions: String,
    /// The turns that failed since one went well.
    #[serde(default)]
    pub failed: u32,
}

impl Note {
    /// Whether the session can be taken up by what is started now.
    pub fn fits(&self, cmd: &[String], folder: &std::path::Path, shared: bool) -> bool {
        self.failed < BROKEN
            && crate::keys::same_harness(&self.cmd, cmd)
            && self.folder == folder
            && (self.shared || !shared)
    }
}

/// What is noted of one agent.
pub struct Memory {
    file: PathBuf,
    /// The harness has been handed the session in this turn, so that a turn that fails may be the session's doing.
    pub tried: bool,
}

/// Where a runner notes them: each its own, since several can run on one computer.
fn folder(runner: &str) -> PathBuf {
    harbor_sdk::settings::dir().join("sessions").join(runner)
}

impl Memory {
    /// The ids are the switchboard's, and a path in place of one is not followed.
    pub fn of(runner: &str, agent: &str) -> Self {
        let plain = |id: &str| id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>();
        Self { file: folder(&plain(runner)).join(format!("{}.json", plain(agent))), tried: false }
    }

    pub fn note(&self) -> Option<Note> {
        serde_json::from_str(&std::fs::read_to_string(&self.file).ok()?).ok()
    }

    /// Without it the agent forgets at the next start, and answers all the same.
    pub fn keep(&self, note: &Note) {
        if let Err(e) = harbor_sdk::secret::write_private(&self.file, &json!(note).to_string()) {
            say!("runner: could not note an agent's session in {}: {e}", self.file.display());
        }
    }

    pub fn forget(&self) {
        let _ = std::fs::remove_file(&self.file);
    }

    /// How a turn went in which the harness had the session.
    pub fn went(&mut self, well: bool) {
        if !std::mem::take(&mut self.tried) {
            return;
        }
        if let Some(mut note) = self.note().filter(|note| !well || note.failed > 0) {
            note.failed = if well { 0 } else { note.failed + 1 };
            self.keep(&note);
        }
    }
}

/// Forget the agents that are not this runner's any more.
pub fn keep_only(runner: &str, hosts: impl Fn(&str) -> bool) {
    for file in std::fs::read_dir(folder(runner)).into_iter().flatten().flatten() {
        let path = file.path();
        if path.extension().is_some_and(|e| e == "json")
            && !path.file_stem().is_some_and(|id| hosts(&id.to_string_lossy()))
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    fn note() -> Note {
        let cmd = ["npx", "-y", "@google/gemini-cli@0.1.0", "--acp"].map(str::to_owned).to_vec();
        Note { session: "s1".into(), cmd, folder: "/a".into(), shared: false, instructions: String::new(), failed: 0 }
    }

    #[rstest]
    #[case::as_it_was("@google/gemini-cli@0.1.0", "/a", false, true)]
    #[case::a_newer_version("@google/gemini-cli@0.2.0", "/a", false, true)]
    #[case::another_harness("opencode-ai@1.0.0", "/a", false, false)]
    #[case::another_folder("@google/gemini-cli@0.1.0", "/b", false, false)]
    #[case::others_may_ask_now("@google/gemini-cli@0.1.0", "/a", true, false)]
    fn a_session_is_taken_up_by_what_can_know_it_and_for_who_may(
        #[case] package: &str,
        #[case] folder: &str,
        #[case] shared: bool,
        #[case] fits: bool,
    ) {
        let cmd = ["npx", "-y", package, "--acp"].map(str::to_owned);
        assert_eq!(note().fits(&cmd, std::path::Path::new(folder), shared), fits);
    }

    #[test]
    fn a_session_that_fails_every_turn_is_given_up_and_one_good_turn_clears_it() {
        let file = std::env::temp_dir().join(format!("harbor-memory-{}", std::process::id())).join("a1.json");
        let mut memory = Memory { file, tried: false };
        memory.keep(&note());
        let mut turn = |tried: bool, well: bool| {
            memory.tried = tried;
            memory.went(well);
            let now = memory.note().unwrap();
            now.fits(&now.cmd, &now.folder, false)
        };
        let fits: Vec<bool> = (0..BROKEN).map(|n| turn(true, n == 0)).collect();
        assert!(fits.iter().all(|f| *f), "not broken yet: {fits:?}");
        assert!(turn(false, false), "a turn that never reached the session says nothing of it");
        assert!(!turn(true, false));
        memory.forget();
        assert!(memory.note().is_none());
    }
}
