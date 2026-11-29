//! Tokens: every one expires, any can be revoked, and a holder can move to a new one without help.

use std::time::Duration;

use diesel_async::RunQueryDsl;
use pretty_assertions::assert_eq;
use rstest::rstest;
use serde_json::{Value, json};
use switchboard::testing::{Client, Org, PATIENCE};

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

#[tokio::test]
async fn a_token_lasts_ninety_days_unless_its_maker_says_otherwise() {
    let org = Org::new().await;
    assert_eq!(org.me.get("/v1/me").await.ok()["token"]["expires_in_days"], 90, "a part of a day counts as a day");
    let short = org.me.post("/v1/tokens", json!({"days": 7})).await.ok();
    assert_eq!(Client::new(org.url(), short["token"].as_str().unwrap()).get("/v1/me").await.ok()["token"]["expires_in_days"], 7);
}

#[tokio::test]
async fn a_holder_moves_to_a_new_token_and_revokes_the_old_one() {
    let org = Org::new().await;
    let old = token_id(&org.me.get("/v1/me").await.ok());
    let made = org.me.post("/v1/tokens", json!({"label": "laptop"})).await.ok();
    let new = Client::new(org.url(), made["token"].as_str().unwrap());
    let list = new.get("/v1/tokens").await.ok();
    let rows: Vec<(&str, &str, bool)> = list["tokens"].as_array().unwrap().iter().map(|t| (t["label"].as_str().unwrap(), t["state"].as_str().unwrap(), t["current"] == true)).collect();
    assert_eq!(rows, [("laptop", "active", true), ("", "active", false)], "newest first, and the one in use is marked");
    assert!(list.to_string().find("harbor_").is_none(), "a list never shows a secret");

    new.post(&format!("/v1/tokens/{old}/revoke"), json!({})).await.ok();
    assert!(org.me.get("/v1/me").await.fails(401).starts_with("this token was revoked at"));
    new.get("/v1/me").await.ok();
    assert_eq!(new.get("/v1/tokens").await.ok()["tokens"][1]["state"], "revoked");
}

#[tokio::test]
async fn revoking_twice_keeps_the_first_time() {
    let org = Org::new().await;
    let made = org.me.post("/v1/tokens", json!({})).await.ok();
    let id = made["id"].as_str().unwrap();
    let first = org.me.post(&format!("/v1/tokens/{id}/revoke"), json!({})).await.ok();
    let again = org.me.post(&format!("/v1/tokens/{id}/revoke"), json!({})).await.ok();
    assert_eq!(first["revoked_at"], again["revoked_at"]);
}

#[tokio::test]
async fn a_holder_cannot_see_or_revoke_anyone_elses_token() {
    let org = Org::new().await;
    // Someone the server's admin makes is an admin of the org, who may revoke any of its tokens. bob is to be a member.
    let (bob, bob_id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    let mine = token_id(&org.me.get("/v1/me").await.ok());
    let runners = token_id(&org.runner.get("/v1/me").await.ok());
    assert!(bob.post(&format!("/v1/tokens/{mine}/revoke"), json!({})).await.fails(404).starts_with("you have no token"));
    assert!(bob.post(&format!("/v1/tokens/{runners}/revoke"), json!({})).await.fails(404).starts_with("you have no token"), "nor a runner's");
    assert!(org.runner.post(&format!("/v1/tokens/{mine}/revoke"), json!({})).await.fails(404).starts_with("you have no token"), "nor a runner a person's");
    assert_eq!(bob.get("/v1/tokens").await.ok()["tokens"].as_array().unwrap().len(), 1);
    org.me.get("/v1/me").await.ok();
}

#[tokio::test]
async fn a_holder_makes_tokens_only_for_themself() {
    let org = Org::new().await;
    let (_, bob) = org.person("bob").await;
    assert!(org.me.post("/v1/tokens", json!({"person": bob})).await.fails(403).contains("the admin makes them for others"));
}

#[tokio::test]
async fn a_runner_rotates_its_own_token() {
    let org = Org::new().await;
    let old = token_id(&org.runner.get("/v1/me").await.ok());
    let made = org.runner.post("/v1/tokens", json!({"label": "harbor rotate"})).await.ok();
    assert_eq!(made["runner"], org.runner_id);
    let new = Client::new(org.url(), made["token"].as_str().unwrap());
    new.post(&format!("/v1/tokens/{old}/revoke"), json!({})).await.ok();
    assert_eq!(new.get("/v1/me").await.ok()["runner"], org.runner_id);
    org.runner.get("/v1/me").await.fails(401);
}

/// `harbor rotate` relies on this to take back a new token when it fails partway.
#[tokio::test]
async fn a_token_can_revoke_itself() {
    let org = Org::new().await;
    let made = org.me.post("/v1/tokens", json!({})).await.ok();
    let new = Client::new(org.url(), made["token"].as_str().unwrap());
    new.post(&format!("/v1/tokens/{}/revoke", made["id"].as_str().unwrap()), json!({})).await.ok();
    new.get("/v1/me").await.fails(401);
    org.me.get("/v1/me").await.ok();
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
    assert_eq!(untouched.until(|e| e["kind"] == "actor.changed").await["body"]["id"], fox, "a stream on another token stays open");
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

#[tokio::test]
async fn the_admin_lists_makes_and_revokes_anyones_token() {
    let org = Org::new().await;
    let admin = org.server.admin();
    let path = format!("/v1/admin/orgs/{}/tokens", org.id);
    assert_eq!(admin.get(&path).await.ok()["tokens"].as_array().unwrap().len(), 2, "me's and the runner's");
    let made = admin.post(&path, json!({"runner": org.runner_id, "label": "spare", "days": 30})).await.ok();
    let spare = Client::new(org.url(), made["token"].as_str().unwrap());
    assert_eq!(spare.get("/v1/me").await.ok()["token"]["expires_in_days"], 30);
    admin.post(&format!("{path}/{}/revoke", made["id"].as_str().unwrap()), json!({})).await.ok();
    spare.get("/v1/me").await.fails(401);
}

#[rstest]
#[case::neither(json!({}), 422, "say whose token it is")]
#[case::both(json!({"person": "me", "runner": "local"}), 422, "say whose token it is")]
#[case::a_handle(json!({"person": "me"}), 422, "is not an id")]
#[case::an_agent(json!({"person": "AGENT"}), 422, "an agent has no token of its own")]
#[case::someone_elsewhere(json!({"person": "ELSEWHERE"}), 404, "no one in that org has that id")]
#[case::too_long(json!({"person": "ME", "days": 366}), 422, "a token lasts 1 to 365 days, not 366")]
#[case::label_too_long(json!({"person": "ME", "label": "x".repeat(101)}), 422, "at most 100 bytes")]
#[tokio::test]
async fn the_admin_is_told_what_is_wrong_with_a_token_asked_for(#[case] mut body: Value, #[case] status: u16, #[case] why: &str) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let elsewhere = org.server.org("globex").await.me_id;
    let o = body.as_object_mut().unwrap();
    if let Some(p) = o.get_mut("person") {
        *p = match p.as_str().unwrap() {
            "AGENT" => json!(fox),
            "ELSEWHERE" => json!(elsewhere),
            "ME" => json!(org.me_id),
            _ => p.clone(),
        };
    }
    let path = format!("/v1/admin/orgs/{}/tokens", org.id);
    let got = org.server.admin().post(&path, body).await.fails(status);
    assert!(got.contains(why), "{got}");
    assert_eq!(org.server.admin().get(&path).await.ok()["tokens"].as_array().unwrap().len(), 2, "no token was made");
}

/// A lifetime out of range is refused before anything is made, so a retry with a good one does not find the handle taken.
#[rstest]
#[case(0)]
#[case(-1)]
#[case(366)]
#[tokio::test]
async fn a_person_or_runner_asked_for_with_a_bad_lifetime_is_not_made(#[case] days: i64) {
    let org = Org::new().await;
    let admin = org.server.admin();
    let people = format!("/v1/admin/orgs/{}/people", org.id);
    admin.post(&people, json!({"handle": "bob", "name": "Bob", "days": days})).await.fails(422);
    admin.post(&format!("/v1/admin/orgs/{}/runners", org.id), json!({"name": "spare", "days": days})).await.fails(422);
    assert_eq!(admin.get(&format!("/v1/admin/orgs/{}/tokens", org.id)).await.ok()["tokens"].as_array().unwrap().len(), 2);
    admin.post(&people, json!({"handle": "bob", "name": "Bob", "days": 1})).await.ok();
}
