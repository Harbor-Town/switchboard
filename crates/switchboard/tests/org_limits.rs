//! What the admin limits an org to: how many people it has room for, and when it closes.

use chrono::{Duration, Utc};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::issuer::{AUDIENCE, Issuer};
use switchboard::testing::{Client, Org, Reply, TestServer};

async fn limit(org: &Org, limits: Value) -> Value {
    org.server.admin().post(&format!("/v1/admin/orgs/{}/limits", org.id), limits).await.ok()
}

async fn invite(org: &Org, email: &str) -> Reply {
    org.me.post("/v1/invites", json!({"email": email})).await
}

/// Join with this invite's code.
async fn join(org: &Org, invited: &Value, handle: &str) -> Reply {
    Client::new(org.url(), "").post("/v1/sign-in", json!({"invite": invited["code"], "handle": handle})).await
}

async fn places(org: &Org) -> (Value, Value) {
    let p = org.me.get("/v1/people").await.ok();
    (p["most_people"].clone(), p["places_held"].clone())
}

#[tokio::test]
async fn an_org_has_no_limits_until_it_is_given_one() {
    let org = Org::new().await;
    for i in 0..5 {
        invite(&org, &format!("p{i}@example.test")).await.ok();
    }
    let l = org.server.admin().get(&format!("/v1/admin/orgs/{}/limits", org.id)).await.ok();
    assert_eq!(l, json!({"id": org.id, "most_people": null, "ends_at": null, "people": 1, "places_held": 5}));
    assert_eq!(org.me.get("/v1/me").await.ok()["org_ends_at"], json!(null));
}

#[tokio::test]
async fn an_open_invite_and_an_allowed_email_each_take_a_place() {
    let issuer = Issuer::start();
    let org = TestServer::with_oidc(&issuer.url, AUDIENCE, None, &[]).await.org("acme").await;
    limit(&org, json!({"most_people": 3})).await;
    invite(&org, "ann@example.test").await.ok();
    org.me.post("/v1/allowed", json!({"emails": ["bob@example.test"]})).await.ok();
    assert_eq!(places(&org).await, (json!(3), json!(2)));

    let no = invite(&org, "cat@example.test").await;
    let why = "this space is full: it has room for 3 people, and an open invite takes a place";
    assert_eq!((no.status, &no.body["error"]), (403, &json!(why)));
    org.me.post("/v1/allowed", json!({"emails": ["cat@example.test"]})).await.fails(403);
    let person = json!({"handle": "cat", "name": "Cat"});
    org.server.admin().post(&format!("/v1/admin/orgs/{}/people", org.id), person).await.fails(403);
    // Agents are not people.
    org.agent("fox").await;

    // Who has a place takes no other: invited again, allowed again, both at once, or joining.
    invite(&org, "bob@example.test").await.ok();
    org.me.post("/v1/allowed", json!({"emails": ["bob@example.test", "ann@example.test"]})).await.ok();
    assert_eq!(places(&org).await.1, json!(2));
    let ann = json!({"id_token": issuer.token("ann@example.test"), "handle": "ann"});
    Client::new(org.url(), "").post("/v1/sign-in", ann).await.ok();
    assert_eq!(places(&org).await.1, json!(1));

    // A place given up is there for the next.
    org.me.post("/v1/allowed/remove", json!({"emails": ["bob@example.test"]})).await.ok();
    let open = org.me.get("/v1/invites").await.ok();
    let bob = open["invites"].as_array().unwrap().iter().find(|i| i["email"] == "bob@example.test").unwrap().clone();
    org.me.post(&format!("/v1/invites/{}/revoke", bob["id"].as_str().unwrap()), json!({})).await.ok();
    invite(&org, "cat@example.test").await.ok();
}

#[tokio::test]
async fn of_two_at_once_for_the_last_place_one_gets_it() {
    let org = Org::new().await;
    limit(&org, json!({"most_people": 2})).await;
    let emails: Vec<String> = (0..8).map(|i| format!("p{i}@example.test")).collect();
    let all = futures_util::future::join_all(emails.iter().map(|e| invite(&org, e))).await;
    assert_eq!(all.iter().filter(|r| r.status == 200).count(), 1);
}

#[tokio::test]
async fn an_org_over_a_new_limit_keeps_everyone_and_takes_nobody_new() {
    let org = Org::new().await;
    let (ann, _) = org.person("ann").await;
    let (_, bob) = org.person("bob").await;
    let cat = invite(&org, "cat@example.test").await.ok();
    limit(&org, json!({"most_people": 2})).await;

    ann.get("/v1/directory").await.ok();
    join(&org, &cat, "cat").await.fails(403);
    let audit = org.me.get("/v1/audit?action=sign_in.refused").await.ok();
    let detail = json!({"why": "org_full", "by": "invite", "invite": cat["id"]});
    assert_eq!(audit["entries"][0]["detail"], detail);
    // Nor does the server's admin get them in by the place their invite held.
    let person = json!({"handle": "cat", "name": "Cat", "email": "cat@example.test"});
    org.server.admin().post(&format!("/v1/admin/orgs/{}/people", org.id), person).await.fails(403);

    // One leaves and it is full; another does and there is room, for the same invite.
    org.me.post(&format!("/v1/people/{bob}/remove"), json!({})).await.ok();
    join(&org, &cat, "cat").await.fails(403);
    limit(&org, json!({"most_people": 3})).await;
    join(&org, &cat, "cat").await.ok();
}

#[tokio::test]
async fn an_org_closes_at_its_time_and_opens_again_with_the_same_tokens() {
    let org = Org::new().await;
    let (runner, _) = org.new_runner("mac").await;
    let ann = invite(&org, "ann@example.test").await.ok();
    let machine = org.me.post("/v1/enrolments", json!({"name": "laptop"})).await.ok();
    let mut stream = org.me.stream(None).await;
    let mut hosting = runner.stream(None).await;

    // Open streams keep to a time that is set after they opened, and close when it comes.
    let at = Utc::now() + Duration::seconds(2);
    limit(&org, json!({"ends_at": at})).await;
    assert!(org.me.get("/v1/me").await.ok()["org_ends_at"].is_string());
    let (code, why) = stream.closed().await;
    assert_eq!((code, why.as_str()), (1013, "this space's time is up, and it is closed"));
    // As it is told to wait on the issuer, which is what has a runner keep its work.
    assert_eq!(hosting.closed().await.0, 4002);
    assert!(Utc::now() >= at, "it was open until then");

    org.me.get("/v1/directory").await.fails(403);
    let waits = runner.get("/v1/me").await;
    assert_eq!((waits.status, &waits.body["needs"]), (401, &json!("proof")));
    // No machine is added meanwhile, and the code is not used up by trying.
    let add = json!({"code": machine["code"]});
    Client::new(org.url(), "").post("/v1/enrol", add.clone()).await.fails(403);
    join(&org, &ann, "ann").await.fails(403);

    // Nothing was lost by it: more time, and everything works as it did.
    limit(&org, json!({"ends_at": null})).await;
    org.me.get("/v1/directory").await.ok();
    runner.get("/v1/me").await.ok();
    Client::new(org.url(), "").post("/v1/enrol", add).await.ok();
    join(&org, &ann, "ann").await.ok();
}

#[tokio::test]
async fn a_limit_left_out_stays_and_one_that_makes_no_sense_is_refused() {
    let org = Org::new().await;
    let at = "2100-01-01T00:00:00Z";
    limit(&org, json!({"most_people": 3})).await;
    let both = limit(&org, json!({"ends_at": at})).await;
    assert_eq!((&both["most_people"], &both["ends_at"]), (&json!(3), &json!(at)));
    limit(&org, json!({"ends_at": at})).await;
    let audit = org.me.get("/v1/audit?action=org.limits_changed").await.ok();
    assert_eq!(audit["entries"].as_array().unwrap().len(), 2, "setting the same again is no change");

    let path = format!("/v1/admin/orgs/{}/limits", org.id);
    org.server.admin().post(&path, json!({"most_people": 0})).await.fails(422);
    assert_eq!(org.server.admin().post(&path, json!({"ends_at": "soon"})).await.status, 422);
    org.me.post(&path, json!({"most_people": null})).await.fails(401);
    let nobody = format!("/v1/admin/orgs/{}/limits", org.me_id);
    org.server.admin().post(&nobody, json!({"most_people": 3})).await.fails(404);
}
