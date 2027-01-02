//! Which session of its harness each agent was in, so that it is taken up again when the harness is started anew: after
//! this runner was, or after the agent had nothing to do for a while. What was said is kept by the harness itself. Here is
//! only which session it was, with the runner's own files, where no agent in the sandbox reads or changes it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::json;

/// After this many turns in a row that failed, another session is tried in place of this one. Nobody can ask for that, and
/// a broken one would fail every turn from then on. Where the other fails too, it was not the session, and it is kept.
const BROKEN: u32 = 5;

/// A session that failed that often is tried once more when this has passed since: a usage limit ran out meanwhile, or a
/// provider is back. Failing then too, it gives way.
const AGAIN_AFTER: u64 = 10 * 60;

/// Seconds since 1970.
fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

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
    /// The agent's instructions, and whether a turn has gone through that gave it them.
    pub instructions: String,
    #[serde(default)]
    pub told: bool,
    /// It took the place of one that was lost, and whoever had spoken with the agent is yet to hear that.
    #[serde(default)]
    pub afresh: bool,
    /// The turns that failed since one went well.
    #[serde(default)]
    pub failed: u32,
    /// When the last of them did, in seconds since 1970.
    #[serde(default)]
    pub failed_at: u64,
}

impl Note {
    /// Whether the session can be taken up by what is started now.
    pub fn fits(&self, cmd: &[String], folder: &std::path::Path, shared: bool) -> bool {
        (self.failed < BROKEN || (self.failed == BROKEN && now().saturating_sub(self.failed_at) > AGAIN_AFTER))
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
    /// The session tried in place of one that fails every turn, which is noted once a turn goes well in it.
    instead: Option<Note>,
    /// Whether the harness can be closed and its session taken up after: not where that has failed before.
    sure: bool,
}

/// An id as the name of a file. The ids are the switchboard's, and a path in place of one is not followed.
fn plain(id: &str) -> String {
    match id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>() {
        none if none.is_empty() => "none".into(),
        id => id,
    }
}

/// Where a runner notes them: each its own, since several can run on one computer.
fn folder(runner: &str) -> PathBuf {
    harbor_sdk::settings::dir().join("sessions").join(plain(runner))
}

impl Memory {
    pub fn of(runner: &str, agent: &str) -> Self {
        Self { file: folder(runner).join(format!("{}.json", plain(agent))), tried: false, instead: None, sure: true }
    }

    pub fn note(&self) -> Option<Note> {
        serde_json::from_str(&std::fs::read_to_string(&self.file).ok()?).ok()
    }

    /// Without it the agent forgets at the next start, and answers all the same.
    fn keep(&mut self, note: &Note) {
        if let Err(e) = harbor_sdk::secret::write_private(&self.file, &json!(note).to_string()) {
            say!("runner: could not note an agent's session in {}: {e}", self.file.display());
            self.sure = false;
        }
    }

    /// A session was opened: the one that was `asked` for, if any was, or another.
    pub fn opened(&mut self, note: Note, asked: bool, same: bool) {
        if asked {
            self.sure = same;
        }
        self.instead = None;
        match !same && self.note().is_some_and(|old| old.failed >= BROKEN) {
            true => self.instead = Some(note),
            false => self.keep(&note),
        }
    }

    /// Whether the agent loses nothing when its harness is closed.
    pub fn sure(&self) -> bool {
        self.sure && self.instead.is_none()
    }

    pub fn forget(&mut self) {
        self.instead = None;
        let _ = std::fs::remove_file(&self.file);
    }

    /// How a turn went in which the harness had the session.
    pub fn went(&mut self, well: bool) {
        if !std::mem::take(&mut self.tried) {
            return;
        }
        let (instead, kept) = (self.instead.take(), self.note());
        let failed = match (&instead, &kept) {
            (None, Some(kept)) if !well => kept.failed + 1,
            _ => 0,
        };
        let Some(mut note) = instead.filter(|_| well).or(kept) else { return };
        note.failed = failed;
        note.failed_at = if failed > 0 { now() } else { 0 };
        if well {
            (note.told, note.afresh) = (true, false);
        }
        self.keep(&note);
    }
}

/// Forget every agent of a runner that is signed out.
pub fn forget_all(runner: &str) {
    let _ = std::fs::remove_dir_all(folder(runner));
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
        Note {
            session: "s1".into(),
            cmd,
            folder: "/a".into(),
            shared: false,
            instructions: "Be brief.".into(),
            told: false,
            afresh: true,
            failed: 0,
            failed_at: 0,
        }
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

    /// What is noted, with turns that reached the session and went like this.
    fn memory(name: &str) -> Memory {
        let file = std::env::temp_dir().join(format!("harbor-memory-{}-{name}", std::process::id())).join("a1.json");
        let mut memory = Memory { file, tried: false, instead: None, sure: true };
        memory.opened(note(), false, false);
        memory
    }

    fn turns(memory: &mut Memory, went: &[bool]) -> (String, u32) {
        for well in went {
            memory.tried = true;
            memory.went(*well);
        }
        let now = memory.note().unwrap();
        (now.session, now.failed)
    }

    #[test]
    fn what_an_agent_is_to_be_told_is_noted_once_a_turn_went_well() {
        let mut m = memory("told");
        let now = |m: &Memory| m.note().map(|n| (n.told, n.afresh)).unwrap();
        m.went(true);
        assert_eq!(now(&m), (false, true), "a turn that never reached the session says nothing of it");
        turns(&mut m, &[false]);
        assert_eq!(now(&m), (false, true));
        turns(&mut m, &[true]);
        assert_eq!(now(&m), (true, false));
        m.forget();
        assert!(m.note().is_none());
    }

    #[test]
    fn a_session_that_fails_every_turn_gives_way_to_one_that_does_not() {
        let mut m = memory("broken");
        assert_eq!(turns(&mut m, &[false, false, true, false, false, false, false]), ("s1".into(), 4));
        assert!(m.note().unwrap().fits(&note().cmd, &note().folder, false));
        assert_eq!(turns(&mut m, &[false]), ("s1".into(), BROKEN));
        assert!(!m.note().unwrap().fits(&note().cmd, &note().folder, false), "another is tried");

        let later = Note { failed_at: now() - AGAIN_AFTER - 1, ..m.note().unwrap() };
        assert!(later.fits(&later.cmd, &later.folder, false), "what was wrong may be over by now");
        let once_more = Note { failed: BROKEN + 1, ..later };
        assert!(!once_more.fits(&once_more.cmd, &once_more.folder, false), "and is tried once");

        let other = || Note { session: "s2".into(), ..note() };
        m.opened(other(), false, false);
        assert!(!m.sure(), "it is not noted yet");
        assert_eq!(turns(&mut m, &[false]), ("s1".into(), 0), "the other fails as well, so it was not the session");
        assert_eq!(turns(&mut m, &[false; BROKEN as usize]), ("s1".into(), BROKEN));
        m.opened(other(), false, false);
        assert_eq!(turns(&mut m, &[true]), ("s2".into(), 0));
        m.forget();
    }

    #[rstest]
    #[case::up("../../..")]
    #[case::from_the_root("/Users/me/Documents")]
    #[case::nothing("")]
    fn what_a_switchboard_gives_for_an_id_leads_nowhere_else(#[case] id: &str) {
        let all = harbor_sdk::settings::dir().join("sessions");
        assert_eq!(folder(id).parent(), Some(all.as_path()));
        assert_eq!(Memory::of("r1", id).file.parent(), Some(all.join("r1").as_path()));
    }

    #[test]
    fn a_harness_that_could_not_take_its_session_up_is_not_closed_again() {
        let mut m = memory("sure");
        assert!(m.sure());
        m.opened(note(), true, false);
        assert!(!m.sure());
        m.opened(note(), true, true);
        assert!(m.sure());
        m.forget();
    }
}
