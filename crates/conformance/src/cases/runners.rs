//! Runners: a person makes one for a machine of theirs, owns it, and can remove it for good.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use crate::{Client, Org, Target, opened};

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

/// `who` makes an agent on a runner of their own. Gives its id.
async fn agent_on(who: &Client, runner: &str, handle: &str) -> String {
    who.post("/v1/agents", json!({"handle": handle, "name": handle, "runner": runner})).await.ok()["id"].as_str().unwrap().to_owned()
}

pub async fn a_persons_runner_takes_asks_only_from_its_owner(t: Target) {
    let org = Org::new(&t).await;
    let (ann, ann_id) = org.person("ann").await;
    let (hers, id) = runner_of(&org, &ann, "hers").await;
    assert_eq!(listed(&org.me).await.iter().find(|r| r["id"] == json!(id)).unwrap()["open_to_org"], json!(false), "closed unless its owner says otherwise");
    let wren = agent_on(&ann, &id, "wren").await;
    let conversation = ann.post("/v1/conversations", json!({"title": "plan", "members": [org.me_id, wren]})).await.ok()["conversation"].clone();
    let fox = org.agent("fox").await;
    let both = org.me.post("/v1/conversations", json!({"title": "both", "members": [fox, wren, ann_id]})).await.ok()["conversation"].clone();
    let before = org.log().await.len();
    let why = org.me.post("/v1/messages", json!({"to": [wren], "text": "hi"})).await.fails(403);
    assert!(why.contains("@wren runs on @ann's own computer, which takes asks only from them"), "{why}");
    let direct = |all: Value| all["conversations"].as_array().unwrap().iter().filter(|c| c["kind"] == "dm").count();
    assert_eq!(direct(org.me.get("/v1/conversations").await.ok()), 0, "no direct conversation is made for a refused ask");
    org.me.post("/v1/messages", json!({"conversation": conversation, "to": [wren, org.me_id], "text": "hi"})).await.fails(403);
    // A message that asks a closed runner's agent among others asks none of them.
    org.me.post("/v1/messages", json!({"conversation": both, "to": [fox, wren], "text": "hi both"})).await.fails(403);
    assert_eq!(org.log().await.len(), before, "nothing of a refused ask is stored");

    let asked = ann.post("/v1/messages", json!({"conversation": conversation, "to": [wren], "text": "go"})).await.ok();
    let task = opened(&asked);
    hers.post(&format!("/v1/tasks/{task}/start"), json!({"as": wren})).await.ok();
    // Saying something where the agent is asks it nothing, so anyone in the conversation may.
    org.me.post("/v1/messages", json!({"conversation": conversation, "text": "watching"})).await.ok();
    hers.post("/v1/messages", json!({"as": wren, "closes": task, "text": "done"})).await.ok();
    let read: Vec<Value> = org.log().await.into_iter().filter(|e| e["conversation"] == conversation).collect();
    assert!(read.iter().any(|e| e["kind"] == "task.started" && e["task"] == json!(task)), "everyone who could read its work still can");
    assert!(read.iter().any(|e| e["body"]["closes"] == json!(task)), "{read:?}");
}

pub async fn an_owner_opens_their_runner_to_the_org_and_closes_it_again(t: Target) {
    let org = Org::new(&t).await;
    let (ann, _) = org.person("ann").await;
    let (hers, id) = runner_of(&org, &ann, "hers").await;
    let wren = agent_on(&ann, &id, "wren").await;
    let path = format!("/v1/runners/{id}");
    // Every person the admin makes is an admin of the org, and an admin does not open someone else's machine.
    org.me.post(&path, json!({"open_to_org": true})).await.fails(403);
    hers.post(&path, json!({"open_to_org": true})).await.fails(403);
    org.me.post(&format!("/v1/runners/{}", org.runner_id), json!({"open_to_org": true})).await.fails(422);
    org.me.post(&format!("/v1/runners/{}", uuid::Uuid::new_v4()), json!({"open_to_org": true})).await.fails(404);
    org.me.post("/v1/messages", json!({"to": [wren], "text": "hi"})).await.fails(403);

    let mut watching = org.me.stream(None).await;
    let opened_up = ann.post(&path, json!({"open_to_org": true})).await.ok();
    assert_eq!((&opened_up["id"], &opened_up["open_to_org"]), (&json!(id), &json!(true)));
    let told = watching.until(|e| e["kind"] == "runner.changed" && e["body"]["open_to_org"] == true).await;
    assert_eq!(told["body"]["id"], json!(id));
    org.me.post("/v1/messages", json!({"to": [wren], "text": "hi"})).await.ok();

    // A turn asked while it was open is still someone else's once it closes: what it asks is not the owner asking.
    let owl = agent_on(&ann, &id, "owl").await;
    let theirs = opened(&org.me.post("/v1/messages", json!({"to": [wren], "text": "a long one"})).await.ok());
    hers.post("/v1/messages", json!({"as": wren, "task": theirs, "to": [owl], "text": "help"})).await.ok();
    ann.post(&path, json!({"open_to_org": false})).await.ok();
    hers.post("/v1/messages", json!({"as": wren, "task": theirs, "to": [owl], "text": "help"})).await.fails(403);
    hers.post("/v1/messages", json!({"as": wren, "closes": theirs, "to": [owl], "text": "done, owl next"})).await.fails(403);
    hers.post("/v1/messages", json!({"as": wren, "closes": theirs, "text": "done"})).await.ok();
    assert_eq!(hers.get("/v1/me").await.ok()["open_to_org"], json!(false), "a runner is told whether it is open");
    watching.until(|e| e["kind"] == "runner.changed" && e["body"]["id"] == json!(id) && e["body"]["open_to_org"] == false).await;
    org.me.post("/v1/messages", json!({"to": [wren], "text": "again"})).await.fails(403);

    let made = org.me.post("/v1/runners", json!({"name": "mine", "open_to_org": true})).await.ok();
    assert_eq!(made["open_to_org"], json!(true), "a runner can be made open");
    let kit = agent_on(&org.me, made["id"].as_str().unwrap(), "kit").await;
    ann.post("/v1/messages", json!({"to": [kit], "text": "hi"})).await.ok();
    let admin = format!("/v1/admin/orgs/{}/runners", org.id);
    org.admin().post(&admin, json!({"name": "shared", "open_to_org": true})).await.fails(422);
    assert_eq!(org.admin().post(&admin, json!({"name": "shared"})).await.ok()["open_to_org"], json!(false), "the org's own says nothing here, and everyone asks it");

    ann.post(&format!("/v1/runners/{id}/remove"), json!({})).await.ok();
    ann.post(&path, json!({"open_to_org": true})).await.fails(404);
}

pub async fn an_agent_asks_a_closed_runner_only_for_its_owner(t: Target) {
    let org = Org::new(&t).await;
    let (ann, _) = org.person("ann").await;
    let (hers, id) = runner_of(&org, &ann, "hers").await;
    let (wren, owl) = (agent_on(&ann, &id, "wren").await, agent_on(&ann, &id, "owl").await);
    let open = ann.post("/v1/runners", json!({"name": "her other", "open_to_org": true})).await.ok();
    let other = org.client(open["token"].as_str().unwrap());
    let kit = agent_on(&ann, open["id"].as_str().unwrap(), "kit").await;
    let fox = org.agent("fox").await;

    // An agent on the same closed machine asks for its owner: nobody else can have it ask.
    let sent = hers.post("/v1/messages", json!({"as": wren, "to": [owl], "text": "help me"})).await.ok();
    assert_eq!(sent["body"]["opens"][0]["assignee"], json!(owl));
    // One anyone can ask is not its owner, wherever it runs: asking through it would reach the closed machine.
    let why = org.runner.post("/v1/messages", json!({"as": fox, "to": [wren], "text": "do this"})).await.fails(403);
    assert!(why.contains("@wren runs on @ann's own computer"), "{why}");
    other.post("/v1/messages", json!({"as": kit, "to": [wren], "text": "do this"})).await.fails(403);
    // A reply that asks no one is a reply, whoever it is for.
    let task = org.ask(&kit, "hi").await;
    other.post("/v1/messages", json!({"as": kit, "closes": task, "to": [owl], "text": "done, and owl should look"})).await.fails(403);
    other.post("/v1/messages", json!({"as": kit, "closes": task, "to": [org.me_id], "text": "done"})).await.ok();
}
