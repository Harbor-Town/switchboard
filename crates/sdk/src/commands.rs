//! The words that can follow `harbor`, and whose each is.
//!
//! `harbor` is one program, put on a machine by the runner's installer and by the switchboard's. What it does with a
//! word is decided here and nowhere else, so the two installs cannot give one word two meanings: a word is in this
//! list once, with one owner, whatever is installed. A test holds the list to that, one in the switchboard holds the
//! switchboard's own commands to it, and one in `harbor` holds a person's.

/// Who does what a word asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// `harbor` itself, as the person at the keyboard, through the switchboard's API.
    Person,
    /// The runner on this machine: the words after it are the runner's own.
    Runner,
    /// The switchboard on this machine, whose program is in its container. The whole line is handed to it.
    Switchboard,
}

pub const COMMANDS: &[(&str, Owner)] = &[
    ("agent", Owner::Person),
    ("agents", Owner::Person),
    ("ask", Owner::Person),
    ("chat", Owner::Person),
    ("get", Owner::Person),
    ("init", Owner::Person),
    ("invite", Owner::Person),
    ("invites", Owner::Person),
    ("login", Owner::Person),
    ("logout", Owner::Person),
    ("people", Owner::Person),
    ("remove", Owner::Person),
    ("rename", Owner::Person),
    ("role", Owner::Person),
    ("rotate", Owner::Person),
    ("send", Owner::Person),
    ("set", Owner::Person),
    ("stop", Owner::Person),
    ("tail", Owner::Person),
    ("token", Owner::Person),
    ("tokens", Owner::Person),
    ("whoami", Owner::Person),
    ("runner", Owner::Runner),
    ("admin", Owner::Switchboard),
    ("audit", Owner::Switchboard),
    ("member", Owner::Switchboard),
    ("org", Owner::Switchboard),
    ("telemetry", Owner::Switchboard),
];

/// Whose a word is, if it is anyone's.
pub fn owner(word: &str) -> Option<Owner> {
    COMMANDS.iter().find(|(name, _)| *name == word).map(|(_, owner)| *owner)
}

/// The words that are this owner's.
pub fn of(owner: Owner) -> impl Iterator<Item = &'static str> {
    COMMANDS.iter().filter(move |(_, o)| *o == owner).map(|(name, _)| *name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_has_one_owner() {
        let mut words: Vec<_> = COMMANDS.iter().map(|(name, _)| *name).collect();
        words.sort_unstable();
        let all = words.len();
        words.dedup();
        assert_eq!(words.len(), all, "a word is in the list twice, so one of its two meanings is never reached");
    }

    #[test]
    fn no_word_is_one_harbor_keeps_for_itself() {
        for word in ["help", "version"] {
            assert_eq!(owner(word), None, "`harbor {word}` is answered before the list is read");
        }
        assert!(COMMANDS.iter().all(|(name, _)| !name.starts_with('-')));
    }
}
