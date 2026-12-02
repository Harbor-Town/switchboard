//! Transport, and Ids and handles: who may call, what a caller in one org can see of another, and what names a thing.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use crate::{Client, Org, Target};

pub async fn a_request_without_a_token_is_refused(t: Target) {
    let r = reqwest::get(format!("{}/v1/me", t.url)).await.unwrap();
    assert_eq!(r.status(), 401);
    let body: Value = r.json().await.expect("an error is JSON");
    assert!(body["error"].is_string(), "an error is {{\"error\": \"<text>\"}}, got {body}");
}

pub async fn a_server_says_which_protocol_it_speaks_to_anyone(t: Target) {
    let r = reqwest::get(format!("{}/v1/version", t.url)).await.unwrap();
    assert_eq!(r.status(), 200, "no token is needed");
    let said: Value = r.json().await.unwrap();
    assert_eq!(said["protocol"], 1, "this suite checks version 1: {said}");
    assert!(said["version"].as_str().is_some_and(|v| !v.is_empty()), "a build has a version to show: {said}");
    let org = Org::new(&t).await;
    assert_eq!(org.me.stream(None).await.protocol, 1, "hello says the same");
}

pub async fn an_unknown_token_is_refused(t: Target) {
    let org = Org::new(&t).await;
    org.client("harbor_not_a_real_one").get("/v1/me").await.fails(401);
    org.client(&format!("harbor_{}", "0".repeat(64))).get("/v1/me").await.fails(401);
    org.client(&format!("harbor_p_{}", "0".repeat(64))).get("/v1/me").await.fails(401);
}

pub async fn the_admin_routes_need_the_admin_token(t: Target) {
    let org = Org::new(&t).await;
    org.me.post("/v1/admin/orgs", json!({"slug": "mine", "name": "Mine"})).await.fails(401);
    org.me.get(&format!("/v1/admin/orgs/{}/tokens", org.id)).await.fails(401);
}

pub async fn me_says_who_the_token_is_for(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let me = org.me.get("/v1/me").await.ok();
    assert_eq!((me["org"].as_str(), me["person"]["handle"].as_str()), (Some(org.id.as_str()), Some("me")));
    let runner = org.runner.get("/v1/me").await.ok();
    assert_eq!(runner["runner"], org.runner_id);
    assert_eq!(runner["agents"][0]["id"], fox, "a runner is told the agents it hosts");
}

/// Ids from another org are not found, whichever route they are given to: an org cannot learn what another holds.
pub async fn another_orgs_ids_are_not_found(t: Target) {
    let org = Org::new(&t).await;
    let other = Org::new(&t).await;
    let theirs = other.agent("fox").await;
    let task = other.ask(&theirs, "hi").await;

    org.me.post("/v1/messages", json!({"to": [theirs], "text": "hi"})).await.fails(404);
    org.me.get(&format!("/v1/tasks/{task}")).await.fails(404);
    org.me.post(&format!("/v1/tasks/{task}/stop"), json!({})).await.fails(404);
    org.me.get(&format!("/v1/tasks?assignee={theirs}")).await.fails(404);
    org.runner.get(&format!("/v1/agents/{theirs}/startup")).await.fails(404);
    org.me.post("/v1/agents", json!({"handle": "spy", "name": "Spy", "runner": other.runner_id})).await.fails(404);
    assert_eq!(org.me.get("/v1/directory").await.ok()["actors"].as_array().unwrap().len(), 1, "only me");
}

/// A request names things by id. A handle, or nothing, where an id belongs is a 422.
pub async fn a_name_where_an_id_belongs_is_refused(t: Target) {
    let org = Org::new(&t).await;
    org.agent("fox").await;
    for given in ["fox", ""] {
        let r = org.me.post("/v1/messages", json!({"to": [given], "text": "hi"})).await;
        assert_eq!(r.status, 422, "{given:?} is not an id: {}", r.body);
    }
}

pub async fn an_org_slug_is_one_dns_label(t: Target) {
    let admin: Client = t.admin();
    for slug in ["", "Acme", "acme_inc", "acme.inc", "-acme", "acme-", &"a".repeat(64)] {
        let r = admin.post("/v1/admin/orgs", json!({"slug": slug, "name": "Acme"})).await;
        assert_eq!(r.status, 422, "{slug:?} is not one DNS label: {}", r.body);
    }
    let longest = format!("c{}", &uuid::Uuid::new_v4().simple().to_string().repeat(2)[..62]);
    admin.post("/v1/admin/orgs", json!({"slug": longest, "name": "Acme"})).await.ok();
    admin.post("/v1/admin/orgs", json!({"slug": longest, "name": "Acme"})).await.fails(409);
}
