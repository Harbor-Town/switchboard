//! The Teams adapter against a real switchboard and a Microsoft that is not there: one stub that signs the bot in,
//! publishes keys, and takes what the bot writes. Messages come to the bridge's door with tokens signed for real, by
//! a key that is in this repository for everyone to read.
//!
//! Nothing here sleeps: a test waits for the call the bridge makes, and the bridge waits no time between tries.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use harbor_bridge::teams::{Proof, Teams, router};
use harbor_bridge::{Failed, State};
use harbor_sdk::testing::{Org, PATIENCE};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

mod common;
use common::{Running, answer, asked, last_task, made, quick, serve};

const KEY: &[u8] = include_bytes!("../../switchboard/src/testing_issuer/key.der");
const MODULUS: &str = include_str!("../../switchboard/src/testing_issuer/modulus.txt");
const NOW: u64 = 1_800_000_000;

type Answers = Arc<Mutex<VecDeque<(u16, Value)>>>;

/// Microsoft, as far as the bridge uses it.
struct Stub {
    url: String,
    /// What the next activities the bot adds are answered with.
    answers: Answers,
    got: UnboundedReceiver<(String, String, Value)>,
    /// How many times the bot signed in.
    signed_in: Arc<Mutex<u32>>,
    /// How many of the next times it is asked for its keys it cannot say.
    no_keys: Arc<Mutex<u32>>,
}

impl Stub {
    async fn start() -> Self {
        let (answers, signed_in, no_keys) = (Answers::default(), Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
        let (sent, got) = unbounded_channel();
        let app = axum::Router::new().fallback({
            let (answers, signed_in, no_keys) = (answers.clone(), signed_in.clone(), no_keys.clone());
            move |uri: axum::http::Uri, headers: axum::http::HeaderMap, body: String| async move {
                let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
                let (status, said) = match uri.path() {
                    "/openid" if *no_keys.lock().unwrap() > 0 => {
                        *no_keys.lock().unwrap() -= 1;
                        (502, json!({}))
                    }
                    "/openid" => (200, json!({
                        "issuer": "https://api.botframework.com",
                        "jwks_uri": format!("http://{}/keys", header("host")),
                        "id_token_signing_alg_values_supported": ["RS256", "HS256", "one not known here"],
                    })),
                    "/keys" => {
                        let key = |kid: &str, endorsements: Value| {
                            json!({"kty": "RSA", "use": "sig", "kid": kid, "n": MODULUS.trim(), "e": "AQAB", "endorsements": endorsements})
                        };
                        let odd = json!({"kty": "a kind not known here", "kid": "odd"});
                        (200, json!({"keys": [odd, key("teams", json!(["msteams"])), key("chat", json!(["webchat"]))]}))
                    }
                    "/tenant-1/oauth2/v2.0/token" => {
                        let scope = "scope=https%3A%2F%2Fapi.botframework.com%2F.default";
                        assert!(body.contains("grant_type=client_credentials") && body.contains(scope), "{body}");
                        if body.contains("client_secret=password") {
                            let mut times = signed_in.lock().unwrap();
                            *times += 1;
                            (200, json!({"access_token": format!("token-{times}"), "expires_in": 3600}))
                        } else {
                            (401, json!({"error": "invalid_client", "error_description": "a long story"}))
                        }
                    }
                    path => {
                        let body = serde_json::from_str(&body).unwrap();
                        let _ = sent.send((path.to_owned(), header("authorization"), body));
                        answers.lock().unwrap().pop_front().unwrap_or((201, json!({"id": "1"})))
                    }
                };
                axum::http::Response::builder()
                    .status(status)
                    .header("retry-after", "0")
                    .body(axum::body::Body::from(said.to_string()))
                    .unwrap()
            }
        });
        Self { url: serve(app).await, answers, got, signed_in, no_keys }
    }

    fn bot(&self, password: &str, state: &State) -> Teams {
        Teams::at(&self.url, "app-1", password, "tenant-1", state.clone())
    }

    /// The next activity the bot adds, whatever it was answered: the token it came with, and what it is. It is to
    /// the one chat there is.
    async fn next(&mut self) -> (String, Value) {
        let next = tokio::time::timeout(PATIENCE, self.got.recv()).await.expect("the bridge sent nothing more");
        let (path, by, activity) = next.unwrap();
        assert_eq!(path, "/amer/v3/conversations/a%3A1/activities");
        (by, activity)
    }

    /// The next activity, which is the bridge's own words.
    async fn told(&mut self) -> String {
        let (_, said) = self.next().await;
        assert_eq!((&said["type"], &said["textFormat"]), (&json!("message"), &json!("plain")), "{said}");
        said["text"].as_str().unwrap().to_owned()
    }

    /// What the Bot Connector posts when a person writes `text` to the bot.
    fn wrote(&self, id: &str, text: &str) -> Value {
        json!({
            "type": "message", "id": id, "channelId": "msteams", "serviceUrl": format!("{}/amer/", self.url),
            "from": {"id": "29:1", "name": "Sly", "aadObjectId": "person-1"},
            "conversation": {"conversationType": "personal", "id": "a:1"}, "recipient": {"id": "28:app-1"},
            "textFormat": "plain", "text": text, "channelData": {"tenant": {"id": "tenant-1"}},
        })
    }

    /// What the Bot Connector's token says for a message from here.
    fn claims(&self) -> Value {
        json!({
            "iss": "https://api.botframework.com", "aud": "app-1", "nbf": NOW - 60, "exp": NOW + 3600,
            "serviceurl": format!("{}/amer/", self.url),
        })
    }

    /// The Bot Connector delivers `activity`. Gives the status.
    async fn delivers(&self, door: &str, activity: &Value) -> u16 {
        knock(door, &signed("teams", &self.claims()), activity).await
    }
}

fn signed(kid: &str, claims: &Value) -> String {
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    header.kid = Some(kid.to_owned());
    jsonwebtoken::encode(&header, claims, &jsonwebtoken::EncodingKey::from_rsa_der(KEY)).unwrap()
}

async fn knock(door: &str, token: &str, activity: &Value) -> u16 {
    let sent = harbor_sdk::tls::client().post(format!("{door}/teams/messages")).bearer_auth(token);
    sent.body(activity.to_string()).send().await.unwrap().status().as_u16()
}

/// A bridge of `org`'s that speaks to the stub, and the door messages come to it by.
async fn teams(org: &Org, stub: &Stub, state: State) -> (Running<Teams>, String) {
    let (id, token) = made(org, "teams").await;
    let chat = Running::start(org, &id, &token, stub.bot("password", &state), state, quick()).await;
    let proof = Proof::at(&format!("{}/openid", stub.url), "APP-1", Arc::new(|| NOW));
    let door = serve(router(chat.bridge.clone(), proof)).await;
    (chat, door)
}

#[tokio::test]
async fn only_what_the_bot_connector_signed_for_this_bot_is_heard() {
    let org = Org::new().await;
    let mut stub = Stub::start().await;
    let (_chat, door) = teams(&org, &stub, State::in_memory()).await;
    let hello = stub.wrote("1", "hello");
    let with = |name: &str, value: Value| {
        let mut claims = stub.claims();
        claims[name] = value;
        signed("teams", &claims)
    };
    let good = signed("teams", &stub.claims());
    let (rest, signature) = good.rsplit_once('.').unwrap();
    // The public key, passed off as a shared secret.
    let mut shared = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
    shared.kid = Some("teams".into());
    let secret = jsonwebtoken::EncodingKey::from_secret(MODULUS.trim().as_bytes()).unwrap();
    let shared = jsonwebtoken::encode(&shared, &stub.claims(), &secret).unwrap();
    let another = with("aud", json!("app-2"));
    let swapped = format!("{}.{signature}", another.rsplit_once('.').unwrap().0);
    for (token, status, why) in [
        (String::new(), 401, "no token"),
        ("not.a.token".into(), 401, "not a token"),
        (rest.to_owned(), 401, "no signature"),
        (swapped, 401, "a signature of something else"),
        (shared, 401, "not signed with a key pair"),
        (signed("unknown", &stub.claims()), 401, "a key it does not publish"),
        (signed("chat", &stub.claims()), 403, "a key that may not speak for Teams"),
        (with("iss", json!("https://example.com")), 401, "another issuer"),
        (another, 401, "another bot"),
        (with("exp", json!(NOW - 301)), 401, "ran out"),
        (with("nbf", json!(NOW + 301)), 401, "not begun"),
        (with("serviceurl", json!("https://example.com/")), 401, "another service than the message says"),
    ] {
        assert_eq!(knock(&door, &token, &hello).await, status, "{why}");
    }
    // Good, and by the other spelling. The bot answers each, which is all it was sent.
    let mut documented = stub.claims();
    documented["serviceUrl"] = documented.as_object_mut().unwrap().remove("serviceurl").unwrap();
    for (id, token) in [("2", good), ("3", signed("teams", &documented)), ("4", with("exp", json!(NOW - 299)))] {
        assert_eq!(knock(&door, &token, &stub.wrote(id, "hello")).await, 200);
        assert!(stub.told().await.ends_with("link <code>"), "an account no one linked is told how to");
    }
    assert!(stub.got.is_empty());
}

#[tokio::test]
async fn keys_that_could_not_be_read_are_asked_for_again_with_the_next_message() {
    let org = Org::new().await;
    let mut stub = Stub::start().await;
    *stub.no_keys.lock().unwrap() = 1;
    let (_chat, door) = teams(&org, &stub, State::in_memory()).await;
    let hello = stub.wrote("1", "hello");
    assert_eq!(stub.delivers(&door, &hello).await, 503);
    assert_eq!(stub.delivers(&door, &hello).await, 200);
    stub.told().await;
    // A key that is here is used without asking, though one that is not was just asked for and cannot be.
    *stub.no_keys.lock().unwrap() = 1;
    assert_eq!(knock(&door, &signed("unknown", &stub.claims()), &hello).await, 401);
    assert_eq!(stub.delivers(&door, &hello).await, 200);
    assert_eq!(*stub.no_keys.lock().unwrap(), 1, "no one was asked again so soon");
}

#[tokio::test]
async fn a_person_writes_to_their_agent_from_teams_and_reads_what_it_says() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stub = Stub::start().await;
    let (chat, door) = teams(&org, &stub, State::in_memory()).await;
    let code = org.me.post(&format!("/v1/bridges/{}/links", chat.id), json!({})).await.ok()["code"].clone();
    let link = stub.wrote("1", &format!("link {}", code.as_str().unwrap()));
    assert_eq!(stub.delivers(&door, &link).await, 200);
    assert!(stub.told().await.contains("@fox"));

    // What is not a person of the bot's tenant writing to it alone is let go by.
    let mut group = stub.wrote("2", "in a group");
    group["conversation"]["conversationType"] = json!("groupChat");
    let mut stranger = stub.wrote("3", "from another tenant");
    stranger["channelData"]["tenant"]["id"] = json!("tenant-2");
    let mut added = stub.wrote("4", "the bot was added");
    added["type"] = json!("conversationUpdate");
    let mut picture = stub.wrote("5", "");
    picture["attachments"] = json!([{"contentType": "image/png"}]);
    for ignored in [group, stranger, added, picture] {
        assert_eq!(stub.delivers(&door, &ignored).await, 200, "{ignored}");
    }
    // A message that comes twice is said once. The answer to what follows shows both were through.
    for _ in 0..2 {
        assert_eq!(stub.delivers(&door, &stub.wrote("6", "dig&nbsp;a hole &lt; 2 &amp;amp; 3")).await, 200);
    }
    assert_eq!(stub.delivers(&door, &stub.wrote("7", "agents")).await, 200);
    stub.told().await;
    assert_eq!(asked(&org).await, [(fox.clone(), "dig a hole < 2 &amp; 3".to_owned())]);

    let task = last_task(&org).await;
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    assert_eq!(stub.next().await.1, json!({"type": "typing"}));
    answer(&org, &fox, "It *is* dug.").await;
    let said = json!({"type": "message", "textFormat": "extendedmarkdown", "text": "**@fox**\n\nIt *is* dug."});
    assert_eq!(stub.next().await, ("Bearer token-1".to_owned(), said));
    assert_eq!(*stub.signed_in.lock().unwrap(), 1, "one token does for as long as it is good");
}

#[tokio::test]
async fn what_teams_puts_off_is_sent_again_and_what_it_refuses_is_not() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stub = Stub::start().await;
    let (chat, door) = teams(&org, &stub, State::in_memory()).await;
    let code = org.me.post(&format!("/v1/bridges/{}/links", chat.id), json!({})).await.ok()["code"].clone();
    let link = stub.wrote("1", &format!("link {}", code.as_str().unwrap()));
    assert_eq!(stub.delivers(&door, &link).await, 200);
    stub.told().await;

    // Slow, and then the token is no longer taken: the bot signs in again and sends the same.
    stub.answers.lock().unwrap().extend([(408, json!({})), (401, json!({}))]);
    org.say(&fox, "dig").await;
    answer(&org, &fox, "dug").await;
    for by in ["Bearer token-1", "Bearer token-1", "Bearer token-2"] {
        let (with, said) = stub.next().await;
        assert_eq!((with.as_str(), &said["text"]), (by, &json!("**@fox**\n\ndug")));
    }
    // Refused: the next thing Teams gets is the next message.
    let blocked = json!({"error": {"code": "MessageWritesBlocked"}});
    stub.answers.lock().unwrap().push_back((403, blocked));
    for text in ["refused", "and on"] {
        org.say(&fox, "again").await;
        answer(&org, &fox, text).await;
        assert_eq!(stub.next().await.1["text"], format!("**@fox**\n\n{text}"));
    }
}

#[tokio::test]
async fn a_bridge_that_was_stopped_knows_where_to_write() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stub = Stub::start().await;
    let file = std::env::temp_dir().join(format!("harbor-bridge-teams-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let (id, token) = {
        let (chat, door) = teams(&org, &stub, State::load(file.clone()).unwrap()).await;
        let code = org.me.post(&format!("/v1/bridges/{}/links", chat.id), json!({})).await.ok()["code"].clone();
        let link = stub.wrote("1", &format!("link {}", code.as_str().unwrap()));
        assert_eq!(stub.delivers(&door, &link).await, 200);
        stub.told().await;
        (chat.id.clone(), chat.token.clone())
    };
    let state = State::load(file.clone()).unwrap();
    let _again = Running::start(&org, &id, &token, stub.bot("password", &state), state, quick()).await;
    org.say(&fox, "dig").await;
    answer(&org, &fox, "dug").await;
    assert_eq!(stub.next().await.1["text"], "**@fox**\n\ndug");
    std::fs::remove_file(&file).unwrap();
}

#[tokio::test]
async fn a_bot_microsoft_does_not_know_finds_out_as_it_starts() {
    let stub = Stub::start().await;
    let state = State::in_memory();
    assert!(stub.bot("password", &state).sign_in().await.is_ok());
    match stub.bot("wrong", &state).sign_in().await {
        Err(Failed::Never(why)) => {
            assert!(why.contains("invalid_client") && !why.contains("a long story"), "{why}");
        }
        other => panic!("expected to be refused, got {other:?}"),
    }
}
