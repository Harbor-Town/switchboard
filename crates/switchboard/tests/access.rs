//! What this server says when it refuses a caller, and what it stores. Who may call is checked by the conformance
//! suite, in crates/conformance/src/cases/access.rs.

use pretty_assertions::assert_eq;
use rstest::rstest;
use serde_json::json;
use switchboard::testing::Org;

#[tokio::test]
async fn a_request_without_a_token_is_told_how_to_send_one() {
    let org = Org::new().await;
    let r = reqwest::get(format!("{}/v1/me", org.url())).await.unwrap();
    assert_eq!(r.status(), 401);
    assert!(r.text().await.unwrap().contains("Authorization: Bearer"));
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
    let stored = switchboard::db::token_by_hash(&pool, &switchboard::hash_token(&org.me.token))
        .await
        .unwrap()
        .expect("the hash is stored");
    assert_eq!(stored.holder(), Some(switchboard::Who::Person(org.me_id.parse().unwrap())));
    assert!(
        switchboard::db::token_by_hash(&pool, org.me.token.as_bytes()).await.unwrap().is_none(),
        "the token itself is not"
    );
}
