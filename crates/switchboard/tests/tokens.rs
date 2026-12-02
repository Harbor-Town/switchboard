//! Tokens on this server: expiry, set straight in the database, and what a refusal says. And an org admin revoking
//! others' tokens, from Accounts. The rest of the token routes are checked by the conformance suite.

use diesel_async::RunQueryDsl;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::testing::Org;

fn token_id(me: &Value) -> String {
    me["token"]["id"].as_str().unwrap().to_owned()
}

/// Set when the token with this secret expires, straight in the test's database. A token is made before it expires,
/// which the schema checks, so one that expired in the past was also made before then.
async fn expire(org: &Org, token: &str, sql_time: &str) {
    let mut c = org.server.pool().get().await.unwrap();
    diesel::sql_query(format!("UPDATE token SET expires_at = {sql_time}, created_at = least(created_at, {sql_time} - interval '1 day') WHERE hash = $1"))
        .bind::<diesel::sql_types::Bytea, _>(switchboard::hash_token(token).to_vec())
        .execute(&mut c)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_holder_cannot_see_or_revoke_anyone_elses_token() {
    let org = Org::new().await;
    // Someone the server's admin makes is an admin of the org, who may revoke any of its tokens. bob is to be a member.
    let (bob, bob_id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    let mine = token_id(&org.me.get("/v1/me").await.ok());
    let runners = token_id(&org.runner.get("/v1/me").await.ok());
    assert!(
        bob.post(&format!("/v1/tokens/{mine}/revoke"), json!({})).await.fails(404).starts_with("you have no token")
    );
    assert!(
        bob.post(&format!("/v1/tokens/{runners}/revoke"), json!({})).await.fails(404).starts_with("you have no token"),
        "nor a runner's"
    );
    assert!(
        org.runner
            .post(&format!("/v1/tokens/{mine}/revoke"), json!({}))
            .await
            .fails(404)
            .starts_with("you have no token"),
        "nor a runner a person's"
    );
    assert_eq!(bob.get("/v1/tokens").await.ok()["tokens"].as_array().unwrap().len(), 1);
    org.me.get("/v1/me").await.ok();
}

#[tokio::test]
async fn an_expired_token_is_refused_with_when() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    expire(&org, &bob.token, "now() - interval '1 second'").await;
    let why = bob.get("/v1/me").await.fails(401);
    assert!(why.starts_with("this token expired at") && why.ends_with("ask for a new one"), "{why}");
    assert_eq!(bob.get("/v1/tokens").await.status, 401, "an expired token cannot make its own replacement");
}

#[tokio::test]
async fn a_stream_closes_when_its_token_expires() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    expire(&org, &bob.token, "now() + interval '1 second'").await;
    let mut s = bob.stream(None).await;
    assert_eq!(s.closed().await, (4001, "this token expired; ask for a new one".into()));
}
