//! A task's life: open, started, stopped, closed, and who may move it. And Runners: whether one is here.

use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use crate::{Org, PATIENCE, Reply, Target, opened};

/// The runner, acting as `fox`, on the task.
async fn runner(org: &Org, fox: &str, task: &str, what: &str) -> Reply {
    org.runner.post(&format!("/v1/tasks/{task}/{what}"), json!({"as": fox})).await
}

async fn reply(org: &Org, fox: &str, task: &str, text: &str) -> Reply {
    org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "text": text})).await
}

pub async fn a_task_is_started_then_closed_by_its_reply(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    runner(&org, &fox, &task, "start").await.ok();
    assert_eq!(org.task(&task).await["state"], "running");
    let sent = reply(&org, &fox, &task, "hello").await.ok();
    let t = org.task(&task).await;
    assert_eq!((t["state"].as_str(), &t["closed_seq"]), (Some("closed"), &sent["seq"]));
    assert_eq!(sent["conversation"], t["conversation"], "a reply goes to its task's conversation");
}

pub async fn a_reply_can_close_a_task_that_was_never_started(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    reply(&org, &fox, &task, "quick").await.ok();
    assert_eq!(org.task(&task).await["state"], "closed");
}

pub async fn a_task_moves_once(t: Target) {
    // A task asked to stop before it began is not begun: its runner closes it instead.
    let cases: [(&[&str], &str); 7] = [(&["start"], "start"), (&["close"], "start"), (&["stop"], "start"), (&["close"], "close"), (&["stop"], "stop"), (&["close"], "stop"), (&["close"], "step")];
    for (before, then) in cases {
        let org = Org::new(&t).await;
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
        let r = act(then).await;
        assert_eq!(r.status, 409, "{then} after {before:?}: {}", r.body);
        assert_eq!(org.log().await.len(), seq, "{then} after {before:?}: a refused move stores nothing and uses up no seq");
    }
}

/// Only the assignee moves a task, except that anyone in the org may ask it to stop.
pub async fn only_the_assignee_starts_steps_or_closes_a_task(t: Target) {
    let org = Org::new(&t).await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let task = org.ask(&fox, "hi").await;
    runner(&org, &owl, &task, "start").await.fails(403);
    org.runner.post(&format!("/v1/tasks/{task}/steps"), json!({"as": owl, "step": {}})).await.fails(403);
    reply(&org, &owl, &task, "not mine").await.fails(403);
    org.runner.post(&format!("/v1/tasks/{task}/deltas"), json!({"as": owl, "text": "x"})).await.fails(403);
}

pub async fn anyone_in_the_org_may_ask_a_task_to_stop_and_the_assignee_then_closes_it(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (bob, _) = org.person("bob").await;
    let task = org.ask(&fox, "a long job").await;
    runner(&org, &fox, &task, "start").await.ok();
    let asked = bob.post(&format!("/v1/tasks/{task}/stop"), json!({})).await.ok();
    let t = org.task(&task).await;
    assert_eq!((t["state"].as_str(), &t["stop_seq"]), (Some("running"), &asked["seq"]), "asking is not closing");
    let inbox = org.runner.get(&format!("/v1/tasks?assignee={fox}")).await.ok();
    assert_eq!(inbox["tasks"][0]["stop_seq"], asked["seq"], "a runner that was away finds the request in the inbox");
    org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "stopped": true, "text": "as far as I got"})).await.ok();
    let closing = org.log().await.into_iter().last().unwrap();
    assert_eq!((&closing["body"]["stopped"], org.task(&task).await["state"].as_str()), (&json!(true), Some("closed")));
}

/// What an agent asks before it goes on is answered by the owner of the computer it runs on, and by nobody else.
pub async fn only_the_computers_owner_answers_what_a_turn_asks(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (bob, _) = org.person("bob").await;
    let task = org.ask(&fox, "a long job").await;
    runner(&org, &fox, &task, "start").await.ok();
    let (path, yes) = (format!("/v1/tasks/{task}/answer"), json!({"ask": "ask-1", "option": "yes"}));
    bob.post(&path, yes.clone()).await.fails(403);
    org.runner.post(&path, yes.clone()).await.fails(403);
    let mut stream = org.runner.stream(None).await;
    let stored = org.me.post(&path, yes.clone()).await.ok();
    let heard = stream.until(|e| e["kind"] == "task.answer").await;
    assert_eq!((&heard["seq"], &heard["task"], &heard["body"]), (&stored["seq"], &json!(task), &yes));
    assert_eq!(org.task(&task).await["state"], "running", "an answer moves nothing");
    reply(&org, &fox, &task, "done").await.ok();
    org.me.post(&path, yes).await.fails(409);
}

/// A clarifying question gives no leave to do anything, so whoever asked the agent answers it too.
pub async fn whoever_asked_answers_a_clarifying_question(t: Target) {
    let org = Org::new(&t).await;
    let ((bob, _), (mia, _)) = (org.person("bob").await, org.person("mia").await);
    // On a computer everyone may ask: bob asks, and it is me's.
    let shared = org.me.post("/v1/runners", json!({"name": "shared", "open_to_org": true})).await.ok();
    let runner = org.client(shared["token"].as_str().unwrap());
    let _here = runner.stream_keys_only(None).await;
    let fox = org.agent_with(json!({"handle": "fox", "runner": shared["id"]})).await.ok()["id"].clone();
    let sent = bob.post("/v1/messages", json!({"to": [fox], "text": "a long job"})).await.ok();
    let task = sent["body"]["opens"][0]["task"].as_str().unwrap();
    let path = format!("/v1/tasks/{task}/answer");
    let form = json!({"ask": "ask-1", "form": {"question_0": "Blue"}});
    mia.post(&path, form.clone()).await.fails(403);
    runner.post(&path, form.clone()).await.fails(403);
    assert_eq!(bob.post(&path, form.clone()).await.ok()["body"], form);
    org.me.post(&path, json!({"ask": "ask-1", "form": null})).await.ok();
    bob.post(&path, json!({"ask": "ask-1", "option": "yes"})).await.fails(403);
    bob.post(&path, json!({"ask": "ask-1", "option": "yes", "form": {}})).await.fails(422);
}

/// A turn that went wrong still closes its task, and the reply says it is not an answer.
pub async fn a_failed_turn_closes_its_task_with_a_reply_marked_failed(t: Target) {
    let org = Org::new(&t).await;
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
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while here(org).await[0].1 != want {
        assert!(tokio::time::Instant::now() < deadline, "local is still {}here", if want { "not " } else { "" });
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Whether a runner is connected is the one thing known about where an agent's turn will run.
pub async fn a_runner_is_here_once_its_stream_has_opened(t: Target) {
    let org = Org::new(&t).await;
    org.new_runner("spare").await;
    let never = org.me.get("/v1/runners").await.ok()["runners"].as_array().unwrap().iter().all(|r| r["last_seen_at"].is_null());
    assert_eq!((here(&org).await, never), (vec![("local".to_owned(), false), ("spare".to_owned(), false)], true), "by name, and neither has connected");
    let _stream = org.runner.stream(None).await;
    assert_eq!(here(&org).await, [("local".to_owned(), true), ("spare".to_owned(), false)]);
    let elsewhere = Org::new(&t).await;
    assert_eq!(here(&elsewhere).await, [("local".to_owned(), false)], "another space's runners are its own");
}

pub async fn a_runner_is_gone_as_soon_as_its_stream_closes(t: Target) {
    let org = Org::new(&t).await;
    let stream = org.runner.stream(None).await;
    drop(stream);
    until_here(&org, false).await;
    assert!(!org.me.get("/v1/runners").await.ok()["runners"][0]["last_seen_at"].is_null(), "when it was last here is kept");
}

/// A runner that reconnects may open its new stream before the server notices the old one is gone.
pub async fn the_end_of_an_older_stream_does_not_send_a_reconnected_runner_away(t: Target) {
    let org = Org::new(&t).await;
    let (old, new) = (org.runner.stream(None).await, org.runner.stream(None).await);
    drop(old);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(here(&org).await, [("local".to_owned(), true)]);
    drop(new);
    until_here(&org, false).await;
}

pub async fn an_inbox_holds_the_assignees_tasks_that_are_not_closed_oldest_first(t: Target) {
    let org = Org::new(&t).await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let (first, done, second) = (org.ask(&fox, "1").await, org.ask(&fox, "2").await, org.ask(&fox, "3").await);
    org.ask(&owl, "not fox's").await;
    reply(&org, &fox, &done, "ok").await.ok();
    let inbox = org.runner.get(&format!("/v1/tasks?assignee={fox}")).await.ok();
    let ids: Vec<&Value> = inbox["tasks"].as_array().unwrap().iter().map(|t| &t["id"]).collect();
    assert_eq!(ids, [&json!(first), &json!(second)]);
}

/// An agent asking another from inside its turn records whose turn it was.
pub async fn a_task_opened_from_inside_a_turn_records_its_parent(t: Target) {
    let org = Org::new(&t).await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let parent = org.ask(&fox, "ask owl").await;
    let conversation = org.me.post("/v1/conversations", json!({"title": "help", "members": [fox, owl]})).await.ok()["conversation"].clone();
    let sent = org.runner.post("/v1/messages", json!({"as": fox, "conversation": conversation, "to": [owl], "task": parent, "text": "help?"})).await.ok();
    let child = org.task(&opened(&sent)).await;
    assert_eq!((&child["parent"], &child["waiter"]), (&json!(parent), &json!(fox)));
}

/// A person posts as themself, and a runner must say which agent it posts as.
pub async fn who_a_post_is_from(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    org.me.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.fails(403);
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({})).await.fails(422);
}

pub async fn a_runner_posts_only_as_the_agents_it_hosts(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let (elsewhere, _) = org.new_runner("elsewhere").await;
    let task = org.ask(&fox, "hi").await;
    elsewhere.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.fails(403);
    elsewhere.get(&format!("/v1/agents/{fox}/startup")).await.fails(403);
}

pub async fn an_unknown_task_is_not_found(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let nothing = uuid::Uuid::now_v7();
    runner(&org, &fox, &nothing.to_string(), "start").await.fails(404);
    org.runner.post(&format!("/v1/tasks/{nothing}/deltas"), json!({"as": fox, "text": "x"})).await.fails(404);
}
