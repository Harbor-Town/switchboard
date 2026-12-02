//! Runners: a person makes one for a machine of theirs, owns it, and can remove it for good.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use crate::{Client, Org, Target};

/// `who` makes a runner of their own. Gives it signed in, and its id.
async fn runner_of(org: &Org, who: &Client, name: &str) -> (Client, String) {
    let r = who.post("/v1/runners", json!({"name": name})).await.ok();
    (org.client(r["token"].as_str().unwrap()), r["id"].as_str().unwrap().to_owned())
}

async fn listed(who: &Client) -> Vec<Value> {
    who.get("/v1/runners").await.ok()["runners"].as_array().unwrap().clone()
}

pub async fn a_person_makes_a_runner_of_their_own(t: Target) {
    let org = Org::new(&t).await;
    let made = org.me.post("/v1/runners", json!({"name": "laptop", "days": 7})).await.ok();
    assert_eq!((&made["name"], &made["owner"]), (&json!("laptop"), &json!(org.me_id)));
    let token = made["token"].as_str().unwrap();
    assert!(token.starts_with("harbor_r_"), "its first token is a runner's");
    let me = org.client(token).get("/v1/me").await.ok();
    assert_eq!((&me["runner"], &me["name"], &me["owner"], &me["token"]["expires_in_days"]), (&made["id"], &json!("laptop"), &json!(org.me_id), &json!(7)));
    let all = listed(&org.me).await;
    let names: Vec<_> = all.iter().map(|r| (r["name"].as_str().unwrap(), r["owner"].as_str())).collect();
    assert_eq!(names, [("laptop", Some(org.me_id.as_str())), ("local", None)], "listed with whose it is; the admin's runner has no owner");
    assert_eq!(all[0].get("token"), None, "the token is shown once, to its maker");
}

pub async fn a_bad_runner_is_not_made(t: Target) {
    let org = Org::new(&t).await;
    let (_, bob) = org.person("bob").await;
    org.runner.post("/v1/runners", json!({"name": "another"})).await.fails(403);
    org.me.post("/v1/runners", json!({"name": "  "})).await.fails(422);
    org.me.post("/v1/runners", json!({"name": "laptop", "days": 0})).await.fails(422);
    org.me.post("/v1/runners", json!({"name": "laptop", "owner": bob})).await.fails(422);
    assert_eq!(listed(&org.me).await.len(), 1, "only the one the org began with");
}

pub async fn a_person_has_only_so_many_runners(t: Target) {
    let org = Org::new(&t).await;
    let mut mine = Vec::new();
    let full = loop {
        let r = org.me.post("/v1/runners", json!({"name": format!("machine {}", mine.len())})).await;
        if r.status != 200 {
            break r;
        }
        mine.push(r.ok()["id"].as_str().unwrap().to_owned());
        assert!(mine.len() <= 100, "a server caps how many runners one person has");
    };
    assert_eq!(full.status, 409, "{}", full.body);
    assert!(mine.len() >= 2, "a person can have a second runner");
    let (ann, _) = org.person("ann").await;
    runner_of(&org, &ann, "hers").await;
    org.me.post(&format!("/v1/runners/{}/remove", mine[0]), json!({})).await.ok();
    runner_of(&org, &org.me, "a new one").await;
}

pub async fn a_removed_runner_is_gone_for_good(t: Target) {
    let org = Org::new(&t).await;
    let (laptop, id) = runner_of(&org, &org.me, "laptop").await;
    let fox = org.agent_with(json!({"handle": "fox", "runner": id})).await.ok()["id"].as_str().unwrap().to_owned();
    let mut watching = org.me.stream(None).await;
    let mut its = laptop.stream(None).await;
    let path = format!("/v1/runners/{id}/remove");
    let removed = org.me.post(&path, json!({})).await.ok();
    assert_eq!((&removed["id"], &removed["here"]), (&json!(id), &json!(false)));
    assert!(removed["deleted_at"].is_string(), "{removed}");
    assert_eq!(its.closed().await.0, 4001, "its stream closes, as for any revoked token");
    laptop.get("/v1/me").await.fails(401);
    let told = watching.until(|e| e["kind"] == "runner.changed" && !e["body"]["deleted_at"].is_null()).await;
    assert_eq!((&told["body"]["id"], &told["body"]["here"]), (&json!(id), &json!(false)));
    assert!(listed(&org.me).await.iter().all(|r| r["id"] != json!(id)), "it is listed no more");
    assert_eq!(org.me.post(&path, json!({})).await.ok()["deleted_at"], removed["deleted_at"], "removing it twice keeps the first time");
    org.agent_with(json!({"handle": "otter", "runner": id})).await.fails(404);
    org.me.post("/v1/tokens", json!({"runner": id})).await.fails(403);
    org.admin().post(&format!("/v1/admin/orgs/{}/tokens", org.id), json!({"runner": id})).await.fails(403);
    let dir = org.me.get("/v1/directory").await.ok();
    assert!(dir["actors"].as_array().unwrap().iter().any(|a| a["id"] == json!(fox) && a["runner"] == json!(id)), "its agents stay, for their owner to move: {dir}");
}

pub async fn a_runner_is_removed_by_its_owner_or_an_admin_of_the_org(t: Target) {
    let org = Org::new(&t).await;
    let (ann, _) = org.person("ann").await;
    let (hers, id) = runner_of(&org, &ann, "hers").await;
    hers.post(&format!("/v1/runners/{id}/remove"), json!({})).await.fails(403);
    org.runner.post(&format!("/v1/runners/{id}/remove"), json!({})).await.fails(403);
    org.me.post(&format!("/v1/runners/{}/remove", uuid::Uuid::new_v4()), json!({})).await.fails(404);
    Org::new(&t).await.me.post(&format!("/v1/runners/{id}/remove"), json!({})).await.fails(404);
    hers.get("/v1/me").await.ok();
    // Every person the admin makes is an admin of the org.
    org.me.post(&format!("/v1/runners/{id}/remove"), json!({})).await.ok();
    hers.get("/v1/me").await.fails(401);
    let (_, mine) = runner_of(&org, &org.me, "mine").await;
    org.me.post(&format!("/v1/runners/{mine}/remove"), json!({})).await.ok();
    org.me.post(&format!("/v1/runners/{}/remove", org.runner_id), json!({})).await.ok();
    assert_eq!(listed(&org.me).await, Vec::<Value>::new());
}

/// A runner renews its own token while it works. One that ran out cannot, so its owner gives it another.
pub async fn an_owner_gives_their_runner_another_token(t: Target) {
    let org = Org::new(&t).await;
    let (ann, _) = org.person("ann").await;
    let (_, id) = runner_of(&org, &org.me, "laptop").await;
    let made = org.me.post("/v1/tokens", json!({"runner": id, "label": "again"})).await.ok();
    assert_eq!(made["runner"], json!(id));
    assert_eq!(org.client(made["token"].as_str().unwrap()).get("/v1/me").await.ok()["runner"], json!(id));
    ann.post("/v1/tokens", json!({"runner": id})).await.fails(403);
    org.me.post("/v1/tokens", json!({"runner": org.runner_id})).await.fails(403);
    org.runner.post("/v1/tokens", json!({"runner": id})).await.fails(403);
}

pub async fn the_admin_makes_a_runner_for_a_person_or_for_the_org(t: Target) {
    let org = Org::new(&t).await;
    let (ann, ann_id) = org.person("ann").await;
    let fox = org.agent("fox").await;
    let path = format!("/v1/admin/orgs/{}/runners", org.id);
    let made = org.admin().post(&path, json!({"name": "hers", "owner": ann_id})).await.ok();
    assert_eq!(made["owner"], json!(ann_id));
    assert_eq!(org.client(made["token"].as_str().unwrap()).get("/v1/me").await.ok()["owner"], json!(ann_id));
    ann.post(&format!("/v1/runners/{}/remove", made["id"].as_str().unwrap()), json!({})).await.ok();
    assert_eq!(org.admin().post(&path, json!({"name": "shared"})).await.ok()["owner"], Value::Null);
    org.admin().post(&path, json!({"name": "nobody's", "owner": uuid::Uuid::new_v4()})).await.fails(404);
    org.admin().post(&path, json!({"name": "an agent's", "owner": fox})).await.fails(404);
}
