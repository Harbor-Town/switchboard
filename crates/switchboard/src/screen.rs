//! What a module shows a person about an agent. A module does not send a page: it says what is on the screen in the
//! blocks here, and an app draws them its own way. So a module can keep its data as it likes and change that whenever
//! it likes, as long as it can put it into these.
//!
//! What sets something (`pick`, `switch`, `field`) names a key of the agent's settings for the module, which this
//! server keeps: an app changes it with `POST /v1/agents/{id}/connections/{name}`, as only the agent's owner may.
//! What does something (a row's `actions`) goes back to the module.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The most blocks of a screen, and rows of a list, that are passed on.
const BLOCKS_MAX: usize = 50;
const ROWS_MAX: usize = 200;

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct Screen {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub blocks: Vec<Block>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    /// A few words.
    Text { text: String },
    /// One of a few choices.
    Pick {
        setting: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        help: Option<String>,
        value: String,
        choices: Vec<Choice>,
    },
    /// On or off.
    Switch {
        setting: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        help: Option<String>,
        value: bool,
    },
    /// Something typed.
    Field {
        setting: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        help: Option<String>,
        value: String,
    },
    /// Rows, each with what can be done with it.
    List {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// What is said when there are no rows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        empty: Option<String>,
        rows: Vec<Row>,
    },
    /// Another screen of the module's, asked for with `at`.
    Open {
        at: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    /// A page on the web, opened in the browser.
    Link { title: String, url: String },
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct Choice {
    pub value: String,
    pub title: String,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// When, as the module would say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct Action {
    pub id: String,
    pub title: String,
    /// It cannot be taken back, so an app asks first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asks: bool,
}

/// The screen in a module's answer. A block of a kind not known here, or that is not as it should be, is left out, so
/// that a module can send a newer one and still be shown.
pub fn read(answer: &Value) -> Result<Screen, String> {
    let blocks = answer["blocks"].as_array().ok_or("it answered with no screen")?;
    let mut shown = Vec::new();
    for block in blocks.iter().take(BLOCKS_MAX) {
        match serde_json::from_value::<Block>(block.clone()) {
            Ok(Block::Link { url, .. }) if !url.starts_with("https://") => {}
            Ok(mut block) => {
                if let Block::List { rows, .. } = &mut block {
                    rows.truncate(ROWS_MAX);
                }
                shown.push(block);
            }
            Err(e) => tracing::debug!("a block of a module's screen is left out: {e}"),
        }
    }
    Ok(Screen { title: answer["title"].as_str().map(str::to_owned), blocks: shown })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_block_that_is_not_known_or_not_whole_is_left_out_and_the_rest_is_shown() {
        let screen = read(&json!({"title": "Notes", "blocks": [
            {"type": "text", "text": "hello"},
            {"type": "hologram", "of": "a boat"},
            {"type": "pick", "title": "no setting"},
            {"type": "link", "title": "run this", "url": "javascript:alert(1)"},
            {"type": "list", "id": "notes", "rows": [{"id": "1", "title": "one", "actions": [{"id": "forget", "title": "Forget", "asks": true}]}]},
        ]}))
        .unwrap();
        assert_eq!(screen.blocks.len(), 2);
        assert_eq!(screen.blocks[0], Block::Text { text: "hello".into() });
        assert!(matches!(&screen.blocks[1], Block::List { rows, .. } if rows[0].actions[0].asks));
        assert!(read(&json!({"text": "not a screen"})).is_err());
    }
}
