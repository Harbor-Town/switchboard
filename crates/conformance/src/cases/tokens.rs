//! Tokens: every one expires, any can be revoked, and a holder can move to a new one without help.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use crate::{Org, Target};

fn token_id(me: &Value) -> String {
    me["token"]["id"].as_str().unwrap().to_owned()
}

pub async fn a_token_lasts_ninety_days_unless_its_maker_says_otherwise(t: Target) {
    let org = Org::new(&t).await;
    assert_eq!(org.me.get("/v1/me").await.ok()["token"]["expires_in_days"], 90, "a part of a day counts as a day");
    let short = org.me.post("/v1/tokens", json!({"days": 7})).await.ok();
    assert_eq!(org.client(short["token"].as_str().unwrap()).get("/v1/me").await.ok()["token"]["expires_in_days"], 7);
}

pub async fn a_token_says_whether_it_is_a_persons_or_a_runners(t: Target) {
    let org = Org::new(&t).await;
    assert!(org.me.token.starts_with("harbor_p_"), "a person's token starts with harbor_p_");
    assert!(org.runner.token.starts_with("harbor_r_"), "a runner's token starts with harbor_r_");
    let again = org.runner.post("/v1/tokens", json!({})).await.ok();
    assert!(again["token"].as_str().unwrap().starts_with("harbor_r_"), "and so does the next one it makes for itself");
}

pub async fn a_holder_moves_to_a_new_token_and_revokes_the_old_one(t: Target) {
    let org = Org::new(&t).await;
    let old = token_id(&org.me.get("/v1/me").await.ok());
    let made = org.me.post("/v1/tokens", json!({"label": "laptop"})).await.ok();
    let new = org.client(made["token"].as_str().unwrap());
    let list = new.get("/v1/tokens").await.ok();
    let rows: Vec<(&str, &str, bool)> = list["tokens"].as_array().unwrap().iter().map(|t| (t["label"].as_str().unwrap(), t["state"].as_str().unwrap(), t["current"] == true)).collect();
    assert_eq!(rows, [("laptop", "active", true), ("", "active", false)], "newest first, and the one in use is marked");
    assert!(!list.to_string().contains("harbor_"), "a list never shows a secret");
    let secret = made["token"].as_str().unwrap();
    assert_eq!((&made["last_six"], &list["tokens"][0]["last_six"]), (&json!(secret[secret.len() - 6..]), &made["last_six"]), "only how it ends");

    new.post(&format!("/v1/tokens/{old}/revoke"), json!({})).await.ok();
    org.me.get("/v1/me").await.fails(401);
    new.get("/v1/me").await.ok();
    assert_eq!(new.get("/v1/tokens").await.ok()["tokens"][1]["state"], "revoked");
}

pub async fn revoking_twice_keeps_the_first_time(t: Target) {
    let org = Org::new(&t).await;
    let made = org.me.post("/v1/tokens", json!({})).await.ok();
    let id = made["id"].as_str().unwrap();
    let first = org.me.post(&format!("/v1/tokens/{id}/revoke"), json!({})).await.ok();
    let again = org.me.post(&format!("/v1/tokens/{id}/revoke"), json!({})).await.ok();
    assert_eq!(first["revoked_at"], again["revoked_at"]);
}

/// Checked with runners: on a server with Accounts, a person the admin routes make is an org admin, who may revoke
/// any token in the org. A runner has no role, so what it may do is the same on every server.
pub async fn a_holder_cannot_see_or_revoke_anyone_elses_token(t: Target) {
    let org = Org::new(&t).await;
    let (bob, _) = org.person("bob").await;
    let (spare, _) = org.new_runner("spare").await;
    let mine = token_id(&org.me.get("/v1/me").await.ok());
    let runners = token_id(&org.runner.get("/v1/me").await.ok());
    org.runner.post(&format!("/v1/tokens/{mine}/revoke"), json!({})).await.fails(404);
    spare.post(&format!("/v1/tokens/{runners}/revoke"), json!({})).await.fails(404);
    assert_eq!(bob.get("/v1/tokens").await.ok()["tokens"].as_array().unwrap().len(), 1, "the caller's own");
    assert_eq!(spare.get("/v1/tokens").await.ok()["tokens"].as_array().unwrap().len(), 1, "the caller's own");
    org.me.get("/v1/me").await.ok();
    org.runner.get("/v1/me").await.ok();
}

/// The admin makes them for others.
pub async fn a_holder_makes_tokens_only_for_themself(t: Target) {
    let org = Org::new(&t).await;
    let (_, bob) = org.person("bob").await;
    org.me.post("/v1/tokens", json!({"person": bob})).await.fails(403);
}

pub async fn a_runner_rotates_its_own_token(t: Target) {
    let org = Org::new(&t).await;
    let old = token_id(&org.runner.get("/v1/me").await.ok());
    let made = org.runner.post("/v1/tokens", json!({"label": "harbor rotate"})).await.ok();
    assert_eq!(made["runner"], org.runner_id);
    let new = org.client(made["token"].as_str().unwrap());
    new.post(&format!("/v1/tokens/{old}/revoke"), json!({})).await.ok();
    assert_eq!(new.get("/v1/me").await.ok()["runner"], org.runner_id);
    org.runner.get("/v1/me").await.fails(401);
}

/// A runner relies on this to take back a new token when moving to it fails partway.
pub async fn a_token_can_revoke_itself(t: Target) {
    let org = Org::new(&t).await;
    let made = org.me.post("/v1/tokens", json!({})).await.ok();
    let new = org.client(made["token"].as_str().unwrap());
    new.post(&format!("/v1/tokens/{}/revoke", made["id"].as_str().unwrap()), json!({})).await.ok();
    new.get("/v1/me").await.fails(401);
    org.me.get("/v1/me").await.ok();
}

pub async fn a_stream_closes_when_its_token_is_revoked(t: Target) {
    let org = Org::new(&t).await;
    let made = org.me.post("/v1/tokens", json!({})).await.ok();
    let mut s = org.client(made["token"].as_str().unwrap()).stream(None).await;
    let mut untouched = org.me.stream(None).await;
    org.me.post(&format!("/v1/tokens/{}/revoke", made["id"].as_str().unwrap()), json!({})).await.ok();
    assert_eq!(s.closed().await.0, 4001);
    let fox = org.agent("fox").await;
    assert_eq!(untouched.until(|e| e["kind"] == "actor.changed").await["body"]["id"], fox, "a stream on another token stays open");
}

pub async fn the_admin_lists_makes_and_revokes_anyones_token(t: Target) {
    let org = Org::new(&t).await;
    let admin = org.admin();
    let path = format!("/v1/admin/orgs/{}/tokens", org.id);
    assert_eq!(admin.get(&path).await.ok()["tokens"].as_array().unwrap().len(), 2, "me's and the runner's");
    let made = admin.post(&path, json!({"runner": org.runner_id, "label": "spare", "days": 30})).await.ok();
    let spare = org.client(made["token"].as_str().unwrap());
    assert_eq!(spare.get("/v1/me").await.ok()["token"]["expires_in_days"], 30);
    admin.post(&format!("{path}/{}/revoke", made["id"].as_str().unwrap()), json!({})).await.ok();
    spare.get("/v1/me").await.fails(401);
}

pub async fn a_bad_token_asked_of_the_admin_is_not_made(t: Target) {
    let cases: [(&str, Value, u16); 7] = [
        ("for no one", json!({}), 422),
        ("for a person and a runner", json!({"person": "ME", "runner": "RUNNER"}), 422),
        ("for a handle", json!({"person": "me"}), 422),
        ("for an agent", json!({"person": "AGENT"}), 422),
        ("for someone in another space", json!({"person": "ELSEWHERE"}), 404),
        ("for 366 days", json!({"person": "ME", "days": 366}), 422),
        ("with a label too long", json!({"person": "ME", "label": "x".repeat(101)}), 422),
    ];
    for (what, mut body, status) in cases {
        let org = Org::new(&t).await;
        let fox = org.agent("fox").await;
        let elsewhere = Org::new(&t).await.me_id;
        for v in body.as_object_mut().unwrap().values_mut() {
            *v = match v.as_str() {
                Some("AGENT") => json!(fox),
                Some("ELSEWHERE") => json!(elsewhere),
                Some("ME") => json!(org.me_id),
                Some("RUNNER") => json!(org.runner_id),
                _ => v.clone(),
            };
        }
        let path = format!("/v1/admin/orgs/{}/tokens", org.id);
        let r = org.admin().post(&path, body).await;
        assert_eq!(r.status, status, "{what}: {}", r.body);
        assert_eq!(org.admin().get(&path).await.ok()["tokens"].as_array().unwrap().len(), 2, "{what}: no token was made");
    }
}

/// A lifetime out of range is refused before anything is made, so a retry with a good one does not find the handle taken.
pub async fn a_person_or_runner_asked_for_with_a_bad_lifetime_is_not_made(t: Target) {
    let org = Org::new(&t).await;
    let admin = org.admin();
    let people = format!("/v1/admin/orgs/{}/people", org.id);
    for days in [0, -1, 366] {
        admin.post(&people, json!({"handle": "bob", "name": "Bob", "days": days})).await.fails(422);
        admin.post(&format!("/v1/admin/orgs/{}/runners", org.id), json!({"name": "spare", "owner": org.me_id, "days": days})).await.fails(422);
    }
    assert_eq!(admin.get(&format!("/v1/admin/orgs/{}/tokens", org.id)).await.ok()["tokens"].as_array().unwrap().len(), 2);
    admin.post(&people, json!({"handle": "bob", "name": "Bob", "days": 1})).await.ok();
}
