//! What an event of each kind carries in `body`, as PROTOCOL.md lists it. The database holds only that a body is a
//! JSON object (and that a message's has a `text`); these are what the server writes into it.
//!
//!   message         `Message`
//!   task.started    `Empty`
//!   task.stop       `Empty`
//!   task.answer     `Answer`
//!   member.changed  `MemberChanged`
//!   actor.changed   `db::Actor`, as the directory shows it
//!   step            whatever object the runner posted: it is the harness's own account of a tool call, a plan or a
//!                   thought, which the switchboard passes on and never reads

use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;

fn no(b: &bool) -> bool {
    !*b
}

#[derive(Serialize, Debug)]
pub struct Message {
    pub text: String,
    /// The actors addressed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<Uuid>,
    /// A task for each agent addressed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub opens: Vec<Opens>,
    /// The task this message is the reply to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closes: Option<Uuid>,
    /// With `closes`: the turn was stopped, and this is as far as it got.
    #[serde(skip_serializing_if = "no")]
    pub stopped: bool,
    /// With `closes`: the turn failed, and the text says how.
    #[serde(skip_serializing_if = "no")]
    pub failed: bool,
}

#[derive(Serialize, Debug)]
pub struct Opens {
    pub task: Uuid,
    /// The agent that owes the reply.
    pub assignee: Uuid,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum MemberChanged {
    Added(Uuid),
    Removed(Uuid),
}

#[derive(Serialize, Debug)]
pub struct Answer {
    /// What is answered, by the id its step gave it.
    pub ask: String,
    #[serde(flatten)]
    pub answer: Said,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Said {
    /// The one of a `permission` step's options that was chosen, by its id.
    Option(String),
    /// A `form` step's form filled in, or null where it was left unanswered.
    Form(Option<Map<String, Value>>),
}

#[derive(Serialize, Debug)]
pub struct Empty {}

/// A body as the log stores it.
pub fn json(body: impl Serialize) -> Value {
    serde_json::to_value(body).expect("an event's body is always JSON")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json as j;

    #[test]
    fn a_body_carries_only_what_applies() {
        let (a, t) = (Uuid::nil(), Uuid::max());
        let plain =
            Message { text: "hi".into(), to: vec![], opens: vec![], closes: None, stopped: false, failed: false };
        assert_eq!(json(plain), j!({"text": "hi"}));
        let full = Message {
            text: "hi".into(),
            to: vec![a],
            opens: vec![Opens { task: t, assignee: a }],
            closes: Some(t),
            stopped: true,
            failed: true,
        };
        assert_eq!(
            json(full),
            j!({"text": "hi", "to": [a], "opens": [{"task": t, "assignee": a}], "closes": t, "stopped": true, "failed": true})
        );
        assert_eq!(json(MemberChanged::Added(a)), j!({"added": a}));
        assert_eq!(json(MemberChanged::Removed(a)), j!({"removed": a}));
        assert_eq!(json(Empty {}), j!({}));
    }
}
