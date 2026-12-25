//! Bridges: an account in another app linked to a person, and what a bridge may read and say for them.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use crate::{Client, Org, Target, opened};

/// A bridge in the org, signed in, and its id.
async fn bridge(org: &Org, name: &str) -> (Client, String) {
    let made = org.me.post("/v1/bridges", json!({"name": name})).await.ok();
    (org.client(made["token"].as_str().expect("a new bridge comes with its token")), made["id"].as_str().unwrap().to_owned())
}

/// `who` asks for a code, and the account `outside` sends it to the bridge.
async fn link(who: &Client, bridge: &Client, id: &str, outside: &str) -> Value {
    let code = who.post(&format!("/v1/bridges/{id}/links"), json!({})).await.ok()["code"].clone();
    bridge.post("/v1/bridge/links", json!({"code": code, "outside": outside})).await.ok()
}

async fn say(bridge: &Client, outside: &str, to: &str, text: &str, key: &str) -> crate::Reply {
    bridge.post("/v1/bridge/messages", json!({"for": outside, "to": to, "text": text, "key": key})).await
}

/// What the bridge reads after `after`: the events, and how far it read.
async fn read(bridge: &Client, after: i64) -> (Vec<Value>, i64) {
    let got = bridge.get(&format!("/v1/bridge/events?after={after}")).await.ok();
    (got["events"].as_array().expect("events").clone(), got["seq"].as_i64().expect("a seq"))
}

fn texts(events: &[Value]) -> Vec<&str> {
    events.iter().filter_map(|e| e["body"]["text"].as_str()).collect()
}

pub async fn an_admin_makes_a_bridge_and_its_token_is_shown_once(t: Target) {
    let org = Org::new(&t).await;
    let made = org.me.post("/v1/bridges", json!({"name": "chat"})).await.ok();
    let token = made["token"].as_str().expect("a token");
    assert!(token.starts_with("harbor_b_"), "{token}");
    assert_eq!((&made["name"], &made["created_by"]), (&json!("chat"), &json!(org.me_id)));
    let listed = org.me.get("/v1/bridges").await.ok();
    assert_eq!(listed["bridges"].as_array().unwrap().len(), 1);
    let it = &listed["bridges"][0];
    assert_eq!((&it["id"], &it["name"]), (&made["id"], &json!("chat")));
    assert!(it.get("token").is_none() && it.get("link").is_none(), "{it}");
    // It is a bridge's token and nothing else's, and no one else's token is a bridge's.
    org.client(token).get("/v1/me").await.fails(401);
    org.client(token).get("/v1/bridge/events").await.ok();
    org.me.get("/v1/bridge/events").await.fails(401);
    org.runner.get("/v1/bridge/events").await.fails(401);
}

pub async fn a_bad_bridge_is_not_made(t: Target) {
    let org = Org::new(&t).await;
    org.me.post("/v1/bridges", json!({"name": " "})).await.fails(422);
    org.runner.post("/v1/bridges", json!({"name": "chat"})).await.fails(403);
    bridge(&org, "chat").await;
    org.me.post("/v1/bridges", json!({"name": "chat"})).await.fails(409);
    assert_eq!(org.me.get("/v1/bridges").await.ok()["bridges"].as_array().unwrap().len(), 1);
}

pub async fn a_removed_bridge_is_gone_for_good(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (chat, id) = bridge(&org, "chat").await;
    link(&org.me, &chat, &id, "U1").await;
    org.runner.post(&format!("/v1/bridges/{id}/remove"), json!({})).await.fails(403);
    org.me.post(&format!("/v1/bridges/{id}/remove"), json!({})).await.ok();
    chat.get("/v1/bridge/events").await.fails(401);
    say(&chat, "U1", &fox, "hi", "1").await.fails(401);
    assert_eq!(org.me.get("/v1/bridges").await.ok()["bridges"], json!([]));
    org.me.post(&format!("/v1/bridges/{id}/remove"), json!({})).await.fails(404);
    org.me.post(&format!("/v1/bridges/{id}/links"), json!({})).await.fails(404);
    // Its name is free, and a bridge that takes it starts with no one linked.
    let (again, _) = bridge(&org, "chat").await;
    again.get("/v1/bridge/agents?for=U1").await.fails(404);
}

pub async fn a_code_links_the_account_that_sends_it_once(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (chat, id) = bridge(&org, "chat").await;
    let (other, other_id) = bridge(&org, "other").await;
    chat.get("/v1/bridge/agents?for=U1").await.fails(404);
    let asked = org.me.post(&format!("/v1/bridges/{id}/links"), json!({})).await.ok();
    let code = asked["code"].as_str().expect("a code");
    assert!(code.starts_with("harbor_l_") && asked["expires_at"].is_string(), "{asked}");
    // A code is for the bridge it was asked on.
    other.post("/v1/bridge/links", json!({"code": code, "outside": "U1"})).await.fails(404);
    let linked = chat.post("/v1/bridge/links", json!({"code": code, "outside": "U1"})).await.ok();
    assert_eq!(linked["person"], json!({"id": org.me_id, "handle": "me", "name": "me"}));
    assert_eq!(linked["agents"], json!([{"id": fox, "handle": "fox", "name": "fox"}]));
    chat.post("/v1/bridge/links", json!({"code": code, "outside": "U2"})).await.fails(404);
    chat.post("/v1/bridge/links", json!({"code": "harbor_l_nothing", "outside": "U2"})).await.fails(404);
    chat.post("/v1/bridge/links", json!({"code": code, "outside": ""})).await.fails(422);
    assert_eq!(chat.get("/v1/bridge/agents?for=U1").await.ok(), linked);
    // The person sees their own link, on the bridge it is on.
    let listed = org.me.get("/v1/bridges").await.ok();
    let on = |id: &str| listed["bridges"].as_array().unwrap().iter().find(|b| b["id"] == id).unwrap()["link"].clone();
    assert_eq!((on(&id)["outside"].clone(), on(&other_id)), (json!("U1"), Value::Null));
    // A code lasts minutes, and only so many.
    org.me.post(&format!("/v1/bridges/{id}/links"), json!({"minutes": 0})).await.fails(422);
    org.me.post(&format!("/v1/bridges/{id}/links"), json!({"minutes": 100000})).await.fails(422);
    org.runner.post(&format!("/v1/bridges/{id}/links"), json!({})).await.fails(403);
}

pub async fn of_a_persons_codes_and_links_the_newest_wins(t: Target) {
    let org = Org::new(&t).await;
    let (bob, bob_id) = org.person("bob").await;
    let (chat, id) = bridge(&org, "chat").await;
    // Asking again withdraws the code before.
    let first = org.me.post(&format!("/v1/bridges/{id}/links"), json!({})).await.ok()["code"].clone();
    let second = org.me.post(&format!("/v1/bridges/{id}/links"), json!({})).await.ok()["code"].clone();
    chat.post("/v1/bridge/links", json!({"code": first, "outside": "U1"})).await.fails(404);
    chat.post("/v1/bridge/links", json!({"code": second, "outside": "U1"})).await.ok();
    // The person links another account: the one before is linked to no one.
    link(&org.me, &chat, &id, "U2").await;
    chat.get("/v1/bridge/agents?for=U1").await.fails(404);
    assert_eq!(chat.get("/v1/bridge/agents?for=U2").await.ok()["person"]["id"], json!(org.me_id));
    // The account is linked by someone else: it is theirs, and the first person has no link.
    link(&bob, &chat, &id, "U2").await;
    assert_eq!(chat.get("/v1/bridge/agents?for=U2").await.ok()["person"]["id"], json!(bob_id));
    assert!(org.me.get("/v1/bridges").await.ok()["bridges"][0].get("link").is_none());
}

pub async fn a_link_ends_when_either_side_says_so_or_the_persons_tokens_do(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (chat, id) = bridge(&org, "chat").await;
    org.me.post(&format!("/v1/bridges/{id}/unlink"), json!({})).await.fails(404);
    // The person ends it.
    link(&org.me, &chat, &id, "U1").await;
    org.me.post(&format!("/v1/bridges/{id}/unlink"), json!({})).await.ok();
    chat.get("/v1/bridge/agents?for=U1").await.fails(404);
    say(&chat, "U1", &fox, "hi", "1").await.fails(403);
    // The account ends it.
    link(&org.me, &chat, &id, "U1").await;
    chat.post("/v1/bridge/unlink", json!({"for": "U1"})).await.ok();
    chat.post("/v1/bridge/unlink", json!({"for": "U1"})).await.fails(404);
    chat.get("/v1/bridge/agents?for=U1").await.fails(404);
    // Unlinking withdraws a code that is waiting too.
    let code = org.me.post(&format!("/v1/bridges/{id}/links"), json!({})).await.ok()["code"].clone();
    org.me.post(&format!("/v1/bridges/{id}/unlink"), json!({})).await.ok();
    chat.post("/v1/bridge/links", json!({"code": code, "outside": "U1"})).await.fails(404);
    // A link is as good as a token of the person's, so it ends when all of theirs do, and so does a code.
    let (bob, _) = org.person("bob").await;
    let (ann, _) = org.person("ann").await;
    link(&bob, &chat, &id, "U2").await;
    let code = ann.post(&format!("/v1/bridges/{id}/links"), json!({})).await.ok()["code"].clone();
    bob.post("/v1/tokens/revoke-all", json!({})).await.ok();
    ann.post("/v1/tokens/revoke-all", json!({})).await.ok();
    chat.get("/v1/bridge/agents?for=U2").await.fails(404);
    chat.post("/v1/bridge/links", json!({"code": code, "outside": "U3"})).await.fails(404);
}

pub async fn a_bridge_says_what_a_linked_person_said_to_an_agent_they_own(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (chat, id) = bridge(&org, "chat").await;
    link(&org.me, &chat, &id, "U1").await;
    let sent = say(&chat, "U1", &fox, "hello from outside", "m1").await.ok();
    assert_eq!((&sent["kind"], &sent["actor"]), (&json!("message"), &json!(org.me_id)), "it is the person's message");
    assert_eq!(sent["body"]["text"], "hello from outside");
    assert_eq!(sent["body"]["to"], json!([fox]));
    assert_eq!(sent["body"]["via"], json!({"bridge": id}), "and says what carried it");
    let task = org.task(&opened(&sent)).await;
    assert_eq!((&task["assignee"], &task["state"]), (&json!(fox), &json!("open")));
    // It is in the same direct conversation as what the person says there themself.
    let own = org.say(&fox, "and from inside").await;
    assert_eq!(own["conversation"], sent["conversation"]);
    assert!(own["body"].get("via").is_none(), "{own}");
    assert_eq!(org.log().await.iter().filter(|e| e["kind"] == "message").count(), 2);
}

pub async fn a_bridge_says_nothing_but_for_a_linked_person_to_their_own_agent(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (bob, bob_id) = org.person("bob").await;
    let (_, bobs_runner) = {
        let r = bob.post("/v1/runners", json!({"name": "bobs"})).await.ok();
        ((), r["id"].as_str().unwrap().to_owned())
    };
    let owl = bob.post("/v1/agents", json!({"handle": "owl", "name": "owl", "runner": bobs_runner})).await.ok()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (chat, id) = bridge(&org, "chat").await;
    let before = org.log().await.len();
    say(&chat, "U1", &fox, "not linked", "1").await.fails(403);
    link(&org.me, &chat, &id, "U1").await;
    say(&chat, "U1", &owl, "someone else's agent", "2").await.fails(403);
    say(&chat, "U1", &bob_id, "a person", "3").await.fails(403);
    say(&chat, "U1", &org.me_id, "themself", "4").await.fails(403);
    say(&chat, "U1", &uuid::Uuid::new_v4().to_string(), "no one", "5").await.fails(403);
    say(&chat, "U2", &fox, "another account", "6").await.fails(403);
    say(&chat, "U1", "fox", "a handle", "7").await.fails(422);
    say(&chat, "U1", &fox, "no key", "").await.fails(422);
    say(&chat, "U1", &fox, "a long key", &"k".repeat(151)).await.fails(422);
    // A link on one bridge is no link on another.
    let (other, _) = bridge(&org, "other").await;
    say(&other, "U1", &fox, "another bridge", "8").await.fails(403);
    assert_eq!(org.log().await.len(), before, "none of it was stored");
}

pub async fn a_message_a_bridge_sends_twice_is_stored_once(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (chat, id) = bridge(&org, "chat").await;
    link(&org.me, &chat, &id, "U1").await;
    let first = say(&chat, "U1", &fox, "once", "m1").await.ok();
    let again = say(&chat, "U1", &fox, "once", "m1").await.ok();
    assert_eq!(again, first);
    let other = say(&chat, "U1", &fox, "twice", "m2").await.ok();
    assert_ne!(other["seq"], first["seq"]);
    // A key is the bridge's own: the person's own key of the same words is another message.
    let own = org.me.post("/v1/messages", json!({"to": [fox], "text": "mine", "idempotency_key": "m1"})).await.ok();
    assert_ne!(own["seq"], first["seq"]);
}

pub async fn a_bridge_reads_only_what_linked_people_and_their_own_agents_say_to_each_other(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let hen = org.agent("hen").await;
    let (bob, bob_id) = org.person("bob").await;
    let (chat, id) = bridge(&org, "chat").await;
    let start = chat.get("/v1/bridge/events").await.ok();
    assert_eq!((&start["events"], start["seq"].as_i64()), (&json!([]), Some(org.log().await.len() as i64)));
    // Said before the link: never read.
    org.say(&fox, "before the link").await;
    link(&org.me, &chat, &id, "U1").await;
    let asked = org.say(&fox, "to my agent").await;
    let task = opened(&asked);
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    org.runner.post(&format!("/v1/tasks/{task}/steps"), json!({"as": fox, "step": {"title": "read"}})).await.ok();
    let reply = org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "text": "from my agent"})).await.ok();
    // To a person, in a group with the agent, and by someone who is not linked: none of it is a bridge's.
    org.say(&bob_id, "to a person").await;
    let group = org.me.post("/v1/conversations", json!({"title": "plan", "members": [fox, bob_id]})).await.ok()["conversation"].clone();
    org.me.post("/v1/messages", json!({"conversation": group, "to": [fox], "text": "in a group"})).await.ok();
    bob.post("/v1/messages", json!({"conversation": group, "text": "bob in the group"})).await.ok();
    let via = say(&chat, "U1", &hen, "through the bridge", "m1").await.ok();

    let (events, seq) = read(&chat, 0).await;
    assert_eq!(seq, org.log().await.len() as i64);
    let kinds: Vec<(&str, &str)> =
        events.iter().map(|e| (e["kind"].as_str().unwrap(), e["body"]["text"].as_str().unwrap_or(""))).collect();
    assert_eq!(
        kinds,
        [("message", "to my agent"), ("task.started", ""), ("message", "from my agent"), ("message", "through the bridge")]
    );
    // Each says which account it is for and which agent it is with, and is otherwise the stored event.
    let got = &events[2];
    assert_eq!((&got["for"], &got["person"]), (&json!("U1"), &json!(org.me_id)));
    assert_eq!(got["agent"], json!({"id": fox, "handle": "fox", "name": "fox"}));
    for field in ["seq", "kind", "conversation", "actor", "task", "body", "at"] {
        assert_eq!(got[field], reply[field], "{field}");
    }
    assert_eq!((&events[3]["agent"]["id"], &events[3]["body"]["via"]), (&json!(hen), &via["body"]["via"]));
    // Another bridge, with no one linked, reads nothing of it.
    let (other, _) = bridge(&org, "other").await;
    assert_eq!(read(&other, 0).await.0, Vec::<Value>::new());
    // Once the link ends, nothing more is read, of before or after.
    org.me.post(&format!("/v1/bridges/{id}/unlink"), json!({})).await.ok();
    org.say(&fox, "after the link").await;
    assert_eq!(read(&chat, 0).await.0, Vec::<Value>::new());
}

pub async fn a_bridge_reads_on_from_where_it_was_a_page_at_a_time(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (chat, id) = bridge(&org, "chat").await;
    link(&org.me, &chat, &id, "U1").await;
    let from = chat.get("/v1/bridge/events").await.ok()["seq"].as_i64().unwrap();
    for i in 0..5 {
        org.say(&fox, &i.to_string()).await;
        // What a bridge does not read still moves the log on.
        org.me.post("/v1/conversations", json!({"title": format!("c{i}"), "members": []})).await.ok();
    }
    let (mut after, mut seen) = (from, Vec::new());
    loop {
        let got = chat.get(&format!("/v1/bridge/events?after={after}&limit=2")).await.ok();
        let page = got["events"].as_array().unwrap().clone();
        assert!(page.len() <= 2);
        after = got["seq"].as_i64().unwrap();
        if page.is_empty() {
            break;
        }
        seen.extend(page);
    }
    assert_eq!(texts(&seen), ["0", "1", "2", "3", "4"]);
    assert_eq!(after, org.log().await.len() as i64, "an empty page reads to the end of the log");
    assert_eq!(read(&chat, after).await, (vec![], after));
}

pub async fn a_read_that_waits_answers_as_soon_as_there_is_something(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (chat, id) = bridge(&org, "chat").await;
    link(&org.me, &chat, &id, "U1").await;
    let from = chat.get("/v1/bridge/events").await.ok()["seq"].as_i64().unwrap();
    // Far longer than the case is given: it passes only if the read is answered by what is said.
    let path = format!("/v1/bridge/events?after={from}&wait=30");
    let (got, _) = tokio::join!(tokio::time::timeout(crate::PATIENCE, chat.get(&path)), async {
        // Not for the bridge: the read goes on waiting through it.
        org.me.post("/v1/conversations", json!({"title": "plan", "members": []})).await.ok();
        org.say(&fox, "now").await
    });
    let got = got.expect("the read was answered when something was said").ok();
    assert_eq!(texts(got["events"].as_array().unwrap()), ["now"]);
    assert_eq!(got["seq"].as_i64(), Some(org.log().await.len() as i64));
}
