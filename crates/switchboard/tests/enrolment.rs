//! Adding a machine: a person who is signed in asks for a code, and the machine swaps it for a runner of theirs.

use diesel_async::RunQueryDsl;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::testing::{Client, Org};

/// A caller with no token, as a machine that is being added is.
fn machine(org: &Org) -> Client {
    Client::new(org.url(), "")
}

async fn code(who: &Client, name: &str) -> String {
    who.post("/v1/enrolments", json!({"name": name})).await.ok()["code"].as_str().unwrap().to_owned()
}

fn names(runners: &Value) -> Vec<&str> {
    runners["runners"].as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn a_code_makes_one_runner_of_whoever_asked_for_it() {
    let org = Org::new().await;
    let (bob, bob_id) = org.person("bob").await;
    let asked = bob.post("/v1/enrolments", json!({"name": "bobs desk"})).await.ok();
    let code = asked["code"].as_str().unwrap();
    assert!(code.starts_with("harbor_e_") && code.len() == 73, "{code}");
    assert_eq!((&asked["name"], &asked["owner"]), (&json!("bobs desk"), &json!(bob_id)));
    let waiting = bob.get("/v1/enrolments").await.ok();
    assert_eq!(waiting["enrolments"].as_array().unwrap().len(), 1);
    assert!(!waiting.to_string().contains("harbor_e_"), "the code is shown once");
    assert!(!names(&bob.get("/v1/runners").await.ok()).contains(&"bobs desk"), "nothing is made until it is used");

    let made = machine(&org).post("/v1/enrol", json!({"code": code})).await.ok();
    assert_eq!(
        (&made["name"], &made["owner"], &made["org_slug"]),
        (&json!("bobs desk"), &json!(bob_id), &json!("acme"))
    );
    let token = made["token"].as_str().unwrap();
    assert!(token.starts_with("harbor_r_"), "{token}");
    let me = Client::new(org.url(), token).get("/v1/me").await.ok();
    assert_eq!((&me["runner"], &me["name"]), (&made["id"], &json!("bobs desk")));
    assert!(names(&bob.get("/v1/runners").await.ok()).contains(&"bobs desk"));

    assert!(machine(&org).post("/v1/enrol", json!({"code": code})).await.fails(404).contains("was used"));
    assert_eq!(bob.get("/v1/enrolments").await.ok(), json!({"enrolments": []}));
}

/// A code makes a runner that is its owner's alone, unless whoever asked for the code said it is shared with the
/// org. The machine the code is typed on has no say in it.
#[tokio::test]
async fn a_code_carries_whether_its_runner_is_shared_with_the_org() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    let shared = bob.post("/v1/enrolments", json!({"name": "shared", "open_to_org": true})).await.ok();
    assert_eq!(shared["open_to_org"], json!(true));
    let made = machine(&org).post("/v1/enrol", json!({"code": shared["code"], "open_to_org": false})).await.ok();
    assert_eq!(made["open_to_org"], json!(true), "what the machine says of it is not read");
    let asked = bob.post("/v1/enrolments", json!({"name": "desk"})).await.ok();
    assert_eq!(asked["open_to_org"], json!(false));
    let made = machine(&org).post("/v1/enrol", json!({"code": asked["code"], "open_to_org": true})).await.ok();
    assert_eq!(made["open_to_org"], json!(false), "what the machine says of it is not read");

    let listed = org.me.get("/v1/runners").await.ok();
    let it = listed["runners"].as_array().unwrap().iter().find(|r| r["id"] == made["id"]).unwrap();
    assert_eq!(it["open_to_org"], json!(false));
    let wren = bob.post("/v1/agents", json!({"handle": "wren", "name": "wren", "runner": made["id"]})).await.ok();
    org.me.post("/v1/messages", json!({"to": [wren["id"]], "text": "hi"})).await.fails(403);
    bob.post("/v1/messages", json!({"to": [wren["id"]], "text": "hi"})).await.ok();
}

#[tokio::test]
async fn of_many_requests_with_one_code_one_gets_the_runner() {
    let org = Org::new().await;
    let code = code(&org.me, "desk").await;
    let tries = (0..8).map(|_| {
        let (machine, code) = (machine(&org), code.clone());
        tokio::spawn(async move { machine.post("/v1/enrol", json!({"code": code})).await.status })
    });
    let mut got = Vec::new();
    for t in tries {
        got.push(t.await.unwrap());
    }
    got.sort();
    assert_eq!(got, [200, 404, 404, 404, 404, 404, 404, 404]);
    assert_eq!(names(&org.me.get("/v1/runners").await.ok()).iter().filter(|n| **n == "desk").count(), 1);
}

#[tokio::test]
async fn a_code_that_ran_out_was_withdrawn_or_never_was_makes_nothing() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    let no = "no machine is waiting to be added with that code";

    let late = code(&bob, "late").await;
    let mut c = org.server.pool().get().await.unwrap();
    diesel::sql_query("UPDATE enrolment SET created_at = now() - interval '1 hour', expires_at = now() - interval '1 second' WHERE code_hash = $1")
        .bind::<diesel::sql_types::Bytea, _>(switchboard::hash_token(&late).to_vec())
        .execute(&mut c)
        .await
        .unwrap();
    assert!(machine(&org).post("/v1/enrol", json!({"code": late})).await.fails(404).starts_with(no));
    let late_id = bob.get("/v1/enrolments").await.ok();
    assert_eq!(late_id, json!({"enrolments": []}), "one that ran out is not waiting");

    let asked = bob.post("/v1/enrolments", json!({"name": "gone"})).await.ok();
    let id = asked["id"].as_str().unwrap();
    assert!(
        org.me
            .post(&format!("/v1/enrolments/{id}/withdraw"), json!({}))
            .await
            .fails(404)
            .starts_with("you have no code"),
        "only whoever asked for it withdraws it"
    );
    bob.post(&format!("/v1/enrolments/{id}/withdraw"), json!({})).await.ok();
    assert!(machine(&org).post("/v1/enrol", json!({"code": asked["code"]})).await.fails(404).starts_with(no));

    for never in ["", "harbor_e_", "harbor_r_0000", &format!("harbor_e_{}", "0".repeat(64)), &bob.token] {
        assert!(machine(&org).post("/v1/enrol", json!({"code": never})).await.fails(404).starts_with(no), "{never}");
    }
    assert_eq!(names(&bob.get("/v1/runners").await.ok()), names(&org.me.get("/v1/runners").await.ok()));
    assert!(!names(&bob.get("/v1/runners").await.ok()).iter().any(|n| ["late", "gone"].contains(n)));
}

/// A person who asks again for a machine, having lost the first code or given up on it, has one code that works: the
/// newest. Someone else's code for that name is theirs, and stays.
#[tokio::test]
async fn asking_again_for_a_machine_withdraws_the_code_asked_for_before() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    let first = code(&bob, "desk").await;
    let others = code(&org.me, "desk").await;
    let second = bob.post("/v1/enrolments", json!({"name": "desk"})).await.ok();
    let waiting = bob.get("/v1/enrolments").await.ok();
    assert_eq!(waiting["enrolments"].as_array().unwrap().len(), 1, "{waiting}");
    assert_eq!(waiting["enrolments"][0]["id"], second["id"]);
    assert_eq!(machine(&org).post("/v1/enrol", json!({"code": first})).await.status, 404);
    assert_eq!(org.me.get("/v1/enrolments").await.ok()["enrolments"].as_array().unwrap().len(), 1);

    machine(&org).post("/v1/enrol", json!({"code": second["code"]})).await.ok();
    machine(&org).post("/v1/enrol", json!({"code": others})).await.fails(409);

    // At the limit of codes waiting, a new one for a name that has one takes its place, and is not one more.
    for n in 0..10 {
        code(&bob, &format!("machine {n}")).await;
    }
    code(&bob, "machine 3").await;
    assert_eq!(bob.get("/v1/enrolments").await.ok()["enrolments"].as_array().unwrap().len(), 10);
    assert!(bob.post("/v1/enrolments", json!({"name": "one more"})).await.fails(409).contains("10 codes waiting"));
    let after = bob.get("/v1/enrolments").await.ok();
    assert_eq!(after["enrolments"].as_array().unwrap().len(), 10, "a refused ask makes no code");
}

#[tokio::test]
async fn only_a_person_asks_and_within_limits() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    assert!(
        org.runner.post("/v1/enrolments", json!({"name": "x"})).await.fails(403).starts_with("a machine is added by")
    );
    org.runner.get("/v1/enrolments").await.fails(403);
    assert_eq!(machine(&org).post("/v1/enrolments", json!({"name": "x"})).await.status, 401);
    for minutes in [0, 61] {
        let why = bob.post("/v1/enrolments", json!({"name": "x", "minutes": minutes})).await.fails(422);
        assert!(why.starts_with("a code lasts 1 to 60 minutes"), "{why}");
    }
    bob.post("/v1/enrolments", json!({"name": " "})).await.fails(422);

    bob.post("/v1/runners", json!({"name": "taken"})).await.ok();
    assert!(org.me.post("/v1/enrolments", json!({"name": "taken"})).await.fails(409).contains("already called taken"));

    for n in 0..10 {
        code(&bob, &format!("machine {n}")).await;
    }
    assert!(bob.post("/v1/enrolments", json!({"name": "one more"})).await.fails(409).contains("10 codes waiting"));
    code(&org.me, "someone else's").await;
}

#[tokio::test]
async fn what_is_in_the_way_leaves_the_code_to_be_used_after() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    // Two people's codes for one name: the first used takes it.
    let (first, second) = (code(&org.me, "desk").await, code(&bob, "desk").await);
    machine(&org).post("/v1/enrol", json!({"code": first})).await.ok();
    assert!(
        machine(&org)
            .post("/v1/enrol", json!({"code": second}))
            .await
            .fails(409)
            .contains("already has this machine's name")
    );

    let full = code(&bob, "the eleventh").await;
    let mut made = Vec::new();
    for n in 0..10 {
        made.push(bob.post("/v1/runners", json!({"name": format!("r{n}")})).await.ok());
    }
    assert!(machine(&org).post("/v1/enrol", json!({"code": full})).await.fails(409).contains("already has 10 runners"));
    bob.post(&format!("/v1/runners/{}/remove", made[0]["id"].as_str().unwrap()), json!({})).await.ok();
    machine(&org).post("/v1/enrol", json!({"code": full})).await.ok();
}

#[tokio::test]
async fn signing_out_everywhere_or_being_removed_ends_the_codes_too() {
    let org = Org::new().await;
    let (bob, bob_id) = org.person("bob").await;
    let (carol, carol_id) = org.person("carol").await;
    let (bobs, carols) = (code(&bob, "bobs").await, code(&carol, "carols").await);

    org.me.post("/v1/tokens/revoke-all", json!({"person": bob_id})).await.ok();
    machine(&org).post("/v1/enrol", json!({"code": bobs})).await.fails(404);
    assert_eq!(bob.post("/v1/enrolments", json!({"name": "after"})).await.status, 401);

    org.me.post(&format!("/v1/people/{carol_id}/remove"), json!({})).await.ok();
    machine(&org).post("/v1/enrol", json!({"code": carols})).await.fails(404);
    assert!(!names(&org.me.get("/v1/runners").await.ok()).iter().any(|n| ["bobs", "carols"].contains(n)));
}
