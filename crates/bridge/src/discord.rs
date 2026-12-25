//! Discord, as a bot people write to in a direct message.
//!
//! In, the bot opens a WebSocket to Discord's Gateway and is sent each direct message as it is written, so nothing
//! has to reach the bridge from outside. `listen` keeps that open: it answers for being there every so often,
//! connects again when the connection is lost, and picks the session up where it was, so what was written in between
//! is sent then. Discord does not send a message a second time, so what it sends is given to `Bridge::take`, which
//! holds it until Harbor has it.
//!
//! One kind of event is heard: a message or a reply a person wrote to the bot, the two alone. The account is their
//! Discord user id, and the message's id is its channel and its own id.
//!
//! Out, the bot writes over HTTP to the direct message the person wrote in, or the one Discord opens for them. What
//! an agent said begins with its handle in bold, since one bot speaks for all of a person's agents, and pings no
//! one. An agent that has begun is shown as an 👀 on the message it was asked in.
//!
//! The bot needs no privileged intent: what is written to it directly it may read. A person can write to it once
//! they share a server with it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::{Adapter, Agent, Bridge, Failed, LONGEST_WAIT, Said, in_a_query};

/// Where Discord's HTTP API is.
pub const API: &str = "https://discord.com/api/v10";

/// Discord asks every bot to say what it is, in this form, and may turn away one that does not.
const USER_AGENT: &str = concat!("DiscordBot (", env!("CARGO_PKG_REPOSITORY"), ", ", env!("CARGO_PKG_VERSION"), ")");

/// The most characters sent as one message. Discord takes 2,000; the rest is room for the agent's name.
const LIMIT: usize = 1_900;

/// The one thing asked to be told of: direct messages.
const DIRECT_MESSAGES: u64 = 1 << 12;

/// How long Discord has to open a connection, and to say hello on it.
const OPEN_WITHIN: Duration = Duration::from_secs(20);

/// How many times in a row the address a session is to be picked up at may fail before the general one is used.
const ELSEWHERE_AFTER: u32 = 3;

/// How many times in a row Discord may be asked for a session and end the connection instead, before the session is
/// given up for a new one.
const GONE_AFTER: u32 = 5;

const NOT_TAKEN: &str = "Discord does not take the bot's token";

/// "You are opening direct messages too fast."
const TOO_FAST: i64 = 40003;

/// A Discord bot, as the account one token speaks for.
pub struct Discord {
    http: reqwest::Client,
    api: String,
    token: String,
    /// The direct message with each person: user id to channel id.
    channels: Mutex<HashMap<String, String>>,
}

/// What Discord says of connecting to its Gateway.
struct Door {
    url: String,
    /// How long to wait before a new session may be started, if none may be now.
    closed_for: Option<Duration>,
}

/// A session with the Gateway: what it takes to pick it up again.
struct Session {
    id: String,
    url: String,
    seq: Option<i64>,
}

/// A call of the HTTP API that Discord did not do.
struct Undone {
    /// None when Discord could not be reached.
    status: Option<u16>,
    code: Option<i64>,
    after: Option<Duration>,
    why: String,
}

impl From<Undone> for Failed {
    fn from(undone: Undone) -> Self {
        let Undone { status, code, after, why } = undone;
        match status {
            // A token it does not take can be put right while the message waits.
            None | Some(200..=299 | 401 | 429 | 500..=599) => Failed::Later { after, why },
            _ if code == Some(TOO_FAST) => Failed::Later { after, why },
            _ => Failed::Never(why),
        }
    }
}

/// How far a connection to the Gateway got.
#[derive(Default)]
struct Got {
    /// Discord was asked for the session there was.
    asked: bool,
    /// Discord said the session is on, a new one or the one there was.
    on: bool,
}

/// Why a connection to the Gateway ended.
enum Ended {
    /// Discord asked for another at once.
    Again,
    /// It was lost, or Discord ended it.
    Lost(String),
    /// Connecting again would end the same way.
    Refused(String),
}

impl Discord {
    /// The bot `token` is of.
    pub fn new(token: &str) -> Self {
        Self::at(API, token)
    }

    /// The same, with Discord's API at another address: a test's.
    pub fn at(api: &str, token: &str) -> Self {
        let http = harbor_sdk::tls::http()
            .timeout(Duration::from_secs(30))
            .user_agent(USER_AGENT)
            .build()
            .expect("an HTTP client");
        Self { http, api: api.trim_end_matches('/').to_owned(), token: token.to_owned(), channels: Mutex::default() }
    }

    /// Call the HTTP API. `what` is the call in words, for whoever reads why it failed.
    async fn call(
        &self,
        what: &str,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Undone> {
        let mut asked = self
            .http
            .request(method, format!("{}{path}", self.api))
            .header("authorization", format!("Bot {}", self.token));
        asked = match body {
            Some(body) => asked.json(&body),
            None => asked.header("content-length", "0"),
        };
        let answer = asked.send().await.map_err(|e| Undone {
            status: None,
            code: None,
            after: None,
            why: format!("Discord could not be reached to {what}: {}", e.without_url()),
        })?;
        let status = answer.status().as_u16();
        let header = answer.headers().get("retry-after").and_then(|v| v.to_str().ok()?.trim().parse::<f64>().ok());
        let said = answer.text().await.map(|t| serde_json::from_str::<Value>(&t).unwrap_or_default());
        if (200..300).contains(&status) {
            return said.map_err(|e| Undone {
                status: Some(status),
                code: None,
                after: None,
                why: format!("Discord's answer to {what} was cut off: {e}"),
            });
        }
        let said = said.unwrap_or_default();
        Err(Undone {
            status: Some(status),
            code: said["code"].as_i64(),
            // The body has it to the millisecond, the header rounded up.
            after: said["retry_after"].as_f64().or(header).and_then(|s| Duration::try_from_secs_f64(s).ok()),
            why: format!(
                "Discord answered {status} to {what}: {} (code {})",
                said["message"].as_str().unwrap_or("no reason given"),
                said["code"]
            ),
        })
    }

    /// The direct message with `user`: the one they wrote in, or the one Discord opens.
    async fn channel(&self, user: &str) -> Result<String, Failed> {
        if let Some(channel) = self.channels.lock().unwrap().get(user) {
            return Ok(channel.clone());
        }
        let body = json!({"recipient_id": user});
        let opened = self.call("open a direct message", reqwest::Method::POST, "/users/@me/channels", Some(body));
        let Some(channel) = opened.await?["id"].as_str().map(str::to_owned) else {
            return Err(Failed::Never("Discord opened a direct message and did not say which".into()));
        };
        self.channels.lock().unwrap().insert(user.to_owned(), channel.clone());
        Ok(channel)
    }

    /// Where the Gateway is, and whether a session may be started now. Starting more than Discord allows in a day
    /// has it take the bot's token back, so this is asked before each.
    async fn door(&self) -> Result<Door, Undone> {
        let said = self.call("find the Gateway", reqwest::Method::GET, "/gateway/bot", None).await?;
        let Some(url) = said["url"].as_str() else {
            let why = "Discord did not say where its Gateway is".into();
            return Err(Undone { status: None, code: None, after: None, why });
        };
        let limit = &said["session_start_limit"];
        let closed_for =
            (limit["remaining"] == 0).then(|| Duration::from_millis(limit["reset_after"].as_u64().unwrap_or_default()));
        Ok(Door { url: url.to_owned(), closed_for })
    }

    /// Whether Discord takes the bot's token: a program asks this once as it starts, to find out then. `Never` is
    /// that it does not; `Later` is that it could not say.
    pub async fn sign_in(&self) -> Result<(), Failed> {
        match self.door().await {
            Ok(_) => Ok(()),
            Err(undone) if undone.status == Some(401) => Err(Failed::Never(undone.why)),
            Err(undone) => Err(Failed::Later { after: undone.after, why: undone.why }),
        }
    }
}

impl Adapter for Discord {
    fn limit(&self) -> usize {
        LIMIT
    }

    async fn send(&self, to: &str, agent: Option<&Agent>, text: &str) -> Result<(), Failed> {
        let channel = self.channel(to).await?;
        let content = match agent {
            Some(agent) => format!("**@{}**\n{text}", agent.handle),
            // Escaping may make it longer than Discord takes: it is then better as it is than not at all.
            None => Some(escaped(text)).filter(|t| t.chars().count() <= 2_000).unwrap_or_else(|| text.to_owned()),
        };
        let body = json!({"content": content, "allowed_mentions": {"parse": []}});
        let path = format!("/channels/{}/messages", in_a_query(&channel));
        self.call("send a message", reqwest::Method::POST, &path, Some(body)).await?;
        Ok(())
    }

    async fn working(&self, _to: &str, _agent: &Agent, asked_in: Option<&str>) -> Result<(), Failed> {
        // Asked in Harbor, or before the bridge last started: there is no message here to mark.
        let Some((channel, message)) = asked_in.and_then(|id| id.split_once(':')) else { return Ok(()) };
        let path = format!(
            "/channels/{}/messages/{}/reactions/{}/@me",
            in_a_query(channel),
            in_a_query(message),
            in_a_query("👀")
        );
        self.call("mark a message", reqwest::Method::PUT, &path, None).await?;
        Ok(())
    }
}

/// Plain text as Discord shows it unchanged: what it reads as markup is written as it asks.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut starts_a_line = true;
    for c in text.chars() {
        let anywhere = matches!(c, '\\' | '*' | '_' | '~' | '`' | '|' | '[' | '<');
        if anywhere || (starts_a_line && matches!(c, '#' | '>' | '-')) {
            out.push('\\');
        }
        out.push(c);
        starts_a_line = c == '\n' || (starts_a_line && c.is_whitespace());
    }
    out
}

/// A message a person wrote to the bot, the two alone, out of what `MESSAGE_CREATE` carries. None for anything else.
fn written(message: &Value) -> Option<Said> {
    let field = |of: &Value, name: &str| of[name].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    // 0 is a message and 19 a reply. A channel's type is 1 for a direct message, where Discord gives it.
    let ordinary = matches!(message["type"].as_i64(), Some(0 | 19));
    let direct = message["guild_id"].is_null() && matches!(message["channel_type"].as_i64(), None | Some(1));
    let author = &message["author"];
    let by_a_person = author["bot"] != true && message["webhook_id"].is_null();
    if !ordinary || !direct || !by_a_person {
        return None;
    }
    let (channel, id) = (field(message, "channel_id")?, field(message, "id")?);
    Some(Said { from: field(author, "id")?, id: format!("{channel}:{id}"), text: field(message, "content")? })
}

/// Hear what people write to the bot, for as long as Discord lets it. Gives why it no longer does: the token is not
/// one Discord takes, or it will not have this program's connection. Anything else is waited out.
pub async fn listen(bridge: Arc<Bridge<Discord>>) -> String {
    let discord = bridge.adapter();
    let first_wait = bridge.settings.again_after;
    let mut wait = first_wait;
    let mut session: Option<Session> = None;
    // How many connections in a row ended before Discord said the session was on, and how many of those it had
    // been asked for the session on.
    let (mut failures, mut unanswered) = (0, 0);
    loop {
        let mut at_least = Duration::ZERO;
        let url = match &session {
            Some(session) if failures < ELSEWHERE_AFTER => Ok(session.url.clone()),
            _ => match discord.door().await {
                Ok(Door { closed_for: Some(wait), .. }) if session.is_none() => {
                    eprintln!("harbor-bridge: Discord lets no session start for {} s", wait.as_secs());
                    tokio::time::sleep(wait).await;
                    continue;
                }
                Ok(door) => Ok(door.url),
                Err(undone) if undone.status == Some(401) => return NOT_TAKEN.into(),
                Err(undone) => {
                    at_least = undone.after.unwrap_or_default();
                    Err(undone.why)
                }
            },
        };
        let mut got = Got::default();
        let ended = match url {
            Ok(url) => connected(&bridge, &url, &mut session, &mut got).await,
            Err(why) => Ended::Lost(why),
        };
        if got.on {
            (wait, failures, unanswered) = (first_wait, 0, 0);
        } else {
            failures += 1;
            unanswered += u32::from(got.asked);
            if unanswered >= GONE_AFTER {
                eprintln!("harbor-bridge: Discord does not give the session back; starting another");
                (session, unanswered) = (None, 0);
            }
        }
        match ended {
            Ended::Refused(why) => return why,
            Ended::Again if got.on => {}
            Ended::Again => tokio::time::sleep(wait).await,
            Ended::Lost(why) => {
                eprintln!("harbor-bridge: the connection to Discord ended: {why}");
                tokio::time::sleep(wait.max(at_least)).await;
            }
        }
        if !got.on {
            wait = (wait * 2).min(LONGEST_WAIT);
        }
    }
}

/// One connection to the Gateway, from hello until it ends. `session` is picked up if there is one, and is left as
/// what can be picked up next, and `got` as how far it got.
///
/// The connection is dropped without a goodbye, which leaves the session there to pick up.
async fn connected(bridge: &Bridge<Discord>, url: &str, session: &mut Option<Session>, got: &mut Got) -> Ended {
    let lost = |why: &dyn std::fmt::Display| Ended::Lost(why.to_string());
    let discord = bridge.adapter();
    let url = format!("{}/?v=10&encoding=json", url.trim_end_matches('/'));
    let mut socket = match tokio::time::timeout(OPEN_WITHIN, harbor_sdk::tls::connect(url)).await {
        Ok(Ok((socket, _))) => socket,
        Ok(Err(e)) => return lost(&e),
        Err(_) => return lost(&"it did not open in time"),
    };
    // Until hello says how often, this is when to give up on it.
    let mut beat = Instant::now() + OPEN_WITHIN;
    let mut every: Option<Duration> = None;
    let mut answered = true;
    loop {
        let read = tokio::select! {
            read = socket.next() => read,
            () = tokio::time::sleep_until(beat) => {
                let Some(every) = every else { return lost(&"it did not say hello in time") };
                if !answered {
                    return lost(&"it went quiet");
                }
                answered = false;
                beat = Instant::now() + every;
                if let Err(e) = socket.send(heartbeat(session)).await {
                    return lost(&e);
                }
                continue;
            }
        };
        let text = match read {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(frame))) => {
                let (code, why) = frame.map_or((0, String::new()), |f| (u16::from(f.code), f.reason.to_string()));
                return closed(code, &why, session);
            }
            Some(Ok(_)) => continue,
            Some(Err(e)) => return lost(&e),
            None => return lost(&"it was cut off"),
        };
        let Ok(sent) = serde_json::from_str::<Value>(&text) else { continue };
        let data = &sent["d"];
        match sent["op"].as_i64() {
            // Hello: how often to say the bot is there, and time to say who it is.
            Some(10) if every.is_none() => {
                let each = Duration::from_millis(data["heartbeat_interval"].as_u64().unwrap_or(45_000).max(1));
                every = Some(each);
                beat = Instant::now() + each.mul_f64(part());
                let who = match session {
                    Some(s) => {
                        got.asked = true;
                        json!({"op": 6, "d": {"token": discord.token, "session_id": s.id, "seq": s.seq}})
                    }
                    None => json!({"op": 2, "d": {
                        "token": discord.token,
                        "intents": DIRECT_MESSAGES,
                        "properties": {
                            "os": std::env::consts::OS, "browser": "harbor-bridge", "device": "harbor-bridge",
                        },
                    }}),
                };
                if let Err(e) = socket.send(Message::text(who.to_string())).await {
                    return lost(&e);
                }
            }
            Some(11) => answered = true,
            // Discord asks whether the bot is there.
            Some(1) => {
                if let Err(e) = socket.send(heartbeat(session)).await {
                    return lost(&e);
                }
            }
            Some(7) => return Ended::Again,
            Some(9) => {
                if data != true {
                    *session = None;
                }
                got.on = false;
                return lost(&"Discord does not have the session");
            }
            Some(0) => {
                match sent["t"].as_str() {
                    Some("READY") => {
                        let field = |name: &str| data[name].as_str().map(str::to_owned);
                        *session = field("session_id").zip(field("resume_gateway_url")).map(|(id, url)| Session {
                            id,
                            url,
                            seq: None,
                        });
                        got.on = true;
                        eprintln!("harbor-bridge: Discord is sending what people write to the bot");
                    }
                    Some("RESUMED") => got.on = true,
                    Some("MESSAGE_CREATE") => {
                        if let Some(said) = written(data) {
                            if let Some((channel, _)) = said.id.split_once(':') {
                                discord.channels.lock().unwrap().insert(said.from.clone(), channel.to_owned());
                            }
                            bridge.take(said);
                        }
                    }
                    _ => {}
                }
                // After what it carried is taken, so that nothing is passed over when the session is picked up.
                if let (Some(session), Some(seq)) = (session.as_mut(), sent["s"].as_i64()) {
                    session.seq = Some(seq);
                }
            }
            _ => {}
        }
    }
}

fn heartbeat(session: &Option<Session>) -> Message {
    Message::text(json!({"op": 1, "d": session.as_ref().and_then(|s| s.seq)}).to_string())
}

/// What a connection Discord closed with `code` means for the next.
fn closed(code: u16, why: &str, session: &mut Option<Session>) -> Ended {
    let said = format!("Discord closed it: {why} ({code})");
    match code {
        4004 => Ended::Refused(NOT_TAKEN.into()),
        4010..=4014 => Ended::Refused(said),
        // The place in the session is wrong, or it ran out: only a new one will do.
        4007 | 4009 => {
            *session = None;
            Ended::Lost(said)
        }
        _ => Ended::Lost(said),
    }
}

/// A random part of one: bots that lost Discord together do not all come back at once.
fn part() -> f64 {
    let mut bytes = [0; 4];
    let _ = aws_lc_rs::rand::fill(&mut bytes);
    f64::from(u32::from_le_bytes(bytes)) / f64::from(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_a_person_writes_to_the_bot_alone_is_heard() {
        let wrote = json!({
            "id": "7", "channel_id": "5", "type": 0, "content": "hello", "author": {"id": "3", "username": "sly"},
        });
        let heard = |change: Value| {
            let mut message = wrote.clone();
            message.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            written(&message).map(|said| (said.from, said.id, said.text))
        };
        let hello = Some(("3".to_owned(), "5:7".to_owned(), "hello".to_owned()));
        assert_eq!(heard(json!({})), hello);
        assert_eq!(heard(json!({"channel_type": 1, "type": 19})), hello, "a reply, where the channel's type is given");
        for (not_heard, why) in [
            (json!({"guild_id": "1"}), "in a server"),
            (json!({"channel_type": 3}), "in a group"),
            (json!({"author": {"id": "3", "bot": true}}), "by a bot"),
            (json!({"webhook_id": "9"}), "by a webhook"),
            (json!({"type": 6}), "a note that something was pinned"),
            (json!({"content": ""}), "a picture alone"),
        ] {
            assert_eq!(heard(not_heard), None, "{why}");
        }
    }

    #[test]
    fn the_bridges_own_words_are_shown_as_they_are() {
        assert_eq!(escaped("@my_fox: *no* `code` <x>"), r"@my\_fox: \*no\* \`code\` \<x>");
        assert_eq!(escaped("# a - b\n - [c](d) > e"), "\\# a - b\n \\- \\[c](d) > e");
    }
}
