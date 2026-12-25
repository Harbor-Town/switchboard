//! Bridges, where the conformance suite cannot reach: what a member who is not an admin may do, and what removing a
//! person does to their link. The rest is in the conformance cases (`bridges::`).

use pretty_assertions::assert_eq;
use serde_json::json;
use switchboard::testing::{Client, Org};

/// A bridge that `me`, an admin, made: signed in, and its id.
async fn bridge(org: &Org) -> (Client, String) {
    let made = org.me.post("/v1/bridges", json!({"name": "chat"})).await.ok();
    (Client::new(org.url(), made["token"].as_str().unwrap()), made["id"].as_str().unwrap().to_owned())
}

async fn link(who: &Client, bridge: &Client, id: &str, outside: &str) {
    let code = who.post(&format!("/v1/bridges/{id}/links"), json!({})).await.ok()["code"].clone();
    bridge.post("/v1/bridge/links", json!({"code": code, "outside": outside})).await.ok();
}

#[tokio::test]
async fn a_member_links_to_a_bridge_but_only_an_admin_makes_or_removes_one() {
    let org = Org::new().await;
    let (bob, bob_id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    let (chat, id) = bridge(&org).await;
    bob.post("/v1/bridges", json!({"name": "bobs"})).await.fails(403);
    bob.post(&format!("/v1/bridges/{id}/remove"), json!({})).await.fails(403);
    assert_eq!(bob.get("/v1/bridges").await.ok()["bridges"][0]["id"], json!(id));
    link(&bob, &chat, &id, "U1").await;
    assert_eq!(chat.get("/v1/bridge/agents?for=U1").await.ok()["person"]["id"], json!(bob_id));
}

#[tokio::test]
async fn removing_a_person_ends_their_link_and_the_code_they_have_waiting() {
    let org = Org::new().await;
    let (bob, bob_id) = org.person("bob").await;
    let (ann, ann_id) = org.person("ann").await;
    let (chat, id) = bridge(&org).await;
    link(&bob, &chat, &id, "U1").await;
    let code = ann.post(&format!("/v1/bridges/{id}/links"), json!({})).await.ok()["code"].clone();
    org.me.post(&format!("/v1/people/{bob_id}/remove"), json!({})).await.ok();
    org.me.post(&format!("/v1/people/{ann_id}/remove"), json!({})).await.ok();
    chat.get("/v1/bridge/agents?for=U1").await.fails(404);
    chat.post("/v1/bridge/links", json!({"code": code, "outside": "U2"})).await.fails(404);
}

#[tokio::test]
async fn an_org_has_only_so_many_bridges() {
    let org = Org::new().await;
    for i in 0..10 {
        org.me.post("/v1/bridges", json!({"name": format!("b{i}")})).await.ok();
    }
    org.me.post("/v1/bridges", json!({"name": "one more"})).await.fails(409);
    let first = org.me.get("/v1/bridges").await.ok()["bridges"][0]["id"].as_str().unwrap().to_owned();
    org.me.post(&format!("/v1/bridges/{first}/remove"), json!({})).await.ok();
    org.me.post("/v1/bridges", json!({"name": "one more"})).await.ok();
}
