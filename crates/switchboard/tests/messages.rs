//! Posting messages: which conversation, which tasks open, and what is refused.

use std::collections::BTreeSet;

use pretty_assertions::assert_eq;
use serde_json::json;
use switchboard::testing::{Org, opened};

#[tokio::test]
async fn a_message_to_an_agent_opens_a_task_on_it_in_the_direct_conversation() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let sent = org.say(&fox, "hi").await;
    let task = org.task(&opened(&sent)).await;
    assert_eq!((&task["owner"], &task["waiter"], task["state"].as_str()), (&json!(fox), &json!(org.me_id), Some("open")));
    assert_eq!(task["conversation"], sent["conversation"]);
    assert_eq!(org.say(&fox, "again").await["conversation"], sent["conversation"], "the same pair always finds the same conversation");
}

#[tokio::test]
async fn an_agent_named_twice_is_addressed_once() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let sent = org.me.post("/v1/messages", json!({"to": [fox, fox], "text": "hi"})).await.ok();
    assert_eq!((&sent["body"]["to"], sent["body"]["opens"].as_array().map(Vec::len)), (&json!([fox]), Some(1)));
}

#[tokio::test]
async fn a_message_to_a_person_opens_no_task() {
    let org = Org::new().await;
    let (_, bob) = org.person("bob").await;
    assert_eq!(org.say(&bob, "hi").await["body"].get("opens"), None);
}

#[tokio::test]
async fn an_agent_that_names_itself_opens_no_task_on_itself() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    let conversation = org.task(&task).await["conversation"].clone();
    let sent = org.runner.post("/v1/messages", json!({"as": fox, "conversation": conversation, "to": [fox, org.me_id], "text": "note to self"})).await.ok();
    assert_eq!(sent["body"].get("opens"), None);
}

#[tokio::test]
async fn a_message_to_several_needs_a_conversation() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let why = org.me.post("/v1/messages", json!({"to": [fox, owl], "text": "hi both"})).await.fails(422);
    assert!(why.contains("say which conversation"), "{why}");
}

#[tokio::test]
async fn a_group_conversation_opens_a_task_for_each_agent_addressed() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let conversation = org.me.post("/v1/conversations", json!({"title": "plan", "members": [fox, owl]})).await.ok()["conversation"].clone();
    let sent = org.me.post("/v1/messages", json!({"conversation": conversation, "to": [fox, owl], "text": "hi both"})).await.ok();
    let owners: BTreeSet<&str> = sent["body"]["opens"].as_array().unwrap().iter().map(|o| o["owner"].as_str().unwrap()).collect();
    assert_eq!(owners, BTreeSet::from([fox.as_str(), owl.as_str()]));
}

#[tokio::test]
async fn only_a_conversations_members_post_in_it() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let (bob, _) = org.person("bob").await;
    let conversation = org.me.post("/v1/conversations", json!({"title": "private", "members": [fox]})).await.ok()["conversation"].clone();
    assert_eq!(bob.post("/v1/messages", json!({"conversation": conversation, "text": "let me in"})).await.fails(403), "the sender is not in that conversation");
}

#[tokio::test]
async fn everyone_addressed_must_be_in_the_conversation() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let conversation = org.me.post("/v1/conversations", json!({"title": "fox only", "members": [fox]})).await.ok()["conversation"].clone();
    let why = org.me.post("/v1/messages", json!({"conversation": conversation, "to": [owl], "text": "hi"})).await.fails(422);
    assert_eq!(why, "everyone a message is addressed to must be in the conversation");
    assert_eq!(org.log().await.iter().filter(|e| e["kind"] == "message").count(), 0, "nothing was stored");
}

/// A sender that lost the answer to a post can send it again with the same client id and be given the first answer.
#[tokio::test]
async fn a_retried_post_is_stored_once() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let post = json!({"to": [fox], "text": "once", "idempotency_key": "c-1"});
    let (first, again) = (org.me.post("/v1/messages", post.clone()).await.ok(), org.me.post("/v1/messages", post).await.ok());
    assert_eq!(first, again);
    assert_eq!(org.log().await.iter().filter(|e| e["kind"] == "message").count(), 1);
}

#[tokio::test]
async fn an_idempotency_key_is_the_senders_own() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let (bob, _) = org.person("bob").await;
    let mine = org.me.post("/v1/messages", json!({"to": [fox], "text": "mine", "idempotency_key": "c-1"})).await.ok();
    let bobs = bob.post("/v1/messages", json!({"to": [fox], "text": "bob's", "idempotency_key": "c-1"})).await.ok();
    assert_ne!(mine["seq"], bobs["seq"]);
}

/// Posts that race are each given a seq, with none skipped and none twice.
#[tokio::test]
async fn racing_posts_get_every_seq_once() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let start = org.log().await.len() as i64;
    let posts = (0..40).map(|i| org.me.post("/v1/messages", json!({"to": [fox], "text": format!("{i}")})));
    let seqs: BTreeSet<i64> = futures_util::future::join_all(posts).await.into_iter().map(|r| r.ok()["seq"].as_i64().unwrap()).collect();
    assert_eq!(seqs, (start + 1..=start + 40).collect());
}

/// A retried reply finds its task already closed, by its own first try. It is given that first answer, not a 409.
#[tokio::test]
async fn a_retried_reply_is_given_its_first_answer() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    let reply = json!({"as": fox, "closes": task, "text": "hello", "idempotency_key": "r-1"});
    let (first, again) = (org.runner.post("/v1/messages", reply.clone()).await.ok(), org.runner.post("/v1/messages", reply).await.ok());
    assert_eq!(first, again);
    let other = org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "text": "hello again", "idempotency_key": "r-2"})).await;
    assert_eq!(other.fails(409), "the task is already closed", "a different post is still refused");
}

/// The admin says whether the org is out of credits. Gives what it answered.
async fn credits(org: &Org, out: bool) -> serde_json::Value {
    org.server.admin().post(&format!("/v1/admin/orgs/{}/credits", org.id), json!({"out": out})).await.ok()
}

/// Asking an agent anything spends credits, so an org with none is refused at the post, and nothing is stored.
#[tokio::test]
async fn an_org_out_of_credits_cannot_ask_an_agent_anything() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let (_, sam) = org.person("sam").await;
    let asked = org.ask(&fox, "before").await;
    let since = credits(&org, true).await["out_of_credits_since"].clone();
    assert!(since.is_string());
    assert_eq!(credits(&org, true).await["out_of_credits_since"], since, "saying it again keeps when it began");
    let before = org.log().await.len();
    let refused = org.me.post("/v1/messages", json!({"to": [fox], "text": "hello"})).await.fails(402);
    assert_eq!((refused.as_str(), org.log().await.len()), ("this org is out of credits, so no agent can be asked anything until it has more", before));
    org.say(&sam, "people can still talk").await;
    let reply = org.runner.post("/v1/messages", json!({"as": fox, "closes": asked, "text": "done"})).await.ok();
    assert_eq!(reply["body"]["closes"], json!(asked), "a reply owed is still taken: it asks no one");
    credits(&org, false).await;
    org.ask(&fox, "after").await;
}

/// The runner's replies address no one, so this is a reply only another client could send.
#[tokio::test]
async fn a_reply_that_asks_another_agent_is_refused_when_out_of_credits() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let asked = org.ask(&fox, "ask owl").await;
    credits(&org, true).await;
    org.runner.post("/v1/messages", json!({"as": fox, "closes": asked, "to": [owl], "text": "@owl?"})).await.fails(402);
    assert_eq!(org.task(&asked).await["state"], "open", "the task is still owed");
}

#[tokio::test]
async fn credits_are_set_on_an_org_that_exists() {
    let org = Org::new().await;
    let nobody = uuid::Uuid::now_v7();
    let refused = org.server.admin().post(&format!("/v1/admin/orgs/{nobody}/credits"), json!({"out": true})).await.fails(404);
    assert_eq!(refused, format!("no org has the id {nobody}"));
    org.me.post(&format!("/v1/admin/orgs/{}/credits", org.id), json!({"out": true})).await.fails(401);
}
