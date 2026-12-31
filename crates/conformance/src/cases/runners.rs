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
    assert_eq!(names, [("laptop", Some(org.me_id.as_str())), ("local", Some(org.me_id.as_str()))], "listed with whose it is");
    assert_eq!(all[0].get("token"), None, "the token is shown once, to its maker");
}

pub async fn a_bad_runner_is_not_made(t: Target) {
    let org = Org::new(&t).await;
    let (_, bob) = org.person("bob").await;
    org.runner.post("/v1/runners", json!({"name": "another"})).await.fails(403);
    org.me.post("/v1/runners", json!({"name": "  "})).await.fails(422);
    org.me.post("/v1/runners", json!({"name": "laptop", "days": 0})).await.fails(422);
    org.me.post("/v1/runners", json!({"name": "laptop", "owner": bob})).await.fails(422);
    assert_eq!(listed(&org.me).await.len(), 1, "only the one the space began with");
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
    // Another person's runner is not an admin's to give a token, and a runner gives none.
    let (_, hers) = runner_of(&org, &ann, "hers").await;
    org.me.post("/v1/tokens", json!({"runner": hers})).await.fails(403);
    org.runner.post("/v1/tokens", json!({"runner": id})).await.fails(403);
}

pub async fn the_admin_makes_a_runner_for_a_person(t: Target) {
    let org = Org::new(&t).await;
    let (ann, ann_id) = org.person("ann").await;
    let fox = org.agent("fox").await;
    let path = format!("/v1/admin/orgs/{}/runners", org.id);
    let made = org.admin().post(&path, json!({"name": "hers", "owner": ann_id})).await.ok();
    assert_eq!(made["owner"], json!(ann_id));
    assert_eq!(org.client(made["token"].as_str().unwrap()).get("/v1/me").await.ok()["owner"], json!(ann_id));
    ann.post(&format!("/v1/runners/{}/remove", made["id"].as_str().unwrap()), json!({})).await.ok();
    // A runner is somebody's: the admin says whose, and may make it one that person shares with the org.
    let why = org.admin().post(&path, json!({"name": "nobody's"})).await.fails(422);
    assert!(why.contains("say whose it is with `owner`"), "{why}");
    let shared = org.admin().post(&path, json!({"name": "shared", "owner": ann_id, "open_to_org": true})).await.ok();
    assert_eq!((&shared["owner"], &shared["open_to_org"]), (&json!(ann_id), &json!(true)));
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
    assert_eq!(listed(&org.me).await.iter().find(|r| r["id"] == json!(id)).unwrap()["open_to_org"], json!(false), "its owner alone asks its agents");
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

/// A runner is shared with the org or its owner's alone from when it is made, and that is never changed. Everyone
/// asks a shared one's agents, but only once the runner itself has said, opening its stream, that it keeps to API
/// keys (`keys_only`): until it does, and after it connects again without saying so, it takes asks from its owner
/// alone.
pub async fn a_runner_made_shared_takes_the_orgs_asks_once_it_keeps_to_api_keys(t: Target) {
    let org = Org::new(&t).await;
    let (ann, _) = org.person("ann").await;
    let made = ann.post("/v1/runners", json!({"name": "hers", "open_to_org": true})).await.ok();
    assert_eq!((&made["open_to_org"], &made["owner"].is_null()), (&json!(true), &false));
    let (hers, id) = (org.client(made["token"].as_str().unwrap()), made["id"].as_str().unwrap().to_owned());
    let wren = agent_on(&ann, &id, "wren").await;
    let path = format!("/v1/runners/{id}");
    let ask = async |who: &Client| who.post("/v1/messages", json!({"to": [wren], "text": "hi"})).await;
    // Shared, but the runner has not said what it runs on: an older one would run on its owner's sign-in.
    ask(&org.me).await.fails(403);
    ask(&ann).await.ok();

    let mut watching = org.me.stream(None).await;
    let changed = async |watching: &mut crate::Stream, keys_only: bool| {
        watching
            .until(|e| {
                let it = &e["body"];
                e["kind"] == "runner.changed" && it["id"] == json!(id) && it["open_to_org"] == true && it["keys_only"] == keys_only
            })
            .await
    };
    let stream = hers.stream_keys_only(None).await;
    changed(&mut watching, true).await;
    let me = hers.get("/v1/me").await.ok();
    assert_eq!((&me["open_to_org"], &me["keys_only"]), (&json!(true), &json!(true)), "a runner is told it is shared");
    let task = |sent: Value| sent["body"]["opens"][0]["task"].as_str().unwrap().to_owned();
    let start = async |task: &str| hers.post(&format!("/v1/tasks/{task}/start"), json!({"as": wren})).await;
    let theirs = task(ask(&org.me).await.ok());
    // It is what the runner said when it last connected that holds: for what was asked before it, too. An ask
    // someone else made while it kept to API keys is not started once it no longer says it does.
    drop(stream);
    let _plain = hers.stream(None).await;
    changed(&mut watching, false).await;
    ask(&org.me).await.fails(403);
    let why = start(&theirs).await.fails(403);
    assert!(why.contains("starts turns only for its owner"), "{why}");
    start(&task(ask(&ann).await.ok())).await.ok();
    // Its agents ask one another there, which is still its owner asking, and no agent on a computer of hers alone.
    let owl = agent_on(&ann, &id, "owl").await;
    let (_, own) = runner_of(&org, &ann, "her laptop").await;
    let kit = agent_on(&ann, &own, "kit").await;
    hers.post("/v1/messages", json!({"as": wren, "to": [owl], "text": "help me"})).await.ok();
    hers.post("/v1/messages", json!({"as": wren, "to": [kit], "text": "help me"})).await.fails(403);
    let _stream = hers.stream_keys_only(None).await;
    changed(&mut watching, true).await;
    start(&theirs).await.ok();
    ask(&org.me).await.ok();

    // Who is asking is looked at first: every person the admin makes is an admin of the org, and it is not theirs.
    org.me.post(&path, json!({"open_to_org": false})).await.fails(403);
    hers.post(&path, json!({"open_to_org": false})).await.fails(403);
    org.me.post(&format!("/v1/runners/{}", uuid::Uuid::new_v4()), json!({"open_to_org": true})).await.fails(404);
    // Its owner is given it as it is, and cannot take it back: nor share one that was made their own.
    assert_eq!(ann.post(&path, json!({"open_to_org": true})).await.ok()["open_to_org"], json!(true));
    ann.post(&path, json!({"open_to_org": false})).await.fails(422);
    ask(&org.me).await.ok();
    ann.post(&format!("/v1/runners/{own}"), json!({"open_to_org": true})).await.fails(422);
    assert_eq!(listed(&ann).await.iter().find(|r| r["id"] == json!(own)).unwrap()["open_to_org"], json!(false));

    // A code makes one shared too, and a runner is its owner's alone unless that was asked for.
    assert_eq!(org.me.post("/v1/enrolments", json!({"name": "desk", "open_to_org": true})).await.ok()["open_to_org"], json!(true));
    assert_eq!(org.me.post("/v1/runners", json!({"name": "my own"})).await.ok()["open_to_org"], json!(false));

    ann.post(&format!("/v1/runners/{id}/remove"), json!({})).await.ok();
    ann.post(&path, json!({"open_to_org": true})).await.fails(404);
}

pub async fn an_agent_asks_a_closed_runner_only_for_its_owner(t: Target) {
    let org = Org::new(&t).await;
    let (ann, _) = org.person("ann").await;
    let (hers, id) = runner_of(&org, &ann, "hers").await;
    let (wren, owl) = (agent_on(&ann, &id, "wren").await, agent_on(&ann, &id, "owl").await);
    let (other, other_id) = runner_of(&org, &ann, "her other").await;
    let kit = agent_on(&ann, &other_id, "kit").await;
    let fox = org.agent("fox").await;

    // An agent on the same machine asks for its owner: nobody else can have it ask.
    let sent = hers.post("/v1/messages", json!({"as": wren, "to": [owl], "text": "help me"})).await.ok();
    assert_eq!(sent["body"]["opens"][0]["assignee"], json!(owl));
    // So does one on another machine of the same person's.
    let sent = other.post("/v1/messages", json!({"as": kit, "to": [wren], "text": "do this"})).await.ok();
    assert_eq!(sent["body"]["opens"][0]["assignee"], json!(wren));
    // One on someone else's machine asks for them, and they are not its owner.
    let why = org.runner.post("/v1/messages", json!({"as": fox, "to": [wren], "text": "do this"})).await.fails(403);
    assert!(why.contains("@wren runs on @ann's own computer"), "{why}");
    // A reply that asks no one is a reply, whoever it is for.
    let task = org.ask(&fox, "hi").await;
    org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "to": [owl], "text": "done, and owl should look"})).await.fails(403);
    org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "to": [org.me_id], "text": "done"})).await.ok();
}
