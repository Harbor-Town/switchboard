//! Slack, as a bot people write to in a direct message.
//!
//! In, Slack's Events API posts to `POST /slack/events` here, signed with the app's signing secret:
//!
//!   x-slack-request-timestamp: <seconds since 1970>
//!   x-slack-signature: v0=<hex of HMAC-SHA256(signing secret, "v0:<timestamp>:" + body)>
//!
//! One kind of event is heard: a message a person wrote to the bot in a direct message (`message.im`). The account
//! is the person's Slack user id, and the message's id is its channel and `ts`, so one Slack delivers again is said
//! once. The bot's own messages, edits, deletions and anything in a channel are let go by. Slack waits three seconds
//! for an answer and then sends the event again: one that is still on its way to Harbor is answered 503 and not
//! said twice, and one Harbor has is answered 200.
//!
//! Out, the bot writes with `chat.postMessage` to the direct message the person wrote in, or the one
//! `conversations.open` gives. The text is sent as markdown, and what an agent said begins with its handle in bold,
//! since one bot speaks for all of a person's agents. An agent that has begun is shown as an :eyes: on the last
//! message the person wrote.
//!
//! The Slack app needs the bot scopes `chat:write`, `im:history`, `im:write` and `reactions:write`, the bot event
//! `message.im`, and its "Messages Tab" on. One bot token is one workspace.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_lc_rs::hmac;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};

use crate::webhook::{Clock, WINDOW};
use crate::{Adapter, Agent, Bridge, Failed, Said};

/// Where Slack's Web API is.
pub const API: &str = "https://slack.com/api";

/// The most characters sent as one message. Slack takes 12,000 of markdown; the rest is room for the agent's name.
const LIMIT: usize = 11_000;

/// How many messages are remembered as heard, to tell one Slack sends again from a new one.
const REMEMBERED: usize = 1024;

/// What Slack says when asking again may work.
const PASSING: [&str; 6] =
    ["ratelimited", "rate_limited", "internal_error", "service_unavailable", "fatal_error", "request_timeout"];

/// Where a message heard from Slack has got to.
#[derive(Clone, Copy, PartialEq)]
enum Heard {
    /// On its way to Harbor.
    Going,
    /// Harbor has it, or has said why not.
    Done,
}

#[derive(Default)]
struct Known {
    /// The direct message with each person: user id to channel id.
    channels: HashMap<String, String>,
    /// The last message each person wrote: user id to its `ts`.
    last: HashMap<String, String>,
    /// The messages heard lately, oldest first, and where each has got to.
    heard: VecDeque<(String, Heard)>,
}

/// A Slack workspace, as the bot one token speaks for.
pub struct Slack {
    http: reqwest::Client,
    api: String,
    token: String,
    known: Mutex<Known>,
}

impl Slack {
    /// The workspace `token` is a bot token of (`xoxb-...`).
    pub fn new(token: &str) -> Self {
        Self::at(API, token)
    }

    /// The same, with Slack's API at another address: a test's.
    pub fn at(api: &str, token: &str) -> Self {
        let http = harbor_sdk::tls::http().timeout(Duration::from_secs(30)).build().expect("an HTTP client");
        Self { http, api: api.trim_end_matches('/').to_owned(), token: token.to_owned(), known: Mutex::default() }
    }

    /// Call one method of the Web API. Slack answers 200 to nearly everything and says in the body whether it did
    /// it, so the body is what is read.
    async fn call(&self, method: &str, body: Value) -> Result<Value, Failed> {
        let later = |why: String| Failed::Later { after: None, why };
        let answer = self
            .http
            .post(format!("{}/{method}", self.api))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| later(format!("Slack could not be reached for {method}: {e}")))?;
        let status = answer.status().as_u16();
        let after = answer
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()?.trim().parse().ok())
            .map(Duration::from_secs);
        if status == 429 || status >= 500 {
            return Err(Failed::Later { after, why: format!("Slack answered {status} to {method}") });
        }
        let said: Value =
            answer.json().await.map_err(|e| later(format!("Slack's answer to {method} was not understood: {e}")))?;
        if said["ok"] == true {
            return Ok(said);
        }
        let error = said["error"].as_str().unwrap_or("nothing it named");
        if PASSING.contains(&error) {
            return Err(Failed::Later { after, why: format!("Slack answered {error} to {method}") });
        }
        Err(Failed::Never(format!("Slack refused {method}: {error}")))
    }

    /// The direct message with `user`: the one they wrote in, or the one Slack opens.
    async fn channel(&self, user: &str) -> Result<String, Failed> {
        if let Some(channel) = self.known.lock().unwrap().channels.get(user) {
            return Ok(channel.clone());
        }
        let opened = self.call("conversations.open", json!({"users": user})).await?;
        let Some(channel) = opened["channel"]["id"].as_str() else {
            return Err(Failed::Never("Slack opened a conversation and did not say which".into()));
        };
        self.known.lock().unwrap().channels.insert(user.to_owned(), channel.to_owned());
        Ok(channel.to_owned())
    }

    /// Take note of a message `user` wrote. If it was heard before, where that one has got to, and nothing is noted.
    fn hear(&self, user: &str, channel: &str, ts: &str, id: &str) -> Option<Heard> {
        let mut known = self.known.lock().unwrap();
        if let Some((_, how)) = known.heard.iter().find(|(heard, _)| heard == id) {
            return Some(*how);
        }
        if known.heard.len() == REMEMBERED {
            known.heard.pop_front();
        }
        known.heard.push_back((id.to_owned(), Heard::Going));
        known.channels.insert(user.to_owned(), channel.to_owned());
        known.last.insert(user.to_owned(), ts.to_owned());
        None
    }

    /// The message `id` reached Harbor, or did not: one that did not is forgotten, to be heard again.
    fn heard(&self, id: &str, reached: bool) {
        let mut known = self.known.lock().unwrap();
        if reached {
            if let Some(entry) = known.heard.iter_mut().find(|(heard, _)| heard == id) {
                entry.1 = Heard::Done;
            }
        } else {
            known.heard.retain(|(heard, _)| heard != id);
        }
    }
}

impl Adapter for Slack {
    fn limit(&self) -> usize {
        LIMIT
    }

    async fn send(&self, to: &str, agent: Option<&Agent>, text: &str) -> Result<(), Failed> {
        let channel = self.channel(to).await?;
        let text = match agent {
            Some(agent) => format!("**@{}**\n\n{text}", agent.handle),
            None => text.to_owned(),
        };
        self.call("chat.postMessage", json!({"channel": channel, "markdown_text": text})).await.map(|_| ())
    }

    async fn working(&self, to: &str, _agent: &Agent) -> Result<(), Failed> {
        let at = {
            let known = self.known.lock().unwrap();
            known.channels.get(to).cloned().zip(known.last.get(to).cloned())
        };
        // Nothing they wrote is remembered after a restart, and there is nothing to mark.
        let Some((channel, ts)) = at else { return Ok(()) };
        match self.call("reactions.add", json!({"channel": channel, "timestamp": ts, "name": "eyes"})).await {
            Err(Failed::Never(why)) if why.ends_with("already_reacted") => Ok(()),
            other => other.map(|_| ()),
        }
    }
}

/// What a person typed, from what Slack sends of it: links as their addresses, and `&`, `<` and `>` as themselves.
/// A person, channel or group Slack named (`<@U…>`, `<#C…>`, `<!here>`) is left as Slack wrote it.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('>') else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let inside = &rest[open + 1..open + close];
        let (target, label) = inside.split_once('|').map_or((inside, None), |(t, l)| (t, Some(l)));
        if target.starts_with(['@', '#', '!']) {
            out.push_str(&rest[open..=open + close]);
        } else if let Some(address) = target.strip_prefix("mailto:") {
            out.push_str(label.unwrap_or(address));
        } else {
            out.push_str(target);
        }
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Slack's signing secret for the app, and the clock its signatures are dated by.
#[derive(Clone)]
pub struct Signing {
    key: hmac::Key,
    clock: Clock,
}

impl Signing {
    pub fn new(secret: &[u8], clock: Clock) -> Self {
        Self { key: hmac::Key::new(hmac::HMAC_SHA256, secret), clock }
    }

    fn signed(timestamp: &str, body: &[u8]) -> Vec<u8> {
        [b"v0:", timestamp.as_bytes(), b":", body].concat()
    }

    /// The two headers Slack would send with `body` now: for a test, and for anything standing in for Slack.
    pub fn sign(&self, body: &[u8]) -> (String, String) {
        let timestamp = (self.clock)().to_string();
        let tag = hmac::sign(&self.key, &Self::signed(&timestamp, body));
        let signature = format!("v0={}", hex::encode(tag));
        (timestamp, signature)
    }

    /// Whether these two headers prove Slack sent `body` within the last five minutes.
    pub fn proves(&self, timestamp: &str, signature: &str, body: &[u8]) -> bool {
        let Ok(at) = timestamp.parse::<u64>() else { return false };
        if (self.clock)().abs_diff(at) > WINDOW {
            return false;
        }
        let Some(Ok(tag)) = signature.strip_prefix("v0=").map(hex::decode) else { return false };
        hmac::verify(&self.key, &Self::signed(timestamp, body), &tag).is_ok()
    }
}

/// The door Slack's events come in by: `POST /slack/events`.
pub fn router(bridge: Arc<Bridge<Slack>>, signing: Signing) -> Router {
    Router::new().route("/slack/events", post(events)).with_state((bridge, signing))
}

/// A message a person wrote to the bot in a direct message, out of an event: who, in which channel, its `ts`, and
/// the text. None for anything else.
fn written(event: &Value) -> Option<(&str, &str, &str, &str)> {
    let field = |name: &str| event[name].as_str().filter(|v| !v.is_empty());
    let by_a_person = event["bot_id"].is_null() && matches!(event["subtype"].as_str(), None | Some("file_share"));
    if event["type"] != "message" || event["channel_type"] != "im" || !by_a_person {
        return None;
    }
    Some((field("user")?, field("channel")?, field("ts")?, field("text")?))
}

async fn events(
    State((bridge, signing)): State<(Arc<Bridge<Slack>>, Signing)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !signing.proves(header("x-slack-request-timestamp"), header("x-slack-signature"), &body) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(sent) = serde_json::from_slice::<Value>(&body) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    // Slack asks this once, when the address is set, to see that whoever is here holds the secret.
    if sent["type"] == "url_verification" {
        return axum::Json(json!({"challenge": sent["challenge"]})).into_response();
    }
    let Some((user, channel, ts, text)) = written(&sent["event"]).filter(|_| sent["type"] == "event_callback") else {
        return StatusCode::OK.into_response();
    };
    let id = format!("{channel}:{ts}");
    let slack = bridge.adapter();
    match slack.hear(user, channel, ts, &id) {
        Some(Heard::Done) => return StatusCode::OK.into_response(),
        // Slack gave up waiting and sent it again. It is told to ask once more, by when the first is through.
        Some(Heard::Going) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        None => {}
    }
    // Slack hangs up after three seconds, and this stops where it is: the message is then forgotten, as one that
    // did not reach Harbor is, for the next delivery to say.
    let mut hearing = Hearing { slack, id: &id, reached: false };
    let said = Said { from: user.to_owned(), id: id.clone(), text: plain(text) };
    match bridge.heard(&said).await {
        Ok(()) => {
            hearing.reached = true;
            StatusCode::OK.into_response()
        }
        Err(e) => {
            eprintln!("harbor-bridge: {e}");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

/// A message on its way to Harbor. When this is dropped, the message is noted as there, or forgotten.
struct Hearing<'a> {
    slack: &'a Slack,
    id: &'a str,
    reached: bool,
}

impl Drop for Hearing<'_> {
    fn drop(&mut self) {
        self.slack.heard(self.id, self.reached);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_slack_sends_is_read_as_what_was_typed() {
        for (sent, typed) in [
            ("hello", "hello"),
            ("a &lt; b &amp;&amp; c &gt; d", "a < b && c > d"),
            ("&amp;lt; stays", "&lt; stays"),
            ("see <https://harbor.town/a?b=1&amp;c=2>", "see https://harbor.town/a?b=1&c=2"),
            ("see <https://harbor.town|harbor.town> now", "see https://harbor.town now"),
            ("write <mailto:a@b.c|a@b.c> or <mailto:d@e.f>", "write a@b.c or d@e.f"),
            ("<@U123> and <#C1|general> and <!here>", "<@U123> and <#C1|general> and <!here>"),
            ("1 &lt; 2 and <unclosed", "1 < 2 and <unclosed"),
            ("", ""),
        ] {
            assert_eq!(plain(sent), typed, "{sent}");
        }
    }

    #[test]
    fn a_signature_is_slacks_own() {
        // The example in Slack's documentation of signing: its secret, its timestamp, its body, its signature.
        let secret = b"8f742231b10e8888abcd99yyyzzz85a5";
        let body = b"token=xyzz0WbapA4vBCDEFasx0q6G&team_id=T1DC2JH3J&team_domain=testteamnow&channel_id=G8PSS9T3V&channel_name=foobar&user_id=U2CERLKJA&user_name=roadrunner&command=%2Fwebhook-collect&text=&response_url=https%3A%2F%2Fhooks.slack.com%2Fcommands%2FT1DC2JH3J%2F397700885554%2F96rGlfmibIGlgcZRskXaIFfN&trigger_id=398738663015.47445629121.803a0bc887a14d10d2c447fce8b6703c";
        let signing = Signing::new(secret, Arc::new(|| 1_531_420_618));
        let (timestamp, signature) = signing.sign(body);
        assert_eq!(timestamp, "1531420618");
        assert_eq!(signature, "v0=a2114d57b48eac39b9ad189dd8316235a7b4a8d21a10bd27519666489c69b503");
        assert!(signing.proves(&timestamp, &signature, body));
        assert!(!signing.proves(&timestamp, &signature, b"another body"));
        assert!(!signing.proves(&timestamp, &signature.replace("v0", "v1"), body));
        let late = Signing::new(secret, Arc::new(|| 1_531_420_618 + WINDOW + 1));
        assert!(!late.proves(&timestamp, &signature, body), "too old");
    }
}
