//! Slack, as a bot people write to in a direct message.
//!
//! In, Slack's Events API posts to `POST /slack/events` here, signed with the app's signing secret:
//!
//!   x-slack-request-timestamp: <seconds since 1970>
//!   x-slack-signature: v0=<hex of HMAC-SHA256(signing secret, "v0:<timestamp>:" + body)>
//!
//! One kind of event is heard: a message a person wrote to the bot in a direct message (`message.im`). The account
//! is the person's Slack user id, and the message's id is its channel and `ts`, so one Slack delivers again is said
//! once. The bot's own messages, edits, deletions, anything in a channel and anything from a workspace other than
//! the bot token's are let go by. Slack waits three seconds for an answer and then sends the event again: a message
//! goes on to Harbor whether or not Slack is still waiting, one still on its way is answered 503 and not said twice,
//! and one Harbor has is answered 200.
//!
//! Out, the bot writes with `chat.postMessage` to the direct message the person wrote in, or the one
//! `conversations.open` gives. What an agent said is sent as markdown and begins with its handle in bold, since one
//! bot speaks for all of a person's agents; the bridge's own words are sent as plain text. An agent that has begun
//! is shown as an :eyes: on the message it was asked in.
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

/// What Slack says when asking again may work: it is busy or broken, or the bot's token is not one it takes, which
/// whoever runs the bridge can put right while the message waits.
const PASSING: [&str; 11] = [
    "ratelimited",
    "rate_limited",
    "internal_error",
    "service_unavailable",
    "fatal_error",
    "request_timeout",
    "invalid_auth",
    "not_authed",
    "token_revoked",
    "token_expired",
    "account_inactive",
];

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
    /// The workspace the bot is in, once `sign_in` has asked.
    team: Option<String>,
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

    /// Ask Slack whose token this is, and keep the workspace: events from any other are then let go by. Gives the
    /// workspace's id. A program does this once as it starts, so a token Slack does not take is found out then.
    pub async fn sign_in(&self) -> Result<String, Failed> {
        let who = self.call("auth.test", json!({})).await?;
        let Some(team) = who["team_id"].as_str() else {
            return Err(Failed::Never("Slack did not say which workspace the token is of".into()));
        };
        self.known.lock().unwrap().team = Some(team.to_owned());
        Ok(team.to_owned())
    }

    /// Whether an event of the workspace `team` is one for this bot. Any is, until `sign_in` has said which.
    fn ours(&self, team: Option<&str>) -> bool {
        let known = self.known.lock().unwrap();
        known.team.is_none() || known.team.as_deref() == team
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
    fn hear(&self, user: &str, channel: &str, id: &str) -> Option<Heard> {
        let mut known = self.known.lock().unwrap();
        if let Some((_, how)) = known.heard.iter().find(|(heard, _)| heard == id) {
            return Some(*how);
        }
        if known.heard.len() == REMEMBERED {
            known.heard.pop_front();
        }
        known.heard.push_back((id.to_owned(), Heard::Going));
        known.channels.insert(user.to_owned(), channel.to_owned());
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
        let message = match agent {
            Some(agent) => json!({"channel": channel, "markdown_text": format!("**@{}**\n\n{text}", agent.handle)}),
            // The bridge's own words are plain, and are sent as that: nothing in them is markup.
            None => json!({"channel": channel, "text": escaped(text), "mrkdwn": false}),
        };
        self.call("chat.postMessage", message).await.map(|_| ())
    }

    async fn working(&self, _to: &str, _agent: &Agent, asked_in: Option<&str>) -> Result<(), Failed> {
        // Asked in Harbor, or before the bridge last started: there is no message here to mark.
        let Some((channel, ts)) = asked_in.and_then(|id| id.rsplit_once(':')) else { return Ok(()) };
        match self.call("reactions.add", json!({"channel": channel, "timestamp": ts, "name": "eyes"})).await {
            Err(Failed::Never(why)) if why.ends_with("already_reacted") => Ok(()),
            other => other.map(|_| ()),
        }
    }
}

/// Plain text as Slack takes it in `text`: the three characters it reads as its own are written as it asks.
fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// What a person typed, from what Slack sends of it: `&`, `<` and `>` as themselves, and a link as the words it was
/// typed as. Slack makes a link of anything shaped like an address, so `fox.io` comes as `<http://fox.io|fox.io>`
/// and is `fox.io` again; a link with words of its own is the words and then the address. A person, channel or
/// group Slack named (`<@U…>`, `<#C…>`, `<!here>`) is left as Slack wrote it.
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
            match label {
                None => out.push_str(target),
                Some(label) if target == label || target.split_once("://").is_some_and(|(_, to)| to == label) => {
                    out.push_str(label);
                }
                Some(label) => {
                    out.push_str(label);
                    out.push_str(" (");
                    out.push_str(target);
                    out.push(')');
                }
            }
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
    // With a file, or in a thread and to the conversation as well: still a person writing to the bot.
    let written = matches!(event["subtype"].as_str(), None | Some("file_share" | "thread_broadcast"));
    let by_a_person = event["bot_id"].is_null() && written;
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
    let slack = bridge.adapter();
    if sent["type"] != "event_callback" || !slack.ours(sent["team_id"].as_str()) {
        return StatusCode::OK.into_response();
    }
    let Some((user, channel, ts, text)) = written(&sent["event"]) else { return StatusCode::OK.into_response() };
    let id = format!("{channel}:{ts}");
    match slack.hear(user, channel, &id) {
        Some(Heard::Done) => return StatusCode::OK.into_response(),
        // Slack gave up waiting and sent it again. It is told to ask once more, by when the first is through.
        Some(Heard::Going) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        None => {}
    }
    // Slack hangs up after three seconds, and what was asked of Harbor by then is not to be asked twice: a code
    // links once. So the message goes on its way whether or not anyone still waits here for the answer.
    let said = Said { from: user.to_owned(), id: id.clone(), text: plain(text) };
    let going = tokio::spawn({
        let bridge = bridge.clone();
        async move {
            let reached = bridge.heard(&said).await;
            bridge.adapter().heard(&id, reached.is_ok());
            reached
        }
    });
    match going.await {
        Ok(Ok(())) => StatusCode::OK.into_response(),
        Ok(Err(e)) => {
            eprintln!("harbor-bridge: {e}");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
        Err(e) => {
            eprintln!("harbor-bridge: {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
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
            ("see <https://harbor.town|harbor.town> now", "see harbor.town now"),
            ("@<http://fox.io|fox.io> hello", "@fox.io hello"),
            ("<https://harbor.town/a|https://harbor.town/a>", "https://harbor.town/a"),
            ("read <https://harbor.town/docs|the docs> please", "read the docs (https://harbor.town/docs) please"),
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
