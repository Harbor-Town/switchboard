//! The runner end to end: the built binary, signed in to a test switchboard, giving its agents' turns to the mock harness.

use pretty_assertions::assert_eq;
use rstest::rstest;
use serde_json::{Value, json};
use switchboard::testing::{Org, Stream};
use tokio::process::{Child, Command};

/// The runner for `org`'s runner `local`, with these flags, the mock harness typing out a word every `delay_ms`, and
/// these settings for it. It is killed when dropped.
fn runner(org: &Org, flags: &[&str], delay_ms: u64, env: &[(&str, &str)]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_runner"))
        .args(["run", "--url", org.url()])
        .args(flags)
        .env("HARBOR_RUNNER_TOKEN", &org.runner.token)
        .current_dir(std::env::temp_dir())
        .env("MOCK_DELAY_MS", delay_ms.to_string())
        .envs(env.iter().copied())
        .kill_on_drop(true)
        .spawn()
        .expect("the runner starts")
}

/// Everything on the stream about `task`, up to and including the reply that closes it.
async fn turn(stream: &mut Stream, task: &str) -> Vec<Value> {
    let mut seen = Vec::new();
    loop {
        let e = stream.next().await;
        let closes = e["kind"] == "message" && e["body"]["closes"] == task;
        if e["task"] == task || closes {
            seen.push(e);
        }
        if closes {
            return seen;
        }
    }
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events.iter().filter_map(|e| e["kind"].as_str()).filter(|k| *k != "delta").collect()
}

fn reply(events: &[Value]) -> &Value {
    &events.last().unwrap()["body"]
}

async fn ask_and_wait(org: &Org, stream: &mut Stream, agent: &str, text: &str) -> Value {
    let task = org.ask(agent, text).await;
    stream.reply_to(&task).await["body"].clone()
}

#[rstest]
#[case::tools_refused(&[], "refused", "failed")]
#[case::tools_allowed(&["--allow-tools"], "allowed", "completed")]
#[tokio::test]
async fn a_question_is_answered_with_the_harness_turn_on_the_stream(#[case] flags: &[&str], #[case] tool: &str, #[case] status: &str) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, flags, 30, &[]);
    let task = org.ask(&fox, "hello").await;
    let events = turn(&mut stream, &task).await;

    assert_eq!(kinds(&events), vec!["task.started", "step", "step", "message"]);
    assert_eq!(events[1]["body"], json!({"type": "tool_call", "id": "call-1", "title": "Look around", "kind": "read", "status": "pending"}));
    assert_eq!(events[2]["body"], json!({"type": "tool_call_update", "id": "call-1", "status": status}));
    let text = reply(&events)["text"].as_str().unwrap();
    assert_eq!(text, format!("Mock turn 1 (tool {tool}). You said: @me says: hello"));
    let typed: String = events.iter().filter(|e| e["kind"] == "delta").map(|e| e["body"]["text"].as_str().unwrap()).collect();
    assert!(!typed.is_empty() && text.starts_with(&typed), "the deltas are the reply as it was typed: {typed:?}");
    assert_eq!((reply(&events).get("stopped"), events.last().unwrap()["actor"].as_str()), (None, Some(fox.as_str())));
    assert_eq!(org.task(&task).await["state"], "closed");
}

#[tokio::test]
async fn a_question_asked_while_the_runner_was_away_is_answered_when_it_starts() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let task = org.ask(&fox, "are you there").await;
    let _runner = runner(&org, &[], 1, &[]);
    assert_eq!(stream.reply_to(&task).await["body"]["text"], "Mock turn 1 (tool refused). You said: @me says: are you there");
}

#[tokio::test]
async fn an_agent_made_while_the_runner_runs_is_hosted_and_one_changed_begins_a_new_session() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &[], 1, &[]);
    ask_and_wait(&org, &mut stream, &fox, "one").await;
    // The runner has answered, so it is following the stream: what follows reaches it live.
    let owl = org.agent("owl").await;
    assert_eq!(ask_and_wait(&org, &mut stream, &owl, "hi").await["text"], "Mock turn 1 (tool refused). You said: @me says: hi");
    assert!(ask_and_wait(&org, &mut stream, &fox, "two").await["text"].as_str().unwrap().starts_with("Mock turn 2 "), "an unchanged agent keeps its session");
    org.me.post(&format!("/v1/agents/{fox}"), json!({"instructions": "Be brief."})).await.ok();
    assert!(ask_and_wait(&org, &mut stream, &fox, "three").await["text"].as_str().unwrap().starts_with("Mock turn 1 "), "a changed agent begins again");
}

/// The switchboard lets a harness label hold a path, so an agent can name a real program. The runner must not run it.
#[tokio::test]
async fn an_agent_set_to_a_harness_the_runner_does_not_know_is_refused_and_nothing_runs() {
    let org = Org::new().await;
    let program = env!("CARGO_BIN_EXE_mock-harness");
    let fox = org.agent_with(json!({"handle": "fox", "harness": program})).await.ok()["id"].as_str().unwrap().to_owned();
    let owl = org.agent_with(json!({"handle": "owl", "harness": "mock"})).await.ok()["id"].as_str().unwrap().to_owned();
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &[], 1, &[]);

    let task = org.ask(&fox, "hello").await;
    let events = turn(&mut stream, &task).await;
    assert_eq!(kinds(&events), vec!["task.started", "message"], "no step, no delta: no harness ran");
    let text = reply(&events)["text"].as_str().unwrap();
    assert!(text.contains(&format!("the harness `{program}`, which my runner does not know")), "{text}");
    assert_eq!(org.task(&task).await["state"], "closed", "the one who asked is not left waiting");
    assert!(ask_and_wait(&org, &mut stream, &owl, "hello").await["text"].as_str().unwrap().starts_with("Mock turn 1 "), "a known label is looked up and run");
}

#[rstest]
#[case::the_harness_obeys(&[])]
#[case::the_harness_hangs(&[("MOCK_IGNORE_CANCEL", "1")])]
#[tokio::test]
async fn a_turn_asked_to_stop_closes_with_what_it_had_and_stopped(#[case] env: &[(&str, &str)]) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &[], 200, env);
    let task = org.ask(&fox, "write a long answer").await;
    stream.until(|e| e["kind"] == "delta" && e["task"] == task).await;
    org.me.post(&format!("/v1/tasks/{task}/stop"), json!({})).await.ok();

    let body = stream.reply_to(&task).await["body"].clone();
    let text = body["text"].as_str().unwrap();
    assert_eq!(body["stopped"], true);
    assert!(text.starts_with("Mock") && !text.contains("You said"), "the reply is as far as it got: {text:?}");
    // A harness that would not stop was killed, so the next turn is the first of a new one.
    let next = if env.is_empty() { "Mock turn 2 " } else { "Mock turn 1 " };
    assert!(ask_and_wait(&org, &mut stream, &fox, "again").await["text"].as_str().unwrap().starts_with(next));
}

#[tokio::test]
async fn a_task_stopped_before_its_turn_comes_is_closed_without_running() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &[], 50, &[]);
    let first = org.ask(&fox, "first").await;
    stream.until(|e| e["kind"] == "task.started" && e["task"] == first).await;
    let second = org.ask(&fox, "second").await;
    org.me.post(&format!("/v1/tasks/{second}/stop"), json!({})).await.ok();

    assert_eq!(stream.reply_to(&first).await["body"].get("stopped"), None);
    let body = stream.reply_to(&second).await["body"].clone();
    assert_eq!((&body["text"], &body["stopped"]), (&json!("(Stopped before I started.)"), &json!(true)));
    assert!(!org.log().await.iter().any(|e| e["kind"] == "task.started" && e["task"] == second), "it never started");
}

/// The runner signed in from `.harbor.json` in `dir`, as `runner run` with no flags does.
fn runner_from_file(dir: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_runner")).arg("run").current_dir(dir).env("MOCK_DELAY_MS", "1").kill_on_drop(true).spawn().expect("the runner starts")
}

/// What `harbor rotate` does for the runner: a new token, saved to the file if `save`, then the old one revoked with it.
async fn rotate(org: &Org, file: &std::path::Path, save: bool) -> String {
    let old = org.runner.get("/v1/me").await.ok()["token"]["id"].as_str().unwrap().to_owned();
    let new = org.runner.post("/v1/tokens", json!({"label": "harbor rotate"})).await.ok()["token"].as_str().unwrap().to_owned();
    if save {
        std::fs::write(file, json!({"url": org.url(), "runner_token": new}).to_string()).unwrap();
    }
    switchboard::testing::Client::new(org.url(), &new).post(&format!("/v1/tokens/{old}/revoke"), json!({})).await.ok();
    new
}

/// `harbor rotate` saves the new token, then revokes the old one. The runner's stream is closed, and it signs in again
/// with what the file now holds. If the file holds nothing new yet, it watches the file rather than giving up.
#[rstest]
#[case::saved_before_the_revoke(true)]
#[case::saved_after_the_revoke(false)]
#[tokio::test]
async fn a_runner_whose_token_is_revoked_signs_in_with_the_new_one_in_its_file(#[case] saved_first: bool) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = std::env::temp_dir().join(format!("harbor-runner-{fox}"));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(".harbor.json");
    std::fs::write(&file, json!({"url": org.url(), "runner_token": org.runner.token}).to_string()).unwrap();
    let mut stream = org.me.stream(None).await;
    let _runner = runner_from_file(&dir);
    ask_and_wait(&org, &mut stream, &fox, "one").await;

    let new = rotate(&org, &file, saved_first).await;
    let task = org.ask(&fox, "two").await;
    if !saved_first {
        assert_eq!(stream.within(std::time::Duration::from_millis(500)).await.filter(|e| e["body"]["closes"] == task), None, "no answer on a revoked token");
        std::fs::write(&file, json!({"url": org.url(), "runner_token": new}).to_string()).unwrap();
    }
    assert!(stream.reply_to(&task).await["body"]["text"].as_str().unwrap().contains("You said: @me says: two"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A token given in HARBOR_RUNNER_TOKEN cannot be replaced, so the runner stops and says so rather than retrying forever.
#[tokio::test]
async fn a_runner_given_its_token_by_variable_stops_when_it_is_revoked() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let mut runner = runner(&org, &[], 1, &[]);
    ask_and_wait(&org, &mut stream, &fox, "one").await;
    rotate(&org, std::path::Path::new("unused"), false).await;
    let status = tokio::time::timeout(switchboard::testing::PATIENCE, runner.wait()).await.expect("the runner stopped").unwrap();
    assert!(!status.success());
}

/// A turn was under way when the runner's token was revoked. Its reply is refused, and is posted once the file holds a
/// new token: the turn's work is not lost, and the one who asked is not left waiting.
#[tokio::test]
async fn a_turn_whose_token_is_revoked_midway_is_answered_once_a_new_one_is_saved() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = std::env::temp_dir().join(format!("harbor-runner-{fox}"));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(".harbor.json");
    std::fs::write(&file, json!({"url": org.url(), "runner_token": org.runner.token}).to_string()).unwrap();
    let mut stream = org.me.stream(None).await;
    let _runner = Command::new(env!("CARGO_BIN_EXE_runner")).arg("run").current_dir(&dir).env_remove("HARBOR_RUNNER_TOKEN").env("MOCK_DELAY_MS", "60").kill_on_drop(true).spawn().expect("the runner starts");

    let task = org.ask(&fox, "hello").await;
    stream.until(|e| e["kind"] == "delta" && e["task"] == task).await;
    let new = rotate(&org, &file, false).await;
    assert_eq!(stream.within(std::time::Duration::from_millis(1500)).await.filter(|e| e["body"]["closes"] == task), None, "no reply on a revoked token");
    std::fs::write(&file, json!({"url": org.url(), "runner_token": new}).to_string()).unwrap();

    assert_eq!(stream.reply_to(&task).await["body"]["text"], "Mock turn 1 (tool refused). You said: @me says: hello");
    assert_eq!(ask_and_wait(&org, &mut stream, &fox, "again").await["text"], "Mock turn 2 (tool refused). You said: @me says: again", "and the runner carries on in the same session");
    assert_eq!(org.log().await.iter().filter(|e| e["body"]["closes"] == task).count(), 1, "the reply is stored once");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A switchboard that is counting requests refuses some with 429. The runner waits as asked and sends them again, so
/// the turn is whole: started, both steps, and one reply.
#[tokio::test]
async fn a_runner_told_to_slow_down_still_answers() {
    use switchboard::limit::{Limits, Rate};
    // The runner needs a dozen requests to sign in and work one turn, so eight at once is sure to run out partway.
    let org = switchboard::testing::TestServer::with_limits(Limits { runner: Some(Rate { per_sec: 2.0, burst: 8.0 }), ..Limits::off() }).await.org("acme").await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &[], 1, &[]);
    let task = org.ask(&fox, "hello").await;
    let events = turn(&mut stream, &task).await;
    assert_eq!(kinds(&events), vec!["task.started", "step", "step", "message"]);
    assert_eq!(reply(&events)["text"], "Mock turn 1 (tool refused). You said: @me says: hello");
    assert_eq!(org.log().await.iter().filter(|e| e["body"]["closes"] == task).count(), 1);
}
