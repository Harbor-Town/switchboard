//! More than one instance on one database, as behind a load balancer: what one hears, the others hear too. The
//! conformance suite sees one URL, so this is this server's own to test.

use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::testing::{Client, Org, PATIENCE};

fn token_id(me: &Value) -> String {
    me["token"]["id"].as_str().unwrap().to_owned()
}

/// Retry until the answer has this status, for what another instance hears a moment later.
async fn until_status(c: &Client, path: &str, status: u16) -> String {
    tokio::time::timeout(PATIENCE, async {
        loop {
            let r = c.get(path).await;
            if r.status == status {
                return r.fails(status);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the answer changed")
}

/// Two instances behind a balancer: an agent made on one is known at once on the other, and so is a rename.
#[tokio::test]
async fn another_instance_knows_a_new_or_renamed_agent() {
    let org = Org::new().await;
    let other = Client::new(&org.server.another().await, &org.me.token);
    other.get("/v1/directory").await.ok();
    let fox = org.agent("fox").await;
    other.post("/v1/messages", json!({"to": [fox], "text": "hi"})).await.ok();
    org.me.post(&format!("/v1/agents/{fox}"), json!({"handle": "otter"})).await.ok();
    let seen = tokio::time::timeout(PATIENCE, async {
        loop {
            let dir = other.get("/v1/directory").await.ok();
            if dir["actors"].as_array().unwrap().iter().any(|a| a["handle"] == "otter") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    seen.await.expect("the other instance heard of the rename");
}

/// A post made on one instance reaches a stream open on another.
#[tokio::test]
async fn a_stream_on_another_instance_gets_the_post() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut s = Client::new(&org.server.another().await, &org.me.token).stream(None).await;
    let sent = org.say(&fox, "across").await;
    assert_eq!(s.next().await, sent);
    assert_eq!(s.within(Duration::from_millis(200)).await, None, "and only once");
}

/// Another instance trusted the token a moment ago. It hears of the revoke and refuses it from then on.
#[tokio::test]
async fn a_token_revoked_on_one_instance_is_refused_on_another() {
    let org = Org::new().await;
    let other = Client::new(&org.server.another().await, &org.me.token);
    let id = token_id(&other.get("/v1/me").await.ok());
    org.me.post(&format!("/v1/tokens/{id}/revoke"), json!({})).await.ok();
    assert!(until_status(&other, "/v1/me", 401).await.starts_with("this token was revoked at"));
}

#[tokio::test]
async fn a_stream_closes_when_its_token_is_revoked_on_any_instance() {
    let org = Org::new().await;
    let made = org.me.post("/v1/tokens", json!({})).await.ok();
    let mut s = Client::new(&org.server.another().await, made["token"].as_str().unwrap()).stream(None).await;
    let mut untouched = org.me.stream(None).await;
    org.me.post(&format!("/v1/tokens/{}/revoke", made["id"].as_str().unwrap()), json!({})).await.ok();
    let (code, why) = s.closed().await;
    assert_eq!(code, 4001);
    assert!(why.starts_with("this token was revoked at"), "{why}");
    let fox = org.agent("fox").await;
    assert_eq!(
        untouched.until(|e| e["kind"] == "actor.changed").await["body"]["id"],
        fox,
        "a stream on another token stays open"
    );
}
