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
    ("account", Owner::Person),
    ("acp", Owner::Person),
    ("agent", Owner::Person),
    ("agents", Owner::Person),
    ("answer", Owner::Person),
    ("ask", Owner::Person),
    ("chat", Owner::Person),
    ("computer", Owner::Person),
    ("computers", Owner::Person),
    ("connection", Owner::Person),
    ("connections", Owner::Person),
    ("get", Owner::Person),
    ("group", Owner::Person),
    ("groups", Owner::Person),
    ("identity", Owner::Person),
    ("init", Owner::Person),
    ("invite", Owner::Person),
    ("invites", Owner::Person),
    ("key", Owner::Person),
    ("log", Owner::Person),
    ("login", Owner::Person),
    ("logout", Owner::Person),
    ("people", Owner::Person),
    ("remove", Owner::Person),
    ("rename", Owner::Person),
    ("role", Owner::Person),
    ("rotate", Owner::Person),
    ("say", Owner::Person),
    ("send", Owner::Person),
    ("set", Owner::Person),
    ("setup", Owner::Person),
    ("stop", Owner::Person),
    ("tail", Owner::Person),
    ("token", Owner::Person),
    ("tokens", Owner::Person),
    ("try", Owner::Person),
    ("update", Owner::Person),
    ("whoami", Owner::Person),
    ("runner", Owner::Runner),
    ("admin", Owner::Switchboard),
    ("audit", Owner::Switchboard),
    ("member", Owner::Switchboard),
    ("org", Owner::Switchboard),
    ("telemetry", Owner::Switchboard),
];

/// What a person can do through the switchboard's API, by its route, and the command that does it. The Harbor app may
/// do nothing for a person that is not here: a test of the app's holds each route it calls to this list, so whoever
/// gives the app a new ability gives `harbor` one. `{}` stands for an id.
pub const ABILITIES: &[(&str, &str)] = &[
    ("GET /v1/version", "version"),
    ("GET /v1/sign-in", "login"),
    ("POST /v1/sign-in", "login"),
    ("GET /v1/me", "whoami"),
    ("POST /v1/me/delete", "account delete"),
    ("GET /v1/directory", "agents"),
    ("POST /v1/agents", "agent"),
    ("POST /v1/agents/{}", "set"),
    ("GET /v1/agents/{}/instructions", "identity"),
    ("GET /v1/tasks", "agents"),
    ("POST /v1/tasks/{}/stop", "stop"),
    ("POST /v1/tasks/{}/answer", "answer"),
    ("POST /v1/messages", "ask"),
    ("GET /v1/events", "log"),
    ("GET /v1/stream", "tail"),
    ("GET /v1/conversations", "groups"),
    ("POST /v1/conversations", "group new"),
    ("POST /v1/conversations/{}/members", "group add"),
    ("DELETE /v1/conversations/{}/members/{}", "group remove"),
    ("PUT /v1/conversations/{}/read", "log"),
    ("GET /v1/people", "people"),
    ("POST /v1/people/{}/remove", "remove"),
    ("PUT /v1/people/{}/role", "role"),
    ("GET /v1/invites", "invites"),
    ("POST /v1/invites", "invite"),
    ("POST /v1/invites/{}/revoke", "invite revoke"),
    ("POST /v1/invites/check", "login"),
    ("GET /v1/tokens", "tokens"),
    ("POST /v1/tokens", "token new"),
    ("POST /v1/tokens/{}/revoke", "token revoke"),
    ("GET /v1/runners", "computers"),
    ("POST /v1/runners", "runner login"),
    ("POST /v1/runners/{}/remove", "computer remove"),
    ("POST /v1/runners/{}/key", "key set"),
    ("GET /v1/connections", "connections"),
    ("POST /v1/connections/look", "connection add"),
    ("POST /v1/connections", "connection add"),
    ("POST /v1/connections/{}/refresh", "connection refresh"),
    ("POST /v1/connections/{}/remove", "connection remove"),
    ("GET /v1/agents/{}/connections", "connection set"),
    ("POST /v1/agents/{}/connections/{}", "connection on"),
    ("GET /v1/agents/{}/connections/{}/screen", "connection show"),
    ("POST /v1/agents/{}/connections/{}/screen", "connection press"),
    ("GET /v1/enrolments", "computers"),
    ("POST /v1/enrolments", "computer add"),
    ("POST /v1/enrolments/{}/withdraw", "computer remove"),
    ("POST /v1/enrol", "runner login"),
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
    fn every_ability_has_a_command_a_person_can_run() {
        for (route, command) in ABILITIES {
            let word = command.split(' ').next().unwrap_or_default();
            let theirs = matches!(owner(word), Some(Owner::Person | Owner::Runner)) || word == "version";
            assert!(theirs, "{route}: there is no `harbor {command}`");
        }
    }

    #[test]
    fn no_word_is_one_harbor_keeps_for_itself() {
        for word in ["help", "version"] {
            assert_eq!(owner(word), None, "`harbor {word}` is answered before the list is read");
        }
        assert!(COMMANDS.iter().all(|(name, _)| !name.starts_with('-')));
    }
}
