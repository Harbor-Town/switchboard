//! The audit log: what changes who can get in is written with who did it, and only an org's admins and whoever
//! runs the server read it.

use diesel_async::RunQueryDsl;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::issuer::{AUDIENCE, Issuer};
use switchboard::testing::{Client, Org, TestServer};

/// The org's entries for one action, oldest first.
async fn entries(who: &Client, action: &str) -> Vec<Value> {
    let page = who.get(&format!("/v1/audit?after=0&action={action}")).await.ok();
    page["entries"].as_array().unwrap().clone()
}

#[tokio::test]
async fn a_change_is_written_with_who_made_it_and_to_whom() {
    let org = Org::new().await;
    let (_bob, bob) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob}/role"), json!({"role": "member"})).await.ok();

    let found = entries(&org.me, "person.role_changed").await;
    assert_eq!(found.len(), 1, "{found:?}");
    let e = &found[0];
    assert_eq!(e["outcome"], "ok");
    assert_eq!((&e["by"]["kind"], &e["by"]["id"]), (&json!("person"), &json!(org.me_id)));
    assert!(e["by"]["token"].is_string() && e["request"].is_string(), "{e}");
    assert_eq!(e["target"], json!({"kind": "person", "id": bob, "name": "bob"}));
    assert_eq!(e["detail"], json!({"from": "admin", "to": "member"}));
    assert_eq!(e["from"], "127.0.0.1");

    // Asked for what they already are, nothing was changed, so nothing more is written.
    org.me.put(&format!("/v1/people/{bob}/role"), json!({"role": "member"})).await.ok();
    assert_eq!(entries(&org.me, "person.role_changed").await.len(), 1);
}

#[tokio::test]
async fn removing_someone_says_how_many_tokens_went_with_them() {
    let org = Org::new().await;
    let (_bob, bob) = org.person("bob").await;
    org.me.post(&format!("/v1/people/{bob}/remove"), json!({})).await.ok();
    let found = entries(&org.me, "person.removed").await;
    assert_eq!(found[0]["detail"], json!({"tokens_revoked": 1}));
    assert_eq!(found[0]["target"]["id"], json!(bob));
}

/// What the server's admin does to an org is in the org's log, as theirs.
#[tokio::test]
async fn the_server_admin_is_named_as_such() {
    let org = Org::new().await;
    org.person("bob").await;
    let added = entries(&org.me, "person.added").await;
    let bob = added.iter().find(|e| e["target"]["name"] == "bob").unwrap();
    assert_eq!(bob["by"], json!({"kind": "server_admin", "id": null, "name": "", "token": null}));
}

#[tokio::test]
async fn a_token_is_named_by_its_label_and_never_written() {
    let org = Org::new().await;
    let made = org.me.post("/v1/tokens", json!({"label": "laptop"})).await.ok();
    let (secret, id) = (made["token"].as_str().unwrap(), made["id"].as_str().unwrap());
    org.me.post(&format!("/v1/tokens/{id}/revoke"), json!({})).await.ok();

    let made = entries(&org.me, "token.made").await.pop().unwrap();
    assert_eq!(made["target"], json!({"kind": "token", "id": id, "name": "laptop"}));
    assert_eq!(made["detail"]["for"], json!({"kind": "person", "id": org.me_id}));
    let revoked = entries(&org.me, "token.revoked").await.pop().unwrap();
    assert_eq!((&revoked["target"]["id"], &revoked["by"]["id"]), (&json!(id), &json!(org.me_id)));
    let all = org.me.get("/v1/audit?limit=1000").await.ok().to_string();
    assert!(!all.contains(secret), "a token is in the audit log");
}

/// An org's entries are numbered with no gaps, so a collector that follows the log knows it has missed nothing.
#[tokio::test]
async fn the_log_is_numbered_and_read_in_either_direction() {
    let org = Org::new().await;
    for handle in ["ann", "bob", "cy"] {
        org.person(handle).await;
    }
    let seqs = |page: &Value| -> Vec<i64> {
        page["entries"].as_array().unwrap().iter().map(|e| e["seq"].as_i64().unwrap()).collect()
    };
    let all = org.me.get("/v1/audit?after=0&limit=1000").await.ok();
    let n = seqs(&all).len() as i64;
    assert_eq!(seqs(&all), (1..=n).collect::<Vec<_>>());
    assert_eq!(all["more"], false);

    // With nothing said, the newest come first.
    let newest = org.me.get("/v1/audit?limit=2").await.ok();
    assert_eq!((seqs(&newest), &newest["more"]), (vec![n, n - 1], &json!(true)));
    let earlier = org.me.get(&format!("/v1/audit?limit=2&before={}", n - 1)).await.ok();
    assert_eq!(seqs(&earlier), [n - 2, n - 3]);
    let next = org.me.get(&format!("/v1/audit?limit=2&after={}", n - 2)).await.ok();
    assert_eq!((seqs(&next), &next["more"]), (vec![n - 1, n], &json!(false)));

    org.me.get("/v1/audit?after=1&before=3").await.fails(422);
    org.me.get("/v1/audit?limit=0").await.fails(422);
}

#[tokio::test]
async fn only_an_orgs_admins_and_the_server_admin_read_its_log() {
    let org = Org::new().await;
    let (bob, id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{id}/role"), json!({"role": "member"})).await.ok();
    let why = bob.get("/v1/audit").await.fails(403);
    assert!(why.contains("only an admin"), "{why}");
    org.runner.get("/v1/audit").await.fails(403);

    // Another org's admin reads their own, in which nothing of this org is.
    let other = org.server.org("other").await;
    let theirs = other.me.get("/v1/audit?limit=1000").await.ok().to_string();
    assert!(!theirs.contains(&org.me_id) && !theirs.contains("bob"), "{theirs}");

    let admin = org.server.admin();
    let read = admin.get(&format!("/v1/admin/orgs/{}/audit?action=person.added", org.id)).await.ok();
    assert!(read["entries"].as_array().unwrap().iter().any(|e| e["target"]["name"] == "bob"), "{read}");
    org.me.get(&format!("/v1/admin/orgs/{}/audit", org.id)).await.fails(401);
}

/// What happens to the server itself is in a log of its own: orgs being made, and admin tokens that were wrong.
#[tokio::test]
async fn the_server_has_a_log_of_its_own() {
    let org = Org::new().await;
    let admin = org.server.admin();
    let made = admin.get("/v1/admin/audit?action=org.made").await.ok();
    assert_eq!(made["entries"][0]["target"], json!({"kind": "org", "id": org.id, "name": "acme"}));

    Client::new(org.url(), "not-the-admin-token").get("/v1/admin/organizations").await.fails(401);
    let refused = admin.get("/v1/admin/audit?action=server_admin.refused").await.ok();
    let e = &refused["entries"][0];
    assert_eq!((&e["outcome"], &e["by"]["kind"]), (&json!("refused"), &json!("nobody")));
    assert_eq!(e["detail"], json!({"method": "GET", "path": "/v1/admin/organizations"}));
    org.me.get("/v1/admin/audit").await.fails(401);
}

#[tokio::test]
async fn a_sign_in_that_is_turned_away_is_written() {
    let issuer = Issuer::start();
    let oidc = switchboard::OidcConfig {
        issuer: issuer.url.clone(),
        audience: AUDIENCE.into(),
        amr: None,
        email_assumed: false,
        everyone_joins: None,
    };
    let org = TestServer::trusting(oidc, &[]).await.org("acme").await;
    let anyone = Client::new(org.url(), "");
    // In no org at all, it is the server's log that says so.
    let body = json!({"id_token": issuer.token("eve@example.test"), "handle": "eve"});
    anyone.post("/v1/sign-in", body).await.fails(403);
    let servers = org.server.admin().get("/v1/admin/audit?action=sign_in.refused").await.ok();
    assert_eq!(servers["entries"][0]["target"]["name"], "eve@example.test");
    assert_eq!(entries(&org.me, "sign_in.refused").await, Vec::<Value>::new());

    let body = json!({"id_token": issuer.token("eve@example.test"), "handle": "eve", "org": org.id});
    anyone.post("/v1/sign-in", body).await.fails(403);
    let refused = entries(&org.me, "sign_in.refused").await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0]["outcome"], "refused");
    assert_eq!(refused[0]["target"], json!({"kind": "email", "id": null, "name": "eve@example.test"}));
    assert_eq!(refused[0]["detail"], json!({"why": "not_invited", "by": "id_token"}));

    // Let in, they are written as having joined, and by which invite or list.
    org.me.post("/v1/allowed", json!({"emails": ["eve@example.test"], "role": "member"})).await.ok();
    assert_eq!(entries(&org.me, "allowed.added").await[0]["target"]["name"], "eve@example.test");
    let body = json!({"id_token": issuer.token("eve@example.test"), "handle": "eve"});
    let eve = anyone.post("/v1/sign-in", body).await.ok();
    let joined = entries(&org.me, "person.joined").await;
    assert_eq!(joined[0]["target"]["id"], eve["person"]["id"]);
    assert_eq!(joined[0]["by"]["kind"], "nobody");
}

/// The answer to every request names it, and the entry it wrote carries the same id.
#[tokio::test]
async fn an_entry_carries_the_id_its_request_was_answered_with() {
    let org = Org::new().await;
    let asked = reqwest::Client::new()
        .post(format!("{}/v1/tokens", org.url()))
        .bearer_auth(&org.me.token)
        .json(&json!({"label": "phone"}))
        .send()
        .await
        .unwrap();
    let id = asked.headers()["x-request-id"].to_str().unwrap().to_owned();
    let made = entries(&org.me, "token.made").await.pop().unwrap();
    assert_eq!(made["request"], json!(id));
}

/// Not even the database's owner rewrites the log by accident: an entry is neither changed nor deleted.
#[tokio::test]
async fn an_entry_is_neither_changed_nor_deleted() {
    let org = Org::new().await;
    let mut c = org.server.pool().get().await.unwrap();
    for sql in ["UPDATE audit SET actor_name = 'someone else'", "DELETE FROM audit"] {
        let why = diesel::sql_query(sql).execute(&mut c).await.unwrap_err().to_string();
        assert!(why.contains("the audit log is only added to"), "{sql}: {why}");
    }
}
