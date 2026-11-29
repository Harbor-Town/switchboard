//! Who may call, and what a caller in one org can see of another.

use pretty_assertions::assert_eq;
use rstest::rstest;
use serde_json::json;
use switchboard::testing::{Client, Org};

#[tokio::test]
async fn a_request_without_a_token_is_told_how_to_send_one() {
    let org = Org::new().await;
    let r = reqwest::get(format!("{}/v1/me", org.url())).await.unwrap();
    assert_eq!(r.status(), 401);
    assert!(r.text().await.unwrap().contains("Authorization: Bearer"));
}

#[tokio::test]
async fn an_unknown_token_is_refused() {
    let org = Org::new().await;
    assert_eq!(Client::new(org.url(), "harbor_not_a_real_one").get("/v1/me").await.fails(401), "unknown token");
}

#[tokio::test]
async fn the_admin_routes_need_the_admin_token() {
    let org = Org::new().await;
    assert_eq!(org.me.post("/v1/admin/orgs", json!({"slug": "mine", "name": "Mine"})).await.fails(401), "admin token needed");
}

#[tokio::test]
async fn me_says_who_the_token_is_for() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let me = org.me.get("/v1/me").await.ok();
    assert_eq!((me["org"].as_str(), me["person"]["handle"].as_str()), (Some(org.id.as_str()), Some("me")));
    let runner = org.runner.get("/v1/me").await.ok();
    assert_eq!(runner["runner"], org.runner_id);
    assert_eq!(runner["agents"][0]["id"], fox, "a runner is told the agents it hosts");
}

/// Ids from another org are not found, whichever route they are given to: an org cannot learn what another holds.
#[tokio::test]
async fn another_orgs_ids_are_not_found() {
    let org = Org::new().await;
    let other = org.server.org("globex").await;
    let theirs = other.agent("fox").await;
    let task = other.ask(&theirs, "hi").await;

    assert!(org.me.post("/v1/messages", json!({"to": [theirs], "text": "hi"})).await.fails(404).contains("no one here"));
    org.me.get(&format!("/v1/tasks/{task}")).await.fails(404);
    org.me.post(&format!("/v1/tasks/{task}/stop"), json!({})).await.fails(404);
    org.me.get(&format!("/v1/tasks?owner={theirs}")).await.fails(404);
    org.runner.get(&format!("/v1/agents/{theirs}/startup")).await.fails(404);
    let made = org.me.post("/v1/agents", json!({"handle": "spy", "name": "Spy", "runner": other.runner_id})).await;
    assert!(made.fails(404).contains("no runner here"));
    assert_eq!(org.me.get("/v1/directory").await.ok()["actors"].as_array().unwrap().len(), 1, "only me");
}

#[rstest]
#[case::handle("fox")]
#[case::empty("")]
#[tokio::test]
async fn a_name_where_an_id_belongs_is_refused_with_where_to_find_ids(#[case] given: &str) {
    let org = Org::new().await;
    org.agent("fox").await;
    let why = org.me.post("/v1/messages", json!({"to": [given], "text": "hi"})).await.fails(422);
    assert!(why.contains("GET /v1/directory"), "{why}");
}

/// The database keeps only a hash: a copy of it does not sign anyone in.
#[tokio::test]
async fn only_a_tokens_hash_is_stored() {
    let org = Org::new().await;
    let pool = org.server.pool();
    let stored = switchboard::db::token_by_hash(&pool, &switchboard::hash_token(&org.me.token)).await.unwrap().expect("the hash is stored");
    assert_eq!(stored.holder(), Some(switchboard::Who::Person(org.me_id.parse().unwrap())));
    assert!(switchboard::db::token_by_hash(&pool, org.me.token.as_bytes()).await.unwrap().is_none(), "the token itself is not");
}
