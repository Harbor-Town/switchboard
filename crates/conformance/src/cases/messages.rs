//! Messages and tasks, and Pausing asks: which conversation a post goes to, which tasks open, and what is refused.

use std::collections::BTreeSet;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use crate::{Org, Target, opened};

pub async fn a_message_to_an_agent_opens_a_task_on_it_in_the_direct_conversation(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let sent = org.say(&fox, "hi").await;
    let task = org.task(&opened(&sent)).await;
    assert_eq!((&task["assignee"], &task["waiter"], task["state"].as_str()), (&json!(fox), &json!(org.me_id), Some("open")));
    assert_eq!(task["conversation"], sent["conversation"]);
    assert_eq!(org.say(&fox, "again").await["conversation"], sent["conversation"], "the same pair always finds the same conversation");
}

pub async fn an_agent_named_twice_is_addressed_once(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let sent = org.me.post("/v1/messages", json!({"to": [fox, fox], "text": "hi"})).await.ok();
    assert_eq!((&sent["body"]["to"], sent["body"]["opens"].as_array().map(Vec::len)), (&json!([fox]), Some(1)));
}

pub async fn a_message_to_a_person_opens_no_task(t: Target) {
    let org = Org::new(&t).await;
    let (_, bob) = org.person("bob").await;
    assert_eq!(org.say(&bob, "hi").await["body"].get("opens"), None);
}

pub async fn an_agent_that_names_itself_opens_no_task_on_itself(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    let conversation = org.task(&task).await["conversation"].clone();
    let sent = org.runner.post("/v1/messages", json!({"as": fox, "conversation": conversation, "to": [fox, org.me_id], "text": "note to self"})).await.ok();
    assert_eq!(sent["body"].get("opens"), None);
}

pub async fn a_message_to_several_needs_a_conversation(t: Target) {
    let org = Org::new(&t).await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    org.me.post("/v1/messages", json!({"to": [fox, owl], "text": "hi both"})).await.fails(422);
}

pub async fn a_group_conversation_opens_a_task_for_each_agent_addressed(t: Target) {
    let org = Org::new(&t).await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let conversation = org.me.post("/v1/conversations", json!({"title": "plan", "members": [fox, owl]})).await.ok()["conversation"].clone();
    let sent = org.me.post("/v1/messages", json!({"conversation": conversation, "to": [fox, owl], "text": "hi both"})).await.ok();
    let assignees: BTreeSet<&str> = sent["body"]["opens"].as_array().unwrap().iter().map(|o| o["assignee"].as_str().unwrap()).collect();
    assert_eq!(assignees, BTreeSet::from([fox.as_str(), owl.as_str()]));
}

pub async fn only_a_conversations_members_post_in_it(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (bob, _) = org.person("bob").await;
    let conversation = org.me.post("/v1/conversations", json!({"title": "private", "members": [fox]})).await.ok()["conversation"].clone();
    bob.post("/v1/messages", json!({"conversation": conversation, "text": "let me in"})).await.fails(403);
}

pub async fn everyone_addressed_must_be_in_the_conversation(t: Target) {
    let org = Org::new(&t).await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let conversation = org.me.post("/v1/conversations", json!({"title": "fox-only", "members": [fox]})).await.ok()["conversation"].clone();
    org.me.post("/v1/messages", json!({"conversation": conversation, "to": [owl], "text": "hi"})).await.fails(422);
    assert_eq!(org.log().await.iter().filter(|e| e["kind"] == "message").count(), 0, "nothing was stored");
}

/// A sender that lost the answer to a post can send it again with the same key and be given the first answer.
pub async fn a_retried_post_is_stored_once(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let post = json!({"to": [fox], "text": "once", "idempotency_key": "c-1"});
    let (first, again) = (org.me.post("/v1/messages", post.clone()).await.ok(), org.me.post("/v1/messages", post).await.ok());
    assert_eq!(first, again);
    assert_eq!(org.log().await.iter().filter(|e| e["kind"] == "message").count(), 1);
}

pub async fn an_idempotency_key_is_the_senders_own(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (bob, _) = org.person("bob").await;
    let mine = org.me.post("/v1/messages", json!({"to": [fox], "text": "mine", "idempotency_key": "c-1"})).await.ok();
    let bobs = bob.post("/v1/messages", json!({"to": [org.me_id], "text": "bob's", "idempotency_key": "c-1"})).await.ok();
    assert_ne!(mine["seq"], bobs["seq"]);
}

/// Posts that race are each given a seq, with none skipped and none twice.
pub async fn racing_posts_get_every_seq_once(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let start = org.log().await.len() as i64;
    let posts = (0..40).map(|i| org.me.post("/v1/messages", json!({"to": [fox], "text": format!("{i}")})));
    let seqs: BTreeSet<i64> = futures_util::future::join_all(posts).await.into_iter().map(|r| r.ok()["seq"].as_i64().unwrap()).collect();
    assert_eq!(seqs, (start + 1..=start + 40).collect());
}

/// A retried reply finds its task already closed, by its own first try. It is given that first answer, not a 409.
pub async fn a_retried_reply_is_given_its_first_answer(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    let reply = json!({"as": fox, "closes": task, "text": "hello", "idempotency_key": "r-1"});
    let (first, again) = (org.runner.post("/v1/messages", reply.clone()).await.ok(), org.runner.post("/v1/messages", reply).await.ok());
    assert_eq!(first, again);
    org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "text": "hello again", "idempotency_key": "r-2"})).await.fails(409);
}

/// The admin pauses asking agents in the org, or resumes. Gives what it answered.
async fn asks(org: &Org, body: Value) -> Value {
    org.admin().post(&format!("/v1/admin/orgs/{}/asks", org.id), body).await.ok()
}

/// While asks are paused, a post that would open a task is refused at the post, and nothing is stored.
pub async fn an_org_with_asks_paused_cannot_ask_an_agent_anything(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (_, sam) = org.person("sam").await;
    let asked = org.ask(&fox, "before").await;
    let paused = asks(&org, json!({"paused": true})).await;
    assert!(paused["asks_paused_since"].is_string());
    assert_eq!(paused["asks_paused_reason"], json!(null));
    let again = asks(&org, json!({"paused": true, "reason": "back on Monday"})).await;
    assert_eq!(again["asks_paused_since"], paused["asks_paused_since"], "pausing again keeps when it began");
    assert_eq!(again["asks_paused_reason"], "back on Monday", "and takes the new reason");
    let before = org.log().await.len();
    let why = org.me.post("/v1/messages", json!({"to": [fox], "text": "hello"})).await.fails(423);
    assert!(why.contains("back on Monday"), "the refusal carries the reason: {why}");
    assert_eq!(org.log().await.len(), before, "nothing was stored");
    org.say(&sam, "people can still talk").await;
    let reply = org.runner.post("/v1/messages", json!({"as": fox, "closes": asked, "text": "done"})).await.ok();
    assert_eq!(reply["body"]["closes"], json!(asked), "a reply owed is still taken: it asks no one");
    let resumed = asks(&org, json!({"paused": false})).await;
    assert_eq!((&resumed["asks_paused_since"], &resumed["asks_paused_reason"]), (&json!(null), &json!(null)));
    org.ask(&fox, "after").await;
}

/// The runner's replies address no one, so this is a reply only another client could send.
pub async fn a_reply_that_asks_another_agent_is_refused_while_asks_are_paused(t: Target) {
    let org = Org::new(&t).await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let asked = org.ask(&fox, "ask owl").await;
    asks(&org, json!({"paused": true})).await;
    org.runner.post("/v1/messages", json!({"as": fox, "closes": asked, "to": [owl], "text": "@owl?"})).await.fails(423);
    assert_eq!(org.task(&asked).await["state"], "open", "the task is still owed");
}

pub async fn asks_are_paused_on_an_org_that_exists_by_the_admin_only(t: Target) {
    let org = Org::new(&t).await;
    let nobody = uuid::Uuid::new_v4();
    org.admin().post(&format!("/v1/admin/orgs/{nobody}/asks"), json!({"paused": true})).await.fails(404);
    org.me.post(&format!("/v1/admin/orgs/{}/asks", org.id), json!({"paused": true})).await.fails(401);
    org.admin().post(&format!("/v1/admin/orgs/{}/asks", org.id), json!({"paused": false, "reason": "why"})).await.fails(422);
    org.admin().post(&format!("/v1/admin/orgs/{}/asks", org.id), json!({"paused": true, "reason": "x".repeat(501)})).await.fails(422);
}
