//! Who is in a conversation, over time, and what each of them may read: only what was said while they were in it.

use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::testing::{Client, Org, opened};

/// A group `me` makes with these members. Gives its id.
async fn group(org: &Org, members: &[&str]) -> String {
    org.me.post("/v1/conversations", json!({"title": "plan", "members": members})).await.ok()["conversation"].as_str().unwrap().to_owned()
}

async fn say(who: &Client, conversation: &str, text: &str) -> Value {
    who.post("/v1/messages", json!({"conversation": conversation, "text": text})).await.ok()
}

async fn add(org: &Org, conversation: &str, actor: &str) -> Value {
    org.me.post(&format!("/v1/conversations/{conversation}/members"), json!({"actor": actor})).await.ok()
}

async fn remove(org: &Org, conversation: &str, actor: &str) -> Value {
    org.me.delete(&format!("/v1/conversations/{conversation}/members/{actor}")).await.ok()
}

/// What `who` may read of the org's log: each message's text, and each membership change as `+id` or `-id`.
async fn read(who: &Client, query: &str) -> Vec<String> {
    let events = who.get(&format!("/v1/events?limit=1000{query}")).await.ok()["events"].as_array().unwrap().clone();
    events.iter().filter_map(told).collect()
}

fn told(e: &Value) -> Option<String> {
    match e["kind"].as_str()? {
        "message" => Some(e["body"]["text"].as_str()?.to_owned()),
        "member.changed" => Some(e["body"]["added"].as_str().map(|id| format!("+{id}")).unwrap_or_else(|| format!("-{}", e["body"]["removed"].as_str().unwrap()))),
        "delta" => Some(format!("…{}", e["body"]["text"].as_str()?)),
        _ => None,
    }
}

/// The conversation as `who` lists it.
async fn listed(who: &Client, conversation: &str) -> Option<Value> {
    who.get("/v1/conversations").await.ok()["conversations"].as_array().unwrap().iter().find(|c| c["id"] == conversation).cloned()
}

#[tokio::test]
async fn a_conversation_is_read_only_by_those_in_it() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let (bob, _) = org.person("bob").await;
    let (other, _) = org.new_runner("other").await;
    let (mut bobs, mut others, mut mine) = (bob.stream(None).await, other.stream(None).await, org.me.stream(None).await);

    let asked = org.say(&fox, "secret").await;
    let (task, conversation) = (opened(&asked), asked["conversation"].as_str().unwrap());
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    org.runner.post(&format!("/v1/tasks/{task}/deltas"), json!({"as": fox, "text": "typing"})).await.ok();
    // Something everyone is sent, after it all: whatever a stream got before this is all it was sent.
    let owl = org.agent("owl").await;
    let made = |e: &Value| e["kind"] == "actor.changed" && e["body"]["id"] == owl.as_str();

    let mut seen = vec![];
    while let e = mine.next().await && !made(&e) {
        seen.extend(told(&e));
    }
    assert_eq!(seen, ["secret", "…typing"], "whoever is in it gets it all");
    for stream in [&mut bobs, &mut others] {
        let first = stream.until(|e| e["kind"] != "runner.changed").await;
        assert!(made(&first), "someone outside it was sent {first}");
    }
    for outsider in [&bob, &other] {
        assert_eq!(read(outsider, "").await, [] as [&str; 0]);
        assert_eq!(read(outsider, &format!("&conversation={conversation}")).await, [] as [&str; 0], "as if there were no such conversation");
        assert_eq!(outsider.get("/v1/conversations").await.ok()["conversations"], json!([]));
        assert_eq!(outsider.get("/v1/tasks").await.ok()["tasks"], json!([]));
    }
    assert_eq!(org.runner.get("/v1/conversations").await.ok()["conversations"].as_array().unwrap().len(), 1, "a runner reads as the agents it hosts");
    assert_eq!(read(&org.runner, "").await, ["secret"]);
}

#[tokio::test]
async fn someone_added_reads_from_then_on() {
    let org = Org::new().await;
    let (bob, bob_id) = org.person("bob").await;
    let plan = group(&org, &[]).await;
    let mut bobs = bob.stream(None).await;
    say(&org.me, &plan, "before").await;
    assert_eq!(bob.post("/v1/messages", json!({"conversation": plan, "text": "let me in"})).await.fails(403), "the sender is not in that conversation");

    let added = add(&org, &plan, &bob_id).await;
    assert_eq!((&added["kind"], &added["body"], &added["actor"]), (&json!("member.changed"), &json!({"added": bob_id}), &json!(org.me_id)));
    say(&org.me, &plan, "after").await;

    let joined = format!("+{bob_id}");
    assert_eq!(told(&bobs.next().await), Some(joined.clone()), "the first thing they are sent is that they were added");
    assert_eq!(told(&bobs.next().await).as_deref(), Some("after"));
    assert_eq!(read(&bob, "").await, [joined.as_str(), "after"]);
    assert_eq!(read(&bob, &format!("&conversation={plan}&before=9999")).await, [joined.as_str(), "after"], "nor by reading it backwards");
    assert_eq!(read(&org.me, "").await, ["before", joined.as_str(), "after"]);

    let theirs = listed(&bob, &plan).await.unwrap();
    assert_eq!((&theirs["members"], &theirs["unread"]), (&json!([org.me_id, bob_id]), &json!(1)), "what was said before they came is not unread");
    say(&bob, &plan, "thanks").await;
}

#[tokio::test]
async fn someone_removed_reads_up_to_their_removal_and_nothing_after() {
    let org = Org::new().await;
    let (bob, bob_id) = org.person("bob").await;
    let plan = group(&org, &[&bob_id]).await;
    let mut bobs = bob.stream(None).await;
    say(&org.me, &plan, "one").await;
    let removed = remove(&org, &plan, &bob_id).await;
    assert_eq!(removed["body"], json!({"removed": bob_id}));
    say(&org.me, &plan, "two").await;
    let owl = org.agent("owl").await;

    let gone = format!("-{bob_id}");
    let mut seen = vec![];
    while let e = bobs.next().await && e["body"]["id"] != owl.as_str() {
        seen.extend(told(&e));
    }
    assert_eq!(seen, ["one", gone.as_str()], "they are told they were removed, and then nothing");
    assert_eq!(read(&bob, "").await, ["one", gone.as_str()]);
    assert_eq!(read(&bob, &format!("&conversation={plan}")).await, ["one", gone.as_str()]);
    let mut again = bob.stream(Some(0)).await;
    let mut replayed = vec![];
    while let e = again.next().await && e["body"]["id"] != owl.as_str() {
        replayed.extend(told(&e));
    }
    assert_eq!(replayed, ["one", gone.as_str()], "a stream read again from the start is no different");

    let theirs = listed(&bob, &plan).await.unwrap();
    assert_eq!((&theirs["left"], &theirs["members"], &theirs["last_seq"]), (&json!(true), &json!([org.me_id]), &removed["seq"]), "it is listed as they left it");
    assert_eq!(listed(&org.me, &plan).await.unwrap().get("left"), None);
    assert_eq!(bob.post("/v1/messages", json!({"conversation": plan, "text": "hello?"})).await.fails(403), "the sender is not in that conversation");
    assert_eq!(bob.put(&format!("/v1/conversations/{plan}/read"), json!({"seq": 1})).await.fails(404), "no such conversation");
}

#[tokio::test]
async fn coming_back_gives_back_only_the_stays() {
    let org = Org::new().await;
    let (bob, bob_id) = org.person("bob").await;
    let plan = group(&org, &[&bob_id]).await;
    say(&org.me, &plan, "one").await;
    // Anyone in a group can leave it.
    bob.delete(&format!("/v1/conversations/{plan}/members/{bob_id}")).await.ok();
    say(&org.me, &plan, "two").await;
    add(&org, &plan, &bob_id).await;
    say(&org.me, &plan, "three").await;
    let (gone, back) = (format!("-{bob_id}"), format!("+{bob_id}"));
    assert_eq!(read(&bob, "").await, ["one", gone.as_str(), back.as_str(), "three"]);
    let theirs = listed(&bob, &plan).await.unwrap();
    assert_eq!((theirs.get("left"), &theirs["unread"]), (None, &json!(1)), "they are in it now, and only `three` is new to them");
}

#[tokio::test]
async fn a_removed_agent_is_asked_to_stop_and_can_still_answer() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let plan = group(&org, &[&fox]).await;
    let mut runner = org.runner.stream(None).await;
    let task = opened(&org.me.post("/v1/messages", json!({"conversation": plan, "to": [fox], "text": "go"})).await.ok());
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();

    remove(&org, &plan, &fox).await;
    let stop = runner.until(|e| e["kind"] == "task.stop").await;
    assert_eq!((&stop["task"], &stop["actor"]), (&json!(task), &json!(org.me_id)), "its runner hears the turn was asked to stop");
    assert_eq!(org.task(&task).await["stop_seq"], stop["seq"]);
    assert_eq!(org.runner.get(&format!("/v1/tasks?owner={fox}")).await.ok()["tasks"].as_array().unwrap().len(), 1, "and finds it in the agent's inbox");

    assert_eq!(org.me.post("/v1/messages", json!({"conversation": plan, "to": [fox], "text": "still there?"})).await.fails(422), "everyone a message is addressed to must be in the conversation");
    assert_eq!(org.runner.post("/v1/messages", json!({"as": fox, "conversation": plan, "task": task, "text": "one more thing"})).await.fails(403), "the sender is not in that conversation");
    org.runner.post(&format!("/v1/tasks/{task}/steps"), json!({"as": fox, "step": {"type": "thought"}})).await.ok();
    let reply = org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "stopped": true, "text": "as far as I got"})).await.ok();
    assert_eq!(org.task(&task).await["state"], "closed", "it can still close what it owed");
    assert_eq!(runner.reply_to(&task).await["seq"], reply["seq"]);
    assert!(read(&org.me, "").await.contains(&"as far as I got".to_owned()), "and those in the group read the reply");
}

#[tokio::test]
async fn only_someone_in_a_group_changes_who_is_in_it() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let (bob, bob_id) = org.person("bob").await;
    let plan = group(&org, &[]).await;
    let members = format!("/v1/conversations/{plan}/members");
    assert_eq!(bob.post(&members, json!({"actor": bob_id})).await.fails(404), "no such conversation", "someone outside it cannot let themself in");
    assert_eq!(bob.delete(&format!("{members}/{}", org.me_id)).await.fails(404), "no such conversation");
    assert_eq!(org.runner.post(&members, json!({"actor": fox})).await.status, 422, "a person does this, not a runner");
    let before = org.log().await.len();
    org.me.post(&members, json!({"actor": fox})).await.ok();
    assert_eq!(org.me.post(&members, json!({"actor": fox})).await.fails(409), "they are already in that conversation");
    assert_eq!(org.me.delete(&format!("{members}/{bob_id}")).await.fails(404), "they are not in that conversation");
    assert_eq!(org.me.post(&members, json!({"actor": uuid::Uuid::now_v7()})).await.status, 404);
    assert_eq!(org.log().await.len(), before + 1, "a change refused stores nothing");

    let dm = org.say(&fox, "hi").await["conversation"].as_str().unwrap().to_owned();
    let why = org.me.post(&format!("/v1/conversations/{dm}/members"), json!({"actor": bob_id})).await.fails(422);
    assert!(why.starts_with("a direct conversation is its two members"), "{why}");
    assert_eq!(org.me.delete(&format!("/v1/conversations/{dm}/members/{fox}")).await.status, 422);
}

#[tokio::test]
async fn what_is_unread_is_kept_and_only_moves_forward() {
    let org = Org::new().await;
    let (bob, bob_id) = org.person("bob").await;
    let plan = group(&org, &[&bob_id]).await;
    let read_to = format!("/v1/conversations/{plan}/read");
    say(&org.me, &plan, "mine").await;
    let said = [say(&bob, &plan, "a").await, say(&bob, &plan, "b").await, say(&bob, &plan, "c").await];
    let at = |i: usize| said[i]["seq"].as_i64().unwrap();

    let c = listed(&org.me, &plan).await.unwrap();
    assert_eq!((&c["unread"], &c["last_read_seq"], &c["last_seq"], &c["last_at"]), (&json!(3), &json!(0), &said[2]["seq"], &said[2]["at"]), "what I said myself is not unread");
    assert_eq!(org.me.put(&read_to, json!({"seq": at(1)})).await.ok(), json!({"last_read_seq": at(1)}));
    assert_eq!(listed(&org.me, &plan).await.unwrap()["unread"], 1);
    assert_eq!(org.me.put(&read_to, json!({"seq": at(0)})).await.ok(), json!({"last_read_seq": at(1)}), "it never moves back");
    assert_eq!(org.me.put(&read_to, json!({"seq": i64::MAX})).await.ok(), json!({"last_read_seq": at(2)}), "nor past the org's newest event");
    assert_eq!(listed(&org.me, &plan).await.unwrap()["unread"], 0);
    assert_eq!(listed(&bob, &plan).await.unwrap()["unread"], 1, "each member has their own");

    let (eve, _) = org.person("eve").await;
    assert_eq!(eve.put(&read_to, json!({"seq": 1})).await.fails(404), "no such conversation");
}

#[tokio::test]
async fn a_stream_opened_before_a_conversation_was_made_gets_it() {
    let org = Org::new().await;
    let (bob, bob_id) = org.person("bob").await;
    let (eve, _) = org.person("eve").await;
    let (mut bobs, mut eves) = (bob.stream(None).await, eve.stream(None).await);
    let plan = group(&org, &[&bob_id]).await;
    say(&org.me, &plan, "welcome").await;
    assert_eq!(told(&bobs.next().await).as_deref(), Some("welcome"), "making a conversation is not an event, so its first message is how they hear");
    add(&org, &plan, &org.person("zed").await.1).await;
    assert_eq!(bobs.next().await["kind"], "actor.changed");
    assert_eq!(bobs.next().await["kind"], "member.changed", "everyone in it hears who came");
    for _ in 0..3 {
        say(&org.me, &plan, "more").await;
    }
    // eve is sent zed being made and nothing of the group, however much is said in it.
    assert_eq!(eves.next().await["kind"], "actor.changed");
    assert_eq!(eves.within(Duration::from_millis(300)).await, None);
}

#[tokio::test]
async fn what_fits_nowhere_is_refused_with_a_reason() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    for title in ["", "   ", &"x".repeat(101)] {
        assert_eq!(org.me.post("/v1/conversations", json!({"title": title, "members": []})).await.fails(422), "a title is 1 to 100 characters, and not only spaces");
    }
    assert_eq!(org.agent_with(json!({"handle": "owl", "name": " "})).await.fails(422), "a name is 1 to 100 characters, and not only spaces");
    assert_eq!(org.me.post(&format!("/v1/agents/{fox}"), json!({"name": ""})).await.status, 422);
    assert_eq!(org.agent_with(json!({"handle": "owl", "instructions": "x".repeat(262_145)})).await.status, 422);
    assert_eq!(org.runner.post(&format!("/v1/tasks/{task}/steps"), json!({"as": fox, "step": "thinking"})).await.fails(422), "a step is a JSON object");
    assert_eq!(org.me.post("/v1/messages", json!({"to": [fox], "text": "x", "idempotency_key": "k".repeat(201)})).await.fails(422), "an idempotency key is 1 to 200 bytes");
    assert_eq!(org.me.post("/v1/messages", json!({"to": [fox], "text": "x", "responsibility_key": ""})).await.fails(422), "a responsibility key is 1 to 200 bytes");
}
