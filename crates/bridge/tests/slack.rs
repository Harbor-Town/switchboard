//! The Slack adapter against a real switchboard and a Slack that is not there: a stub of Slack's Web API that keeps
//! each call and answers as told, and events posted to the bridge's door signed as Slack signs them.
//!
//! Nothing here sleeps: a test waits for the call the bridge makes, and the bridge waits no time between tries.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use harbor_bridge::slack::{Signing, Slack, router};
use harbor_bridge::{Bridge, State};
use harbor_sdk::testing::{Org, PATIENCE};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

mod common;
use common::{Running, answer, asked, gone, last_task, made, quick, serve};

/// What the stub answers a call with: a status, `Retry-After` if any, and the body.
type Answers = Arc<Mutex<VecDeque<(u16, Option<&'static str>, Value)>>>;

/// Slack's Web API, as far as the bridge uses it. Each call is kept: the method, the `Authorization` it came with,
/// and its body. It answers with what it was told to, or else that it did what was asked.
struct Api {
    url: String,
    answers: Answers,
    got: UnboundedReceiver<(String, String, Value)>,
}

impl Api {
    async fn start() -> Self {
        let answers = Answers::default();
        let (sent, got) = unbounded_channel();
        let app = axum::Router::new().fallback({
            let answers = answers.clone();
            move |uri: axum::http::Uri, headers: axum::http::HeaderMap, body: String| async move {
                let method = uri.path().trim_start_matches("/api/").to_owned();
                let by = headers["authorization"].to_str().unwrap().to_owned();
                assert_eq!(headers["content-type"], "application/json");
                let done = match method.as_str() {
                    "conversations.open" => json!({"ok": true, "channel": {"id": "D9"}}),
                    "auth.test" => json!({"ok": true, "team_id": "T1", "user_id": "U0"}),
                    _ => json!({"ok": true}),
                };
                let _ = sent.send((method, by, serde_json::from_str(&body).unwrap()));
                let (status, retry_after, said) = answers.lock().unwrap().pop_front().unwrap_or((200, None, done));
                let mut answer = axum::http::Response::builder().status(status);
                if let Some(seconds) = retry_after {
                    answer = answer.header("retry-after", seconds);
                }
                answer.body(axum::body::Body::from(said.to_string())).unwrap()
            }
        });
        Self { url: format!("{}/api", serve(app).await), answers, got }
    }

    /// The next call Slack got, whatever it answered: the method and the body.
    async fn next(&mut self) -> (String, Value) {
        let (method, by, body) =
            tokio::time::timeout(PATIENCE, self.got.recv()).await.expect("the bridge called nothing more").unwrap();
        assert_eq!(by, "Bearer xoxb-test");
        (method, body)
    }

    /// The next call, which posts what an agent said, as markdown: the channel and the text.
    async fn posted(&mut self) -> (String, String) {
        let (method, body) = self.next().await;
        assert_eq!(method, "chat.postMessage", "{body}");
        assert_eq!(body.as_object().unwrap().len(), 2, "{body}");
        (body["channel"].as_str().unwrap().to_owned(), body["markdown_text"].as_str().unwrap().to_owned())
    }

    /// The next call, which posts the bridge's own words, as plain text: the channel and the text.
    async fn told(&mut self) -> (String, String) {
        let (method, body) = self.next().await;
        assert_eq!(method, "chat.postMessage", "{body}");
        assert_eq!((body.as_object().unwrap().len(), &body["mrkdwn"]), (3, &json!(false)), "{body}");
        (body["channel"].as_str().unwrap().to_owned(), body["text"].as_str().unwrap().to_owned())
    }

    fn answers(&self, with: impl IntoIterator<Item = (u16, Option<&'static str>, Value)>) {
        self.answers.lock().unwrap().extend(with);
    }
}

const NOW: u64 = 1_800_000_000;

fn signing(now: u64) -> Signing {
    Signing::new(b"the signing secret of the Slack app", Arc::new(move || now))
}

/// A bridge of `org`'s that speaks to the stub, and the door Slack's events come to it by.
async fn slack(org: &Org, api: &Api) -> (Running<Slack>, String) {
    let (id, token) = made(org, "slack").await;
    let chat = Running::start(org, &id, &token, Slack::at(&api.url, "xoxb-test"), State::in_memory(), quick()).await;
    let door = serve(router(chat.bridge.clone(), signing(NOW))).await;
    (chat, door)
}

/// POST `body` to the bridge's door as Slack would, signed by `by`. Gives the status and what was answered.
async fn knock(door: &str, by: &Signing, body: &str) -> (u16, String) {
    let (timestamp, signature) = by.sign(body.as_bytes());
    let sent = harbor_sdk::tls::client()
        .post(format!("{door}/slack/events"))
        .header("x-slack-request-timestamp", timestamp)
        .header("x-slack-signature", signature)
        .body(body.to_owned())
        .send()
        .await
        .unwrap();
    (sent.status().as_u16(), sent.text().await.unwrap())
}

/// The event Slack sends when `user` writes `text` to the bot in the direct message `channel`.
fn wrote(user: &str, channel: &str, ts: &str, text: &str) -> Value {
    json!({
        "type": "event_callback",
        "team_id": "T1",
        "api_app_id": "A1",
        "event_id": format!("Ev{ts}"),
        "event_time": NOW,
        "event": {
            "type": "message", "channel_type": "im", "channel": channel, "user": user, "text": text, "ts": ts,
            "event_ts": ts, "client_msg_id": "c1",
        },
    })
}

/// Slack delivers `event`, well signed. Gives the status.
async fn delivers(door: &str, event: &Value) -> u16 {
    knock(door, &signing(NOW), &event.to_string()).await.0
}

#[tokio::test]
async fn only_slack_is_heard_and_it_is_answered_when_it_asks_who_is_there() {
    let org = Org::new().await;
    let api = Api::start().await;
    let (_chat, door) = slack(&org, &api).await;
    let asks = json!({"type": "url_verification", "token": "old", "challenge": "3eZbrw1aB"}).to_string();
    let (status, answered) = knock(&door, &signing(NOW), &asks).await;
    assert_eq!((status, serde_json::from_str::<Value>(&answered).unwrap()), (200, json!({"challenge": "3eZbrw1aB"})));

    let other = Signing::new(b"another secret", Arc::new(|| NOW));
    assert_eq!(knock(&door, &other, &asks).await, (401, String::new()), "another secret");
    assert_eq!(knock(&door, &signing(NOW - 301), &asks).await.0, 401, "signed too long ago");
    let unsigned = harbor_sdk::tls::client().post(format!("{door}/slack/events")).body(asks).send().await.unwrap();
    assert_eq!(unsigned.status().as_u16(), 401);
    assert_eq!(knock(&door, &signing(NOW), "not json").await.0, 422);
    // Something else Slack may send is taken and let go.
    assert_eq!(delivers(&door, &json!({"type": "app_rate_limited", "team_id": "T1"})).await, 200);
}

#[tokio::test]
async fn a_person_writes_to_their_agent_from_slack_and_reads_what_it_says() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut api = Api::start().await;
    let (chat, door) = slack(&org, &api).await;

    // The bot's token says which workspace it is of. What comes from another is let go by, though the app's
    // secret signed it: a user id is one person only inside a workspace.
    assert_eq!(chat.bridge.adapter().sign_in().await.unwrap(), "T1");
    assert_eq!(api.next().await, ("auth.test".to_owned(), json!({})));
    let mut elsewhere = wrote("U1", "D1", "99.1", "hello from another workspace");
    elsewhere["team_id"] = json!("T2");
    assert_eq!(delivers(&door, &elsewhere).await, 200);
    // An account no one linked is told how to, in plain text that Slack shows as it is written.
    assert_eq!(delivers(&door, &wrote("U1", "D1", "99.2", "hello")).await, 200);
    let (channel, text) = api.told().await;
    assert_eq!(channel, "D1");
    assert!(text.ends_with("link &lt;code&gt;"), "{text}");

    // The code sent from Slack links the account, and the bot says so where it was written to.
    let code = org.me.post(&format!("/v1/bridges/{}/links", chat.id), json!({})).await.ok()["code"].clone();
    let link = wrote("U1", "D1", "100.1", &format!("link {}", code.as_str().unwrap()));
    assert_eq!(delivers(&door, &link).await, 200);
    let (channel, text) = api.told().await;
    assert_eq!(channel, "D1");
    assert!(text.contains("@fox"), "{text}");

    // What was typed is what Harbor gets, not Slack's writing of it.
    let asks =
        wrote("U1", "D1", "100.2", "is 1 &lt; 2 &amp; why, says <https://harbor.town/a?b=1&amp;c=2|harbor.town>?");
    assert_eq!(delivers(&door, &asks).await, 200);
    let typed = "is 1 < 2 & why, says harbor.town (https://harbor.town/a?b=1&c=2)?";
    assert_eq!(asked(&org).await, [(fox.clone(), typed.to_owned())]);

    // Slack sends it again, and nothing more is said. Nor by what is not a person writing to the bot.
    assert_eq!(delivers(&door, &asks).await, 200);
    let mut bots = wrote("U1", "D1", "100.3", "the bot's own");
    bots["event"]["bot_id"] = json!("B1");
    let mut edit = wrote("U1", "D1", "100.4", "an edit");
    edit["event"]["subtype"] = json!("message_changed");
    let mut elsewhere = wrote("U1", "C1", "100.5", "in a channel");
    elsewhere["event"]["channel_type"] = json!("channel");
    let mut empty = wrote("U1", "D1", "100.6", "");
    empty["event"]["subtype"] = json!("file_share");
    let mut reaction = wrote("U1", "D1", "100.7", "a reaction");
    reaction["event"]["type"] = json!("reaction_added");
    for ignored in [bots, edit, elsewhere, empty, reaction] {
        assert_eq!(delivers(&door, &ignored).await, 200, "{ignored}");
    }
    assert_eq!(asked(&org).await.len(), 1);

    // The agent begins, which marks the message it was asked in, though it is not the last they wrote, and answers
    // under its name.
    let task = last_task(&org).await;
    assert_eq!(delivers(&door, &wrote("U1", "D1", "100.9", "agents")).await, 200);
    assert!(api.told().await.1.contains("@fox"));
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    assert_eq!(
        api.next().await,
        ("reactions.add".to_owned(), json!({"channel": "D1", "timestamp": "100.2", "name": "eyes"}))
    );
    answer(&org, &fox, "It is, since `1 < 2`.").await;
    assert_eq!(api.posted().await, ("D1".to_owned(), "**@fox**\n\nIt is, since `1 < 2`.".to_owned()));

    // A message with a file is heard for its text, and so is an answer in a thread sent to the conversation too.
    let mut file = wrote("U1", "D1", "101.1", "and this?");
    file["event"]["subtype"] = json!("file_share");
    let mut thread = wrote("U1", "D1", "101.2", "and that?");
    thread["event"]["subtype"] = json!("thread_broadcast");
    for heard in [file, thread] {
        assert_eq!(delivers(&door, &heard).await, 200);
    }
    assert_eq!(asked(&org).await.len(), 3);

    // Asked in Harbor, the agent begins and answers: nothing they wrote in Slack is marked for it.
    org.say(&fox, "from Harbor").await;
    let task = last_task(&org).await;
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    answer(&org, &fox, "to Slack too").await;
    assert_eq!(api.posted().await, ("D1".to_owned(), "**@fox**\n\nto Slack too".to_owned()));
}

#[tokio::test]
async fn what_slack_puts_off_is_sent_again_and_what_it_refuses_is_not() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut api = Api::start().await;
    let (chat, _door) = slack(&org, &api).await;
    // Linked without a word from Slack, as after a restart: the bot has to ask Slack where to write.
    chat.links(&org, "U1").await;
    assert_eq!(api.next().await, ("conversations.open".to_owned(), json!({"users": "U1"})));
    assert_eq!(api.told().await.0, "D9");

    // Busy by its status, busy by its body, then there: one message, three times, and never opened again.
    chat.hears("U1", "dig a hole").await;
    api.answers([(429, Some("0"), json!({})), (200, None, json!({"ok": false, "error": "ratelimited"}))]);
    answer(&org, &fox, "dug").await;
    for _ in 0..3 {
        assert_eq!(api.posted().await, ("D9".to_owned(), "**@fox**\n\ndug".to_owned()));
    }

    // Refused: the next thing Slack gets is the next message.
    api.answers([(200, None, json!({"ok": false, "error": "channel_not_found"}))]);
    org.say(&fox, "again").await;
    answer(&org, &fox, "refused").await;
    assert_eq!(api.posted().await.1, "**@fox**\n\nrefused");
    // Slack is broken, with an answer that is not its own, and then does not take the bot's token: both may be
    // put right, so the message waits.
    api.answers([(502, None, json!("bad gateway")), (200, None, json!({"ok": false, "error": "invalid_auth"}))]);
    org.say(&fox, "once more").await;
    answer(&org, &fox, "done").await;
    for _ in 0..3 {
        assert_eq!(api.posted().await.1, "**@fox**\n\ndone");
    }
}

#[tokio::test]
async fn a_mark_slack_already_has_or_will_not_take_holds_nothing_up() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut api = Api::start().await;
    let (chat, door) = slack(&org, &api).await;
    chat.links(&org, "U1").await;
    api.next().await;
    api.told().await;
    assert_eq!(delivers(&door, &wrote("U1", "D1", "200.1", "dig")).await, 200);
    api.answers([(200, None, json!({"ok": false, "error": "missing_scope"}))]);
    let task = last_task(&org).await;
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    assert_eq!(api.next().await.0, "reactions.add");
    answer(&org, &fox, "dug").await;
    // Written where the person last wrote, which is not where Slack first opened.
    assert_eq!(api.posted().await, ("D1".to_owned(), "**@fox**\n\ndug".to_owned()));
}

#[tokio::test]
async fn slack_is_told_to_send_again_what_harbor_could_not_take() {
    let api = Api::start().await;
    let gone = gone().await;
    let app = Slack::at(&api.url, "xoxb-test");
    let bridge = Arc::new(Bridge::new(&gone, "harbor_b_none", app, State::in_memory(), quick()));
    let door = serve(router(bridge, signing(NOW))).await;
    let event = wrote("U1", "D1", "300.1", "hello");
    // Each delivery is tried: one that failed is not taken for one that is done.
    assert_eq!(delivers(&door, &event).await, 503);
    assert_eq!(delivers(&door, &event).await, 503);
}
