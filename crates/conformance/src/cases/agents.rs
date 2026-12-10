//! People, agents, conversations, and The directory: making and changing agents.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use crate::{Org, Target};

pub async fn an_agent_is_owned_by_its_maker_and_hosted_by_the_runner_named(t: Target) {
    let org = Org::new(&t).await;
    let made = org.agent_with(json!({"handle": "fox", "harness": "claude", "model": "opus"})).await.ok();
    assert_eq!((&made["kind"], &made["owner"], &made["runner"]), (&json!("agent"), &json!(org.me_id), &json!(org.runner_id)));
    assert_eq!((&made["harness"], &made["model"]), (&json!("claude"), &json!("opus")));
    let changed = org.log().await.into_iter().last().unwrap();
    assert_eq!((&changed["kind"], &changed["body"]["handle"]), (&json!("actor.changed"), &json!("fox")), "the org hears of it on the stream");
    assert_eq!((&changed["actor"], changed.get("conversation").filter(|c| !c.is_null())), (&json!(org.me_id), None));
}

pub async fn a_bad_agent_is_not_made(t: Target) {
    let cases: [(&str, Value, u16); 4] = [
        ("a handle with a capital", json!({"handle": "Fox"}), 422),
        ("a command for a harness", json!({"handle": "fox", "harness": "sh -c id"}), 422),
        ("a runner by name", json!({"handle": "fox", "runner": "local"}), 422),
        ("no such runner", json!({"handle": "fox", "runner": uuid::Uuid::new_v4()}), 404),
    ];
    for (what, fields, status) in cases {
        let org = Org::new(&t).await;
        let r = org.agent_with(fields).await;
        assert_eq!(r.status, status, "{what}: {}", r.body);
        assert_eq!(org.me.get("/v1/directory").await.ok()["actors"].as_array().unwrap().len(), 1, "{what}: only me");
    }
}

pub async fn a_handle_is_taken_once_per_org(t: Target) {
    let org = Org::new(&t).await;
    org.agent("fox").await;
    org.agent_with(json!({"handle": "fox"})).await.fails(409);
    org.agent_with(json!({"handle": "me"})).await.fails(409);
    Org::new(&t).await.agent("fox").await;
}

pub async fn a_runner_cannot_make_an_agent(t: Target) {
    let org = Org::new(&t).await;
    org.runner.post("/v1/agents", json!({"handle": "fox", "name": "Fox", "runner": org.runner_id})).await.fails(403);
}

pub async fn an_agent_is_renamed_and_keeps_its_id(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    let a = org.me.post(&format!("/v1/agents/{fox}"), json!({"handle": "otter", "name": "Otter"})).await.ok();
    assert_eq!((&a["id"], &a["handle"]), (&json!(fox), &json!("otter")));
    assert_eq!(org.task(&task).await["assignee"], fox, "what pointed at it still does");
    let dir = org.me.get("/v1/directory").await.ok();
    assert!(dir["actors"].as_array().unwrap().iter().any(|a| a["handle"] == "otter"), "the directory is not stale: {dir}");
    let changed = org.log().await.into_iter().last().unwrap();
    assert_eq!((&changed["kind"], &changed["body"]["id"], &changed["body"]["handle"]), (&json!("actor.changed"), &json!(fox), &json!("otter")));
}

pub async fn an_empty_harness_or_model_leaves_the_choice_to_the_runner_again(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent_with(json!({"handle": "fox", "harness": "claude", "model": "opus"})).await.ok()["id"].as_str().unwrap().to_owned();
    let a = org.me.post(&format!("/v1/agents/{fox}"), json!({"harness": "", "model": ""})).await.ok();
    assert_eq!((a.get("harness"), a.get("model")), (None, None), "left out when not set");
    let startup = org.runner.get(&format!("/v1/agents/{fox}/startup")).await.ok();
    assert_eq!((&startup["harness"], &startup["model"]), (&json!(null), &json!(null)));
}

pub async fn startup_gives_the_runner_the_instructions_the_directory_does_not_show(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent_with(json!({"handle": "fox", "instructions": "Be brief."})).await.ok()["id"].as_str().unwrap().to_owned();
    assert_eq!(org.runner.get(&format!("/v1/agents/{fox}/startup")).await.ok()["instructions"], "Be brief.");
    let dir = org.me.get("/v1/directory").await.ok().to_string();
    assert!(!dir.contains("Be brief."), "instructions are for the runner, not the org: {dir}");
    let log = serde_json::to_string(&org.log().await).unwrap();
    assert!(!log.contains("Be brief."), "nor the log: {log}");
}

pub async fn a_bad_change_changes_nothing_and_uses_no_seq(t: Target) {
    let cases: [(&str, Value, u16); 4] = [
        ("nothing to change", json!({}), 422),
        ("a handle with a space", json!({"handle": "no spaces"}), 422),
        ("a command for a model", json!({"model": "$(id)"}), 422),
        ("a handle taken", json!({"handle": "owl"}), 409),
    ];
    for (what, change, status) in cases {
        let org = Org::new(&t).await;
        let fox = org.agent("fox").await;
        org.agent("owl").await;
        let seq = org.log().await.len();
        let r = org.me.post(&format!("/v1/agents/{fox}"), change).await;
        assert_eq!(r.status, status, "{what}: {}", r.body);
        assert_eq!(org.log().await.len(), seq, "{what}: nothing was stored");
        assert_eq!(org.me.post("/v1/messages", json!({"to": [fox], "text": "hi"})).await.ok()["seq"], seq as i64 + 1, "{what}: no seq was skipped");
    }
}

pub async fn only_the_owner_changes_an_agent(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (bob, bob_id) = org.person("bob").await;
    bob.post(&format!("/v1/agents/{fox}"), json!({"name": "Mine"})).await.fails(403);
    org.me.post(&format!("/v1/agents/{bob_id}"), json!({"name": "Bob"})).await.fails(404);
    org.runner.post(&format!("/v1/agents/{fox}"), json!({"name": "Mine"})).await.fails(403);
}

pub async fn only_a_runners_owner_puts_an_agent_on_it(t: Target) {
    let org = Org::new(&t).await;
    let (ann, ann_id) = org.person("ann").await;
    let hers = ann.post("/v1/runners", json!({"name": "hers"})).await.ok()["id"].as_str().unwrap().to_owned();
    // `me` is an admin of the org, and still does not decide what runs on her machine.
    org.agent_with(json!({"handle": "fox", "runner": hers})).await.fails(403);
    let fox = ann.post("/v1/agents", json!({"handle": "fox", "name": "Fox", "runner": hers})).await.ok();
    assert_eq!((&fox["owner"], &fox["runner"]), (&json!(ann_id), &json!(hers)));
    // Nor what it is asked to do there, unless she opens it: see the runners' cases.
    org.me.post("/v1/messages", json!({"to": [fox["id"]], "text": "hi"})).await.fails(403);
}

pub async fn everyone_puts_agents_on_the_orgs_own_runner(t: Target) {
    let org = Org::new(&t).await;
    let (ann, ann_id) = org.person("ann").await;
    org.me.put(&format!("/v1/people/{ann_id}/role"), json!({"role": "member"})).await.ok();
    // The org's own runner has no owner and nobody's files: a member, not only an admin, puts agents on it, many.
    for handle in ["otter", "seal", "heron"] {
        let made = ann.post("/v1/agents", json!({"handle": handle, "name": handle, "runner": org.runner_id})).await.ok();
        assert_eq!((&made["owner"], &made["runner"]), (&json!(ann_id), &json!(org.runner_id)));
    }
    // And moves one there from a runner of her own.
    let hers = ann.post("/v1/runners", json!({"name": "hers"})).await.ok()["id"].as_str().unwrap().to_owned();
    let mink = ann.post("/v1/agents", json!({"handle": "mink", "name": "Mink", "runner": hers})).await.ok()["id"].as_str().unwrap().to_owned();
    assert_eq!(ann.post(&format!("/v1/agents/{mink}"), json!({"runner": org.runner_id})).await.ok()["runner"], json!(org.runner_id));
    // Filling it is not running it: a member does not remove the org's runner, and a runner puts no agent anywhere.
    ann.post(&format!("/v1/runners/{}/remove", org.runner_id), json!({})).await.fails(403);
    org.runner.post("/v1/agents", json!({"handle": "stoat", "name": "Stoat", "runner": org.runner_id})).await.fails(403);
}

pub async fn an_agent_moves_to_another_runner_its_owner_may_use(t: Target) {
    let org = Org::new(&t).await;
    let (ann, _) = org.person("ann").await;
    let hers = ann.post("/v1/runners", json!({"name": "hers"})).await.ok()["id"].as_str().unwrap().to_owned();
    let mine = org.me.post("/v1/runners", json!({"name": "mine"})).await.ok();
    let (mine_id, mine) = (mine["id"].as_str().unwrap().to_owned(), org.client(mine["token"].as_str().unwrap()));
    let fox = org.agent("fox").await;
    let path = format!("/v1/agents/{fox}");
    org.me.post(&path, json!({"runner": hers})).await.fails(403);
    org.me.post(&path, json!({"runner": uuid::Uuid::new_v4()})).await.fails(404);
    org.me.post(&path, json!({"runner": "mine"})).await.fails(422);
    let mut old = org.runner.stream(None).await;
    let mut new = mine.stream(None).await;
    let moved = org.me.post(&path, json!({"runner": mine_id})).await.ok();
    assert_eq!((&moved["id"], &moved["runner"]), (&json!(fox), &json!(mine_id)));
    for s in [&mut old, &mut new] {
        assert_eq!(s.until(|e| e["kind"] == "actor.changed").await["body"]["runner"], json!(mine_id), "both runners hear of the move");
    }
    let hosted = |me: Value| me["agents"].as_array().unwrap().len();
    assert_eq!((hosted(org.runner.get("/v1/me").await.ok()), hosted(mine.get("/v1/me").await.ok())), (0, 1));
    let task = org.ask(&fox, "hi").await;
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.fails(403);
    mine.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    // A runner that was removed takes no agent, and one left on it moves away.
    org.me.post(&format!("/v1/runners/{mine_id}/remove"), json!({})).await.ok();
    org.me.post(&path, json!({"runner": mine_id})).await.fails(404);
    assert_eq!(org.me.post(&path, json!({"runner": org.runner_id})).await.ok()["runner"], json!(org.runner_id));
}
