//! A task's life: open, started, stopped, closed, and who may move it.

use pretty_assertions::assert_eq;
use rstest::rstest;
use serde_json::{Value, json};
use std::time::Duration;

use switchboard::limit::Limits;
use switchboard::testing::{Org, TestServer, opened};

/// The runner, acting as `fox`, on the task.
async fn runner(org: &Org, fox: &str, task: &str, what: &str) -> switchboard::testing::Reply {
    org.runner.post(&format!("/v1/tasks/{task}/{what}"), json!({"as": fox})).await
}

async fn reply(org: &Org, fox: &str, task: &str, text: &str) -> switchboard::testing::Reply {
    org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "text": text})).await
}

#[tokio::test]
async fn a_task_is_started_then_closed_by_its_reply() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    runner(&org, &fox, &task, "start").await.ok();
    assert_eq!(org.task(&task).await["state"], "running");
    let sent = reply(&org, &fox, &task, "hello").await.ok();
    let t = org.task(&task).await;
    assert_eq!((t["state"].as_str(), &t["closed_seq"]), (Some("closed"), &sent["seq"]));
    assert_eq!(sent["conversation"], t["conversation"], "a reply goes to its task's conversation");
}

#[tokio::test]
async fn a_reply_can_close_a_task_that_was_never_started() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    reply(&org, &fox, &task, "quick").await.ok();
    assert_eq!(org.task(&task).await["state"], "closed");
}

#[rstest]
#[case::started_twice(&["start"], "start", 409, "the task was already started")]
#[case::started_after_closing(&["close"], "start", 409, "the task is already closed")]
#[case::closed_twice(&["close"], "close", 409, "the task is already closed")]
#[case::stopped_twice(&["stop"], "stop", 409, "the task was already asked to stop")]
#[case::stopped_after_closing(&["close"], "stop", 409, "the task is already closed")]
#[case::stepped_after_closing(&["close"], "step", 409, "the task is already closed")]
#[tokio::test]
async fn a_task_moves_once(#[case] before: &[&str], #[case] then: &str, #[case] status: u16, #[case] why: &str) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    let act = async |what: &str| match what {
        "close" => reply(&org, &fox, &task, "done").await,
        "stop" => org.me.post(&format!("/v1/tasks/{task}/stop"), json!({})).await,
        "step" => org.runner.post(&format!("/v1/tasks/{task}/steps"), json!({"as": fox, "step": {"title": "read"}})).await,
        _ => runner(&org, &fox, &task, what).await,
    };
    for b in before {
        act(b).await.ok();
    }
    let seq = org.log().await.len();
    assert_eq!(act(then).await.fails(status), why);
    assert_eq!(org.log().await.len(), seq, "a refused move stores nothing and uses up no seq");
}

/// Only the owner moves a task, except that anyone in the org may ask it to stop.
#[tokio::test]
async fn only_the_owner_starts_steps_or_closes_a_task() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let task = org.ask(&fox, "hi").await;
    assert_eq!(runner(&org, &owl, &task, "start").await.fails(403), "only the task's owner can act on it");
    let step = org.runner.post(&format!("/v1/tasks/{task}/steps"), json!({"as": owl, "step": {}})).await;
    assert_eq!(step.fails(403), "only the task's owner can act on it");
    assert_eq!(reply(&org, &owl, &task, "not mine").await.fails(403), "only the task's owner can act on it");
    let delta = org.runner.post(&format!("/v1/tasks/{task}/deltas"), json!({"as": owl, "text": "x"})).await;
    assert_eq!(delta.fails(403), "only the task's owner can act on it");
}

#[tokio::test]
async fn anyone_in_the_org_may_ask_a_task_to_stop_and_the_owner_then_closes_it() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let (bob, _) = org.person("bob").await;
    let task = org.ask(&fox, "a long job").await;
    runner(&org, &fox, &task, "start").await.ok();
    let asked = bob.post(&format!("/v1/tasks/{task}/stop"), json!({})).await.ok();
    let t = org.task(&task).await;
    assert_eq!((t["state"].as_str(), &t["stop_seq"]), (Some("running"), &asked["seq"]), "asking is not closing");
    let inbox = org.runner.get(&format!("/v1/tasks?owner={fox}")).await.ok();
    assert_eq!(inbox["tasks"][0]["stop_seq"], asked["seq"], "a runner that was away finds the request in the inbox");
    org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "stopped": true, "text": "as far as I got"})).await.ok();
    let closing = org.log().await.into_iter().last().unwrap();
    assert_eq!((&closing["body"]["stopped"], org.task(&task).await["state"].as_str()), (&json!(true), Some("closed")));
}

/// A turn that went wrong still closes its task, and the reply says it is not an answer.
#[tokio::test]
async fn a_failed_turn_closes_its_task_with_a_reply_marked_failed() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hello").await;
    org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "failed": true, "text": "the harness would not start"})).await.ok();
    let closing = org.log().await.into_iter().last().unwrap();
    assert_eq!((&closing["body"]["failed"], org.task(&task).await["state"].as_str()), (&json!(true), Some("closed")));
    let answered = org.ask(&fox, "again").await;
    reply(&org, &fox, &answered, "hi").await.ok();
    assert!(org.log().await.into_iter().last().unwrap()["body"].get("failed").is_none(), "an answer carries no flag");
}

/// Each runner by name, and whether it is here.
async fn here(org: &Org) -> Vec<(String, bool)> {
    org.me.get("/v1/runners").await.ok()["runners"].as_array().unwrap().iter().map(|r| (r["name"].as_str().unwrap().to_owned(), r["here"] == true)).collect()
}

/// Wait until `local` is here, or is not.
async fn until_here(org: &Org, want: bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while here(org).await[0].1 != want {
        assert!(tokio::time::Instant::now() < deadline, "local is still {}here", if want { "not " } else { "" });
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A server that pings every 100 ms, so a stream that answers nothing is closed within 250 ms.
async fn pinging() -> Org {
    TestServer::with_limits(Limits { ping: Duration::from_millis(100), ..Limits::off() }).await.org("acme").await
}

/// Whether a runner is connected is the one thing known about where an agent's turn will run.
#[tokio::test]
async fn a_runner_is_here_once_its_stream_has_opened() {
    let org = Org::new().await;
    org.new_runner("spare").await;
    let never = org.me.get("/v1/runners").await.ok()["runners"].as_array().unwrap().iter().all(|r| r["last_seen_at"].is_null());
    assert_eq!((here(&org).await, never), (vec![("local".to_owned(), false), ("spare".to_owned(), false)], true), "by name, and neither has connected");
    let _stream = org.runner.stream(None).await;
    assert_eq!(here(&org).await, [("local".to_owned(), true), ("spare".to_owned(), false)]);
    let elsewhere = org.server.org("globex").await;
    assert_eq!(here(&elsewhere).await, [("local".to_owned(), false)], "another org's runners are its own");
}

#[tokio::test]
async fn a_runner_is_gone_as_soon_as_its_stream_closes() {
    let org = Org::new().await;
    let stream = org.runner.stream(None).await;
    drop(stream);
    until_here(&org, false).await;
    assert!(!org.me.get("/v1/runners").await.ok()["runners"][0]["last_seen_at"].is_null(), "when it was last here is kept");
}

/// A runner that reconnects may open its new stream before the server notices the old one is gone.
#[tokio::test]
async fn the_end_of_an_older_stream_does_not_send_a_reconnected_runner_away() {
    let org = Org::new().await;
    let (old, new) = (org.runner.stream(None).await, org.runner.stream(None).await);
    drop(old);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(here(&org).await, [("local".to_owned(), true)]);
    drop(new);
    until_here(&org, false).await;
}

/// Such as a machine that lost power: nothing says the stream ended, and nothing answers on it.
#[tokio::test]
async fn a_stream_that_answers_nothing_is_closed_and_its_runner_is_gone() {
    let org = pinging().await;
    let _unread = org.runner.stream(None).await;
    until_here(&org, false).await;
}

#[tokio::test]
async fn a_quiet_stream_that_answers_its_pings_stays_open() {
    let org = pinging().await;
    let fox = org.agent("fox").await;
    let mut stream = org.runner.stream(None).await;
    assert_eq!(stream.next().await["kind"], "runner.changed", "its own arrival is the only thing announced");
    assert_eq!(stream.within(Duration::from_millis(600)).await, None, "nothing happens for longer than a stream may be silent");
    assert_eq!(here(&org).await, [("local".to_owned(), true)]);
    let task = org.ask(&fox, "still there?").await;
    assert_eq!(opened(&stream.next().await), task);
}

#[tokio::test]
async fn an_inbox_holds_the_owners_tasks_that_are_not_closed_oldest_first() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let (first, done, second) = (org.ask(&fox, "1").await, org.ask(&fox, "2").await, org.ask(&fox, "3").await);
    org.ask(&owl, "not fox's").await;
    reply(&org, &fox, &done, "ok").await.ok();
    let inbox = org.runner.get(&format!("/v1/tasks?owner={fox}")).await.ok();
    let ids: Vec<&Value> = inbox["tasks"].as_array().unwrap().iter().map(|t| &t["id"]).collect();
    assert_eq!(ids, [&json!(first), &json!(second)]);
}

/// An agent asking another from inside its turn records whose turn it was.
#[tokio::test]
async fn a_task_opened_from_inside_a_turn_records_its_parent() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let parent = org.ask(&fox, "ask owl").await;
    let conversation = org.me.post("/v1/conversations", json!({"title": "help", "members": [fox, owl]})).await.ok()["conversation"].clone();
    let sent = org.runner.post("/v1/messages", json!({"as": fox, "conversation": conversation, "to": [owl], "task": parent, "text": "help?"})).await.ok();
    let child = org.task(&opened(&sent)).await;
    assert_eq!((&child["parent"], &child["waiter"]), (&json!(parent), &json!(fox)));
}

#[rstest]
#[case::person_as_someone(true, Some("agent"), 403, "a person posts as themself")]
#[case::runner_as_no_one(false, None, 422, "a runner must say which agent it posts as")]
#[tokio::test]
async fn who_a_post_is_from(#[case] person: bool, #[case] as_: Option<&str>, #[case] status: u16, #[case] why: &str) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    let caller = if person { &org.me } else { &org.runner };
    let body = match as_ {
        Some(_) => json!({"as": fox}),
        None => json!({}),
    };
    assert_eq!(caller.post(&format!("/v1/tasks/{task}/start"), body).await.fails(status), why);
}

#[tokio::test]
async fn a_runner_posts_only_as_the_agents_it_hosts() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let (elsewhere, _) = org.new_runner("elsewhere").await;
    let task = org.ask(&fox, "hi").await;
    assert_eq!(elsewhere.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.fails(403), "this runner does not host that agent");
    assert_eq!(elsewhere.get(&format!("/v1/agents/{fox}/startup")).await.fails(403), "this runner does not host that agent");
}

#[tokio::test]
async fn an_unknown_task_is_not_found() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let nothing = uuid::Uuid::now_v7();
    assert_eq!(runner(&org, &fox, &nothing.to_string(), "start").await.fails(404), "no such task");
    assert_eq!(org.runner.post(&format!("/v1/tasks/{nothing}/deltas"), json!({"as": fox, "text": "x"})).await.fails(404), "no such task");
}
