//! The stream: hello, the backlog after a seq, then live events in order.

use futures_util::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::json;

use crate::{Client, Org, Target};

pub async fn a_stream_from_now_says_hello_with_the_orgs_seq_and_then_only_whats_new(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    org.say(&fox, "before").await;
    let mut s = org.me.stream(None).await;
    assert_eq!(s.hello, org.log().await.len() as i64);
    let sent = org.say(&fox, "after").await;
    assert_eq!(s.next().await, sent, "the live frame is the stored event");
}

pub async fn a_stream_from_a_seq_replays_everything_after_it_then_goes_live(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    for i in 0..5 {
        org.say(&fox, &i.to_string()).await;
    }
    let log = org.log().await;
    let mut s = org.me.stream(Some(2)).await;
    for want in &log[2..] {
        assert_eq!(&s.next().await, want);
    }
    let live = org.say(&fox, "live").await;
    assert_eq!(s.next().await, live, "nothing was sent twice between the backlog and live");
}

/// More than a server is likely to read in one go. Spread over a dozen people so a server with per-person limits
/// takes it at once, rather than over a minute.
pub async fn a_long_backlog_arrives_whole_and_in_order(t: Target) {
    let org = Org::new(&t).await;
    let mut people = Vec::new();
    for i in 0..12 {
        people.push(org.person(&format!("p{i}")).await);
    }
    let ids: Vec<&String> = people.iter().map(|(_, id)| id).collect();
    let plan = org.me.post("/v1/conversations", json!({"title": "backlog", "members": ids})).await.ok()["conversation"].clone();
    let posts = people.iter().flat_map(|(who, _)| (0..50).map(move |i| (who, i))).map(|(who, i)| {
        let plan = plan.clone();
        async move { who.post("/v1/messages", json!({"conversation": plan, "text": format!("{i}")})).await.ok() }
    });
    futures_util::stream::iter(posts).buffer_unordered(32).collect::<Vec<_>>().await;
    let mut s = org.me.stream(Some(0)).await;
    assert!(s.hello > 600, "{}", s.hello);
    let mut got = Vec::new();
    for _ in 0..s.hello {
        got.push(s.next().await["seq"].as_i64().unwrap());
    }
    assert_eq!(got, (1..=s.hello).collect::<Vec<_>>());
}

pub async fn deltas_are_pushed_live_without_a_seq_and_never_stored(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    let mut s = org.me.stream(None).await;
    org.runner.post(&format!("/v1/tasks/{task}/deltas"), json!({"as": fox, "text": "hel"})).await.ok();
    let d = s.next().await;
    assert_eq!((&d["kind"], &d["task"], &d["body"]["text"], d.get("seq")), (&json!("delta"), &json!(task), &json!("hel"), None));
    assert!(org.log().await.iter().all(|e| e["kind"] != "delta"));
    let mut late = org.me.stream(Some(0)).await;
    let mut replayed = Vec::new();
    for _ in 0..late.hello {
        replayed.push(late.next().await["kind"].clone());
    }
    assert!(!replayed.contains(&json!("delta")), "a stream opened later replays no deltas");
}

pub async fn steps_are_stored_and_streamed_on_their_task(t: Target) {
    let org = Org::new(&t).await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hi").await;
    let mut s = org.me.stream(None).await;
    let step = org.runner.post(&format!("/v1/tasks/{task}/steps"), json!({"as": fox, "step": {"title": "Read README.md", "status": "done"}})).await.ok();
    let got = s.next().await;
    assert_eq!(got, step);
    assert_eq!((&got["kind"], &got["task"], &got["body"]["title"]), (&json!("step"), &json!(task), &json!("Read README.md")));
}

pub async fn an_org_streams_only_its_own_events(t: Target) {
    let org = Org::new(&t).await;
    let other = Org::new(&t).await;
    let (fox, theirs) = (org.agent("fox").await, other.agent("fox").await);
    let mut s = org.me.stream(None).await;
    other.say(&theirs, "not for this org").await;
    let mine = org.say(&fox, "for this org").await;
    assert_eq!(s.next().await, mine);
}

pub async fn a_stream_needs_a_token(t: Target) {
    assert_eq!(Client::new(&t.url, "harbor_nope").try_stream(None).await.err(), Some(401));
}

/// A runner's coming and going is pushed to every open stream, so no client polls the listing. The frame is not
/// stored: it has no seq and a stream opened later does not replay it.
pub async fn a_runner_coming_and_going_is_announced_on_the_stream(t: Target) {
    let org = Org::new(&t).await;
    let mut s = org.me.stream(None).await;
    let runner_stream = org.runner.stream(None).await;
    // A runner is also announced when it is made, not yet here.
    let came = s.until(|e| e["kind"] == "runner.changed" && e["body"]["here"] == true).await;
    assert_eq!((&came["body"]["name"], &came["body"]["here"]), (&json!("local"), &json!(true)));
    assert_eq!(came.get("seq"), None, "pushed like a delta, never stored");
    drop(runner_stream);
    let went = s.until(|e| e["kind"] == "runner.changed" && e["body"]["here"] == false).await;
    assert_eq!(went["body"]["name"], "local");
    assert_eq!(org.log().await.iter().filter(|e| e["kind"] == "runner.changed").count(), 0, "nothing landed in the log");
}
