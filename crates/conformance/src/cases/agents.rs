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
    assert_eq!(org.task(&task).await["owner"], fox, "what pointed at it still does");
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
