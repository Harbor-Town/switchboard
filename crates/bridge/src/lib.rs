//! A bridge between Harbor and a chat app: what a person writes to the bridge's bot there is said to an agent of
//! theirs in Harbor, and what the agent answers is written back.
//!
//! This is everything that is the same whatever the app: linking an account, choosing the agent, posting, following
//! the log, and sending again what did not go through. An app is an `Adapter`: how to send a message to an account
//! there. What the app's people write comes in through `Bridge::heard`, called by whatever listens to the app.
//!
//! The switchboard side is in PROTOCOL.md under Bridges. A bridge holds a token of its own and can say and read
//! only what is between a person linked on it and an agent that person owns.
//!
//! A person and the bot have one conversation in the app, and a person may own several agents, so a message names
//! its agent: `@fox what is the weather`. One with no name goes to the agent they last wrote to, or to their only
//! one.

pub mod discord;
pub mod fake;
pub mod slack;
pub mod state;
pub mod teams;
pub mod webhook;

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use harbor_sdk::{Client, Error};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{Mutex, watch};

pub use state::{Place, State};

/// Something an account in the app wrote to the bot, in a conversation of the two alone.
#[derive(Debug, Clone, Deserialize)]
pub struct Said {
    /// The account, by the app's own id for it: the same every time, and never a name a person can change.
    pub from: String,
    /// The app's id for this message. The app sends the same one when it delivers a message again.
    pub id: String,
    pub text: String,
}

/// An agent, as an app may show it beside what it said.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Agent {
    pub id: String,
    pub handle: String,
    pub name: String,
}

/// Why a message did not reach the app.
#[derive(Debug)]
pub enum Failed {
    /// It may go through if sent again: the app was busy or could not be reached. `after` is how long the app asked
    /// the bridge to wait, if it said.
    Later { after: Option<Duration>, why: String },
    /// It never will: the app refused it.
    Never(String),
}

/// One app, as the bridge needs it: a way to write to an account there.
pub trait Adapter: Send + Sync + 'static {
    /// The most characters the app takes in one message. Anything longer is sent as several.
    fn limit(&self) -> usize;

    /// Write `text` to the account `to`, in its conversation with the bot. `agent` is who said it, for an app that
    /// can show a name beside a message; None is the bridge itself.
    fn send(&self, to: &str, agent: Option<&Agent>, text: &str) -> impl Future<Output = Result<(), Failed>> + Send;

    /// Show `to` that `agent` has begun on what they asked, in whatever way the app has. Nothing, unless an app has
    /// one. It is sent once and never again: a sign that is lost is not missed. `asked_in` is the app's id for the
    /// message they asked in (`Said::id`), when they asked from the app and the bridge has run since; None when they
    /// asked in Harbor.
    fn working(
        &self,
        to: &str,
        agent: &Agent,
        asked_in: Option<&str>,
    ) -> impl Future<Output = Result<(), Failed>> + Send {
        let _ = (to, agent, asked_in);
        async { Ok(()) }
    }
}

/// How patient a bridge is.
#[derive(Debug, Clone)]
pub struct Settings {
    /// How long to wait before sending again what did not go through, the first time. Each time after waits twice
    /// as long, up to a minute. An app that says how long to wait is waited for that long instead.
    pub again_after: Duration,
    /// How many times one message is sent before the bridge gives up on it and goes on to the next. While it is
    /// sent again, those after it wait, so this is how long an app can be away and miss nothing: half an hour as
    /// it comes.
    pub tries: u32,
    /// How many seconds a read of the log is held open by the switchboard while there is nothing to read.
    pub wait: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self { again_after: Duration::from_secs(2), tries: 32, wait: 25 }
    }
}

/// The longest wait between two tries, whatever the app asks for.
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// How long the switchboard has to answer, past any time it was asked to hold a read open. A connection that died
/// without a word is given up on after this, and not waited on for good.
const ANSWER_WITHIN: Duration = Duration::from_secs(20);

/// Something the bridge itself has to tell an account: to whom, and what.
type Notice = (String, String);

pub struct Bridge<A> {
    harbor: Client,
    adapter: A,
    state: State,
    settings: Settings,
    /// What `heard` has to tell accounts, for `run` to send.
    notices: UnboundedSender<Notice>,
    waiting: Mutex<UnboundedReceiver<Notice>>,
    /// What `take` was given, for `run` to say.
    taken: UnboundedSender<Said>,
    to_say: Mutex<UnboundedReceiver<Said>>,
    /// Whether `run` has its place in the log yet.
    following: watch::Sender<bool>,
    /// The tasks opened lately by what was written in the app, oldest first: the task, and the app's id for the
    /// message.
    asked: std::sync::Mutex<VecDeque<(String, String)>>,
}

/// How many tasks are remembered with the message that opened them.
const ASKED: usize = 1024;

/// Who an account is linked to, and the agents they may write to.
#[derive(Deserialize)]
struct Account {
    person: Person,
    agents: Vec<Agent>,
}

#[derive(Deserialize)]
struct Person {
    handle: String,
}

/// An event of the log, as the switchboard gives it to a bridge.
#[derive(Deserialize)]
struct Event {
    seq: i64,
    kind: String,
    actor: String,
    #[serde(rename = "for")]
    account: String,
    agent: Agent,
    #[serde(default)]
    task: Option<String>,
    body: Value,
}

const NOT_LINKED: &str = "This account is not linked to Harbor yet. In Harbor, ask for a code to link an account to this bridge, then send it here: link <code>";

impl<A: Adapter> Bridge<A> {
    /// A bridge for the switchboard at `url`, signed in with a bridge's `token`.
    pub fn new(url: &str, token: &str, adapter: A, state: State, settings: Settings) -> Self {
        let (notices, waiting) = unbounded_channel();
        let (taken, to_say) = unbounded_channel();
        Self {
            harbor: Client::new(url, token, None),
            adapter,
            state,
            settings,
            notices,
            waiting: Mutex::new(waiting),
            taken,
            to_say: Mutex::new(to_say),
            following: watch::Sender::new(false),
            asked: std::sync::Mutex::default(),
        }
    }

    pub fn adapter(&self) -> &A {
        &self.adapter
    }

    /// Wait until `run` has its place in the log. What agents say from then on is carried; a bridge that has never
    /// run carries nothing said before.
    pub async fn following(&self) {
        let _ = self.following.subscribe().wait_for(|following| *following).await;
    }

    /// Take something an account wrote to the bot, and do what it asks. It answers as soon as Harbor has: what
    /// the bridge has to tell the account is left for `run` to send, so the app is not kept waiting on itself.
    ///
    /// An error means Harbor could not take it now and nothing is told to the account: whoever heard it from the
    /// app has the app send it again, and since a message keeps its id, one that did arrive is stored once.
    pub async fn heard(&self, said: &Said) -> Result<(), Error> {
        let text = said.text.trim();
        let (first, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let rest = rest.trim();
        let asked = async {
            match first.to_ascii_lowercase().as_str() {
                // Only what is shaped as a code is one: "link the two files" is for an agent.
                "link" if is_code(rest) => self.link(&said.from, rest).await,
                code if is_code(code) && rest.is_empty() => self.link(&said.from, code).await,
                "unlink" if rest.is_empty() => self.unlink(&said.from).await,
                "agents" | "help" if rest.is_empty() => self.agents(&said.from).await,
                _ => self.say(said, text).await,
            }
        };
        let answer = tokio::time::timeout(ANSWER_WITHIN, asked)
            .await
            .unwrap_or_else(|_| Err(Error::Status(504, "the switchboard did not answer in time".into())));
        let tell = match answer {
            Ok(tell) => tell,
            // Harbor said no, and why: that is for the person to read.
            Err(Error::Status(status @ 400..=499, why)) if status != 429 => {
                Some(format!("Harbor did not take that: {why}"))
            }
            Err(e) => return Err(e),
        };
        if let Some(tell) = tell {
            // Its other end is this bridge's own, so it is always there to take it.
            let _ = self.notices.send((said.from.clone(), tell));
        }
        Ok(())
    }

    /// Take something an account wrote, for an app that will not deliver it again. `run` hears it, and hears it again
    /// until Harbor takes it or it was tried as often as `Settings` says. Then it is given up on, with what the
    /// account wrote after it, and the account is told. What one account writes is said in the order it wrote it, and no account waits on another. It is held in
    /// memory: what a bridge has not said when it stops is lost.
    pub fn take(&self, said: Said) {
        // Its other end is this bridge's own, so it is always there to take it.
        let _ = self.taken.send(said);
    }

    /// Say what `take` was given.
    async fn say_taken(&self) {
        let mut to_say = self.to_say.lock().await;
        // What each account wrote that is behind the one now being said for it.
        let mut behind: HashMap<String, VecDeque<Said>> = HashMap::new();
        let mut saying = FuturesUnordered::new();
        loop {
            tokio::select! {
                Some(said) = to_say.recv() => match behind.get_mut(&said.from) {
                    Some(behind) => behind.push_back(said),
                    None => {
                        behind.insert(said.from.clone(), VecDeque::new());
                        saying.push(self.hear_through(said));
                    }
                },
                Some((said, there)) = saying.next() => {
                    let next = behind.get_mut(&said.from).and_then(|behind| match there {
                        true => behind.pop_front(),
                        false => None,
                    });
                    if let Some(next) = next {
                        saying.push(self.hear_through(next));
                        continue;
                    }
                    // Nothing more, or it was given up on, and with it what came after: that would be tried as long
                    // again, and get there without what it follows.
                    let lost = behind.remove(&said.from).unwrap_or_default().len();
                    if !there {
                        let _ = self.notices.send((said.from.clone(), not_there(&said.text, lost)));
                    }
                }
            }
        }
    }

    /// Hear one message until Harbor takes it. Gives it back, with whether it did.
    async fn hear_through(&self, said: Said) -> (Said, bool) {
        let mut wait = self.settings.again_after;
        for tried in 1..=self.settings.tries.max(1) {
            match self.heard(&said).await {
                Ok(()) => return (said, true),
                Err(e) => eprintln!("harbor-bridge: a message from {} was not taken (try {tried}): {e}", said.from),
            }
            if tried < self.settings.tries {
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(LONGEST_WAIT);
            }
        }
        (said, false)
    }

    async fn link(&self, account: &str, code: &str) -> Result<Option<String>, Error> {
        let made = self.harbor.post("/v1/bridge/links", &json!({"code": code, "outside": account})).await;
        let made: Account = match made {
            Ok(made) => known(made)?,
            Err(Error::Status(404, _)) => {
                return Ok(Some(
                    "That code did not work: it was used already, or it ran out. Ask for a new one in Harbor.".into(),
                ));
            }
            Err(e) => return Err(e),
        };
        self.state.talk_to(account, None);
        Ok(Some(format!(
            "This account is now linked to @{} in Harbor. {} Send unlink to end it.",
            made.person.handle,
            theirs(&made.agents)
        )))
    }

    async fn unlink(&self, account: &str) -> Result<Option<String>, Error> {
        self.state.talk_to(account, None);
        match self.harbor.post("/v1/bridge/unlink", &json!({"for": account})).await {
            Ok(_) => Ok(Some("This account is no longer linked to Harbor.".into())),
            Err(Error::Status(404, _)) => Ok(Some(NOT_LINKED.into())),
            Err(e) => Err(e),
        }
    }

    async fn agents(&self, account: &str) -> Result<Option<String>, Error> {
        Ok(Some(match self.account(account).await? {
            Some(a) => theirs(&a.agents),
            None => NOT_LINKED.into(),
        }))
    }

    /// Who `account` is linked to, or None if it is linked to no one.
    async fn account(&self, account: &str) -> Result<Option<Account>, Error> {
        match self.harbor.get(&format!("/v1/bridge/agents?for={}", in_a_query(account))).await {
            Ok(a) => Ok(Some(known(a)?)),
            Err(Error::Status(404, _)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Say `text` to the agent it names, or else the one the account last wrote to, or else their only one.
    async fn say(&self, said: &Said, text: &str) -> Result<Option<String>, Error> {
        let Some(account) = self.account(&said.from).await? else { return Ok(Some(NOT_LINKED.into())) };
        let named = text.strip_prefix('@').map(|rest| rest.split_once(char::is_whitespace).unwrap_or((rest, "")));
        // As people write a name: "@fox, hello" and "@fox: hello".
        let named = named.map(|(handle, rest)| (handle.trim_end_matches([',', ':']), rest));
        let (agent, text) = match named {
            Some((handle, rest)) => match account.agents.iter().find(|a| a.handle.eq_ignore_ascii_case(handle)) {
                Some(agent) => (agent, rest.trim()),
                None => return Ok(Some(format!("You have no agent @{handle}. {}", theirs(&account.agents)))),
            },
            None => {
                let last = self.state.talking_to(&said.from);
                let agent = account.agents.iter().find(|a| Some(&a.id) == last.as_ref());
                match (agent, account.agents.as_slice()) {
                    (Some(agent), _) | (None, [agent]) => (agent, text),
                    (None, []) => return Ok(Some(theirs(&[]))),
                    (None, agents) => {
                        return Ok(Some(format!("Which agent is that for? Start with its name. {}", theirs(agents))));
                    }
                }
            }
        };
        self.state.talk_to(&said.from, Some(&agent.id));
        if text.is_empty() {
            return Ok(Some(format!("What you write here now goes to @{}.", agent.handle)));
        }
        let body = json!({"for": said.from, "to": agent.id, "text": text, "key": key(&said.id)});
        let stored = self.harbor.post("/v1/bridge/messages", &body).await?;
        if let Some(task) = stored["body"]["opens"][0]["task"].as_str() {
            let mut asked = self.asked.lock().unwrap();
            if !asked.iter().any(|(known, _)| known == task) {
                if asked.len() == ASKED {
                    asked.pop_front();
                }
                asked.push_back((task.to_owned(), said.id.clone()));
            }
        }
        Ok(None)
    }

    /// Carry what agents say to the accounts of the people they said it to, for as long as the bridge runs. It
    /// returns only when the switchboard refuses the bridge's token: the bridge was removed, and nothing will
    /// change that.
    ///
    /// Each event is carried before the place in the log is moved past it and saved. A bridge that stops in between
    /// carries that event again when it starts, so an account may see a message twice. It misses one only when the
    /// app refuses it, or takes none of `Settings::tries` tries.
    ///
    /// What `heard` has to tell accounts is sent from here too, and what `take` was given is said, both beside the
    /// log and not behind it.
    pub async fn run(&self) -> Error {
        let tell = async {
            let mut waiting = self.waiting.lock().await;
            while let Some((to, text)) = waiting.recv().await {
                self.deliver(&to, None, &text).await;
            }
            std::future::pending().await
        };
        tokio::select! {
            stopped = self.follow() => stopped,
            stopped = tell => stopped,
            () = self.say_taken() => unreachable!("it says what it is given for as long as it is let"),
        }
    }

    /// Follow the log until the switchboard refuses the bridge's token.
    async fn follow(&self) -> Error {
        let mut cursor = loop {
            // A bridge that has never run starts from where the log is now: what was said before it is not carried.
            let from = match self.state.cursor() {
                Some(cursor) => Ok(cursor),
                None => self.harbor.get("/v1/bridge/events").await.and_then(|now| {
                    now["seq"].as_i64().ok_or_else(|| Error::Status(502, "the switchboard gave no seq".into()))
                }),
            };
            match from {
                Ok(cursor) => break cursor,
                Err(e @ Error::Refused(_)) => return e,
                Err(e) => self.put_off(&e).await,
            }
        };
        self.state.set_cursor(cursor);
        self.following.send_replace(true);
        loop {
            let path = format!("/v1/bridge/events?after={cursor}&wait={}", self.settings.wait);
            let within = Duration::from_secs(self.settings.wait) + ANSWER_WITHIN;
            let got = tokio::time::timeout(within, self.harbor.get(&path))
                .await
                .unwrap_or_else(|_| Err(Error::Status(504, "the switchboard did not answer a read in time".into())));
            let got = match got {
                Ok(got) => got,
                Err(e @ Error::Refused(_)) => return e,
                Err(e) => {
                    self.put_off(&e).await;
                    continue;
                }
            };
            for event in got["events"].as_array().into_iter().flatten() {
                // One this bridge cannot read is one a newer switchboard made: it is passed over.
                let Ok(event) = serde_json::from_value::<Event>(event.clone()) else { continue };
                self.carry(&event).await;
                cursor = cursor.max(event.seq);
                self.state.set_cursor(cursor);
            }
            let read_to = got["seq"].as_i64().unwrap_or(cursor).max(cursor);
            if read_to != cursor {
                cursor = read_to;
                self.state.set_cursor(cursor);
            }
        }
    }

    async fn put_off(&self, e: &Error) {
        eprintln!("harbor-bridge: {e}");
        tokio::time::sleep(self.settings.again_after).await;
    }

    async fn carry(&self, event: &Event) {
        match event.kind.as_str() {
            "task.started" => {
                let asked_in = event.task.as_ref().and_then(|task| {
                    let asked = self.asked.lock().unwrap();
                    asked.iter().find(|(known, _)| known == task).map(|(_, id)| id.clone())
                });
                let _ = self.adapter.working(&event.account, &event.agent, asked_in.as_deref()).await;
            }
            // What the agent said. What the person said is theirs already, here or in Harbor.
            "message" if event.actor == event.agent.id => {
                let text = event.body["text"].as_str().unwrap_or_default();
                if !self.deliver(&event.account, Some(&event.agent), text).await {
                    eprintln!("harbor-bridge: gave up on event {} for {}", event.seq, event.account);
                }
            }
            _ => {}
        }
    }

    /// Send `text` to an account, in as many messages as the app's limit makes of it, each sent again until it goes
    /// through or the bridge has tried as often as it is set to. False if some of it was given up on.
    async fn deliver(&self, to: &str, agent: Option<&Agent>, text: &str) -> bool {
        'pieces: for piece in pieces(text, self.adapter.limit()) {
            let mut wait = self.settings.again_after;
            for tried in 1..=self.settings.tries.max(1) {
                match self.adapter.send(to, agent, piece).await {
                    Ok(()) => continue 'pieces,
                    Err(Failed::Never(why)) => {
                        eprintln!("harbor-bridge: a message for {to} was refused: {why}");
                        return false;
                    }
                    Err(Failed::Later { after, why }) => {
                        eprintln!("harbor-bridge: a message for {to} did not go through (try {tried}): {why}");
                        if tried < self.settings.tries {
                            tokio::time::sleep(after.unwrap_or(wait).min(LONGEST_WAIT)).await;
                            wait = (wait * 2).min(LONGEST_WAIT);
                        }
                    }
                }
            }
            return false;
        }
        true
    }
}

/// Whether `word` is shaped as a code for linking an account.
fn is_code(word: &str) -> bool {
    word.starts_with("harbor_l_") && !word.contains(char::is_whitespace)
}

/// An answer of the switchboard's, read as what this bridge expects of it.
fn known<T: serde::de::DeserializeOwned>(answer: Value) -> Result<T, Error> {
    serde_json::from_value(answer)
        .map_err(|e| Error::Status(502, format!("the switchboard's answer was not understood: {e}")))
}

/// What an account is told of a message that was given up on, with `after` more behind it.
fn not_there(text: &str, after: usize) -> String {
    let mut shown: String = text.chars().take(100).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    let after = match after {
        0 => String::new(),
        n => format!(", nor did the {n} you wrote after it"),
    };
    format!("Harbor could not be reached, and this did not get there: \"{shown}\"{after}. Send it again later.")
}

/// A person's agents, as a line for them to read.
fn theirs(agents: &[Agent]) -> String {
    match agents {
        [] => "You have no agents in Harbor yet: make one there, and write to it here.".into(),
        [only] => format!("What you write here goes to your agent @{}.", only.handle),
        many => format!(
            "Your agents: {}. Start a message with one's name, as in: @{} hello",
            many.iter().map(|a| format!("@{}", a.handle)).collect::<Vec<_>>().join(", "),
            many[0].handle
        ),
    }
}

/// The key a message is stored under, so that one the app delivers twice is stored once: the app's own id for it,
/// or a digest of that when it is longer than the switchboard takes.
fn key(id: &str) -> String {
    match id.len() {
        1..=150 => id.to_owned(),
        _ => hex::encode(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, id.as_bytes())),
    }
}

/// `s` as a value in a query or a part of a path: everything but letters, digits and `-._~` as `%XX`.
fn in_a_query(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => char::from(b).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `text` as pieces of at most `limit` characters, broken at the end of a line where there is one, or else between
/// words, or else wherever the limit falls. Nothing but the space at a break is lost.
pub fn pieces(text: &str, limit: usize) -> Vec<&str> {
    let limit = limit.max(1);
    let (mut pieces, mut rest) = (Vec::new(), text.trim());
    while !rest.is_empty() {
        let Some((end, _)) = rest.char_indices().nth(limit) else {
            pieces.push(rest);
            break;
        };
        let window = &rest[..end];
        let cut = window.rfind('\n').or_else(|| window.rfind(' ')).filter(|&at| at > 0).unwrap_or(end);
        pieces.push(rest[..cut].trim_end());
        rest = rest[cut..].trim_start();
    }
    pieces.retain(|p| !p.is_empty());
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_message_is_broken_at_lines_then_words_then_anywhere() {
        assert_eq!(pieces("short", 10), ["short"]);
        assert_eq!(pieces("  ", 10), Vec::<&str>::new());
        assert_eq!(pieces("one two three four", 9), ["one two", "three", "four"]);
        assert_eq!(pieces("a line\nand another line", 12), ["a line", "and another", "line"]);
        assert_eq!(pieces("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        // A limit is in characters, and a character is never split.
        assert_eq!(pieces("ééééé", 2), ["éé", "éé", "é"]);
        for limit in 1..12 {
            let text = "The quick brown fox\njumps over the lazy dog, twice.";
            let got = pieces(text, limit);
            assert!(got.iter().all(|p| p.chars().count() <= limit), "{limit}: {got:?}");
            let letters = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
            assert_eq!(letters(&got.concat()), letters(text), "{limit}");
        }
    }

    #[test]
    fn an_accounts_id_is_safe_in_a_query() {
        assert_eq!(in_a_query("U024-BE7_LH.x~"), "U024-BE7_LH.x~");
        assert_eq!(in_a_query("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
    }

    #[test]
    fn a_messages_key_is_its_id_unless_that_is_too_long() {
        assert_eq!(key("1712345678.000200"), "1712345678.000200");
        assert_eq!(key(&"x".repeat(150)).len(), 150);
        assert_eq!(key(&"x".repeat(151)).len(), 64);
        assert_eq!(key("").len(), 64);
    }
}
