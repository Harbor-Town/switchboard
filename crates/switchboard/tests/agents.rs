//! Making and changing agents, and what every instance knows about them.

use pretty_assertions::assert_eq;
use rstest::rstest;
use serde_json::json;
use switchboard::testing::{Client, Org};

#[tokio::test]
async fn an_agent_is_owned_by_its_maker_and_hosted_by_the_runner_named() {
    let org = Org::new().await;
    let made = org.agent_with(json!({"handle": "fox", "harness": "claude", "model": "opus"})).await.ok();
    assert_eq!((&made["kind"], &made["owner"], &made["runner"]), (&json!("agent"), &json!(org.me_id), &json!(org.runner_id)));
    assert_eq!((&made["harness"], &made["model"]), (&json!("claude"), &json!("opus")));
    let changed = org.log().await.into_iter().last().unwrap();
    assert_eq!((&changed["kind"], &changed["body"]["handle"]), (&json!("actor.changed"), &json!("fox")), "the org hears of it on the stream");
}

#[rstest]
#[case::bad_handle(json!({"handle": "Fox"}), 422, "cannot be a handle")]
#[case::a_command_for_a_harness(json!({"handle": "fox", "harness": "sh -c id"}), 422, "cannot be a harness")]
#[case::runner_by_name(json!({"handle": "fox", "runner": "local"}), 422, "is not an id")]
#[case::no_such_runner(json!({"handle": "fox", "runner": uuid::Uuid::now_v7()}), 404, "no runner here")]
#[tokio::test]
async fn a_bad_agent_is_not_made(#[case] fields: serde_json::Value, #[case] status: u16, #[case] why: &str) {
    let org = Org::new().await;
    let got = org.agent_with(fields).await.fails(status);
    assert!(got.contains(why), "{got}");
    assert_eq!(org.me.get("/v1/directory").await.ok()["actors"].as_array().unwrap().len(), 1, "only me");
}

#[tokio::test]
async fn a_handle_is_taken_once_per_org() {
    let org = Org::new().await;
    org.agent("fox").await;
    assert_eq!(org.agent_with(json!({"handle": "fox"})).await.fails(409), "that already exists");
    org.server.org("globex").await.agent("fox").await;
}

#[tokio::test]
async fn a_runner_cannot_make_an_agent() {
    let org = Org::new().await;
    let r = org.runner.post("/v1/agents", json!({"handle": "fox", "name": "Fox", "runner": org.runner_id})).await;
    assert_eq!(r.fails(403), "an agent is made by the person who will own it");
}

#[tokio::test]
async fn an_agent_is_renamed_and_keeps_its_id() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    let a = org.me.post(&format!("/v1/agents/{fox}"), json!({"handle": "otter", "name": "Otter"})).await.ok();
    assert_eq!((&a["id"], &a["handle"]), (&json!(fox), &json!("otter")));
    assert_eq!(org.task(&task).await["owner"], fox, "what pointed at it still does");
    let dir = org.me.get("/v1/directory").await.ok();
    assert!(dir["actors"].as_array().unwrap().iter().any(|a| a["handle"] == "otter"), "the directory is not stale: {dir}");
}

#[tokio::test]
async fn an_empty_harness_or_model_leaves_the_choice_to_the_runner_again() {
    let org = Org::new().await;
    let fox = org.agent_with(json!({"handle": "fox", "harness": "claude", "model": "opus"})).await.ok()["id"].clone();
    let a = org.me.post(&format!("/v1/agents/{}", fox.as_str().unwrap()), json!({"harness": "", "model": ""})).await.ok();
    assert_eq!((a.get("harness"), a.get("model")), (None, None));
    let startup = org.runner.get(&format!("/v1/agents/{}/startup", fox.as_str().unwrap())).await.ok();
    assert_eq!((&startup["harness"], &startup["model"]), (&json!(null), &json!(null)));
}

#[tokio::test]
async fn startup_gives_the_runner_the_instructions_the_directory_does_not_show() {
    let org = Org::new().await;
    let fox = org.agent_with(json!({"handle": "fox", "instructions": "Be brief."})).await.ok()["id"].as_str().unwrap().to_owned();
    assert_eq!(org.runner.get(&format!("/v1/agents/{fox}/startup")).await.ok()["instructions"], "Be brief.");
    let dir = org.me.get("/v1/directory").await.ok().to_string();
    assert!(!dir.contains("Be brief."), "instructions are for the runner, not the org: {dir}");
}

#[rstest]
#[case::nothing_to_change(json!({}), 422, "say what to change")]
#[case::bad_handle(json!({"handle": "no spaces"}), 422, "cannot be a handle")]
#[case::bad_model(json!({"model": "$(id)"}), 422, "cannot be a model")]
#[case::taken_handle(json!({"handle": "owl"}), 409, "that already exists")]
#[tokio::test]
async fn a_bad_change_changes_nothing_and_uses_no_seq(#[case] change: serde_json::Value, #[case] status: u16, #[case] why: &str) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    org.agent("owl").await;
    let seq = org.log().await.len();
    let got = org.me.post(&format!("/v1/agents/{fox}"), change).await.fails(status);
    assert!(got.contains(why), "{got}");
    assert_eq!(org.log().await.len(), seq);
    assert_eq!(org.me.post("/v1/messages", json!({"to": [fox], "text": "hi"})).await.ok()["seq"], seq as i64 + 1, "no seq was skipped");
}

#[tokio::test]
async fn only_the_owner_changes_an_agent() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let (bob, bob_id) = org.person("bob").await;
    assert_eq!(bob.post(&format!("/v1/agents/{fox}"), json!({"name": "Mine"})).await.fails(403), "only the agent's owner can change it");
    assert!(org.me.post(&format!("/v1/agents/{bob_id}"), json!({"name": "Bob"})).await.fails(404).contains("no agent here"), "a person is not an agent");
    assert_eq!(org.runner.post(&format!("/v1/agents/{fox}"), json!({"name": "Mine"})).await.fails(403), "an agent is changed by the person who owns it");
}

/// Two instances behind a balancer: an agent made on one is known at once on the other, and so is a rename.
#[tokio::test]
async fn another_instance_knows_a_new_or_renamed_agent() {
    let org = Org::new().await;
    let other = Client::new(&org.server.another().await, &org.me.token);
    other.get("/v1/directory").await.ok();
    let fox = org.agent("fox").await;
    other.post("/v1/messages", json!({"to": [fox], "text": "hi"})).await.ok();
    org.me.post(&format!("/v1/agents/{fox}"), json!({"handle": "otter"})).await.ok();
    let seen = tokio::time::timeout(switchboard::testing::PATIENCE, async {
        loop {
            let dir = other.get("/v1/directory").await.ok();
            if dir["actors"].as_array().unwrap().iter().any(|a| a["handle"] == "otter") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
    seen.await.expect("the other instance heard of the rename");
}
