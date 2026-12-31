//! What whoever runs a switchboard can watch at `/metrics` (src/metrics.rs).

use pretty_assertions::assert_eq;
use serde_json::json;
use switchboard::testing::{Org, TestServer};

/// The value of the one line of `text` that starts with `line`.
fn value(text: &str, line: &str) -> f64 {
    let found: Vec<&str> = text.lines().filter(|l| l.starts_with(line)).collect();
    assert_eq!(found.len(), 1, "one line starts with {line} in:\n{text}");
    found[0].rsplit(' ').next().unwrap().parse().unwrap()
}

/// Reads the metrics until `line` is `want`, for what the server does a moment after it answers.
async fn until(server: &TestServer, line: &str, want: f64) -> f64 {
    let read = async {
        loop {
            if value(&server.metrics().await, line) == want {
                return want;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), read).await.unwrap_or(f64::NAN)
}

#[tokio::test]
async fn requests_are_counted_by_route_and_status_and_never_by_what_was_sent() {
    let server = TestServer::start().await;
    let org = server.org("acme").await;
    let (me, ann) = org.person("ann").await;
    org.say(&ann, "one").await;
    org.say(&ann, "two").await;
    let made_up = uuid::Uuid::now_v7();
    assert_eq!(me.get(&format!("/v1/tasks/{made_up}")).await.status, 404);
    assert_eq!(me.get(&format!("/v1/nothing/{made_up}")).await.status, 404);

    let text = server.metrics().await;
    assert_eq!(value(&text, r#"sb_http_requests_total{method="POST",route="/v1/messages",status="200"}"#), 2.0);
    assert_eq!(value(&text, r#"sb_http_requests_total{method="GET",route="/v1/tasks/{id}",status="404"}"#), 1.0);
    assert_eq!(value(&text, r#"sb_http_requests_total{method="GET",route="unmatched",status="404"}"#), 1.0);
    assert_eq!(value(&text, r#"sb_http_request_seconds_count{method="POST",route="/v1/messages"}"#), 2.0);
    assert_eq!(value(&text, r#"sb_http_request_seconds_bucket{method="POST",route="/v1/messages",le="+Inf"}"#), 2.0);
    assert!(!text.contains(&made_up.to_string()), "an id a caller sent is in no label");
    assert!(!text.contains("acme") && !text.contains("ann"), "no org or person is named");
}

#[tokio::test]
async fn the_database_the_listener_and_the_build_are_reported() {
    let server = TestServer::start().await;
    let text = server.metrics().await;
    assert_eq!(value(&text, "sb_db_up "), 1.0);
    assert_eq!(value(&text, r#"sb_db_connections{state="max"}"#), 8.0);
    assert_eq!(value(&text, "sb_db_waiting "), 0.0);
    assert_eq!(value(&text, "sb_build_info{"), 1.0);
    assert!(value(&text, "process_start_time_seconds ") > 1.7e9);
    assert_eq!(value(&text, r#"sb_streams_open{who="person"}"#), 0.0);
}

#[tokio::test]
async fn a_server_whose_database_is_away_is_alive_and_not_ready() {
    let server = TestServer::start().await;
    let status = async |path: &str| reqwest::get(format!("{}{path}", server.url())).await.unwrap().status().as_u16();
    assert_eq!(status("/readyz").await, 200);
    // Many at once are answered alike: they do not wait out each other's question to the database.
    let many = futures_util::future::join_all((0..200).map(|_| status("/readyz"))).await;
    assert!(many.iter().all(|&s| s == 200), "{many:?}");

    server.database_away().await;
    assert_eq!(status("/readyz").await, 503);
    assert_eq!(status("/healthz").await, 200, "the process answers, which is all this one says");
    assert_eq!(value(&server.metrics().await, "sb_db_up "), 0.0);

    server.database_back().await;
    assert_eq!(status("/readyz").await, 200);
}

#[tokio::test]
async fn an_open_stream_is_counted_while_it_is_open() {
    let server = TestServer::start().await;
    let org = server.org("acme").await;
    let stream = org.me.stream(None).await;
    let text = server.metrics().await;
    assert_eq!(value(&text, r#"sb_streams_open{who="person"}"#), 1.0);
    assert_eq!(value(&text, "sb_streams_opened_total "), 1.0);
    assert_eq!(value(&text, "sb_orgs_live "), 1.0);
    drop(stream);
    assert_eq!(until(&server, "sb_orgs_live ", 0.0).await, 0.0, "a space nobody is reading is not live");
    assert_eq!(value(&server.metrics().await, "sb_streams_opened_total "), 1.0);
}

/// A server answers nobody before it hears the other instances, so one that answered is listening.
#[tokio::test]
async fn the_connection_that_hears_the_other_instances_is_reported() {
    let server = TestServer::start().await;
    server.org("acme").await;
    let text = server.metrics().await;
    assert_eq!(value(&text, "sb_listening "), 1.0);
}

#[tokio::test]
async fn metrics_are_not_served_where_people_reach_the_server() {
    let server = TestServer::start().await;
    let answer = reqwest::get(format!("{}/metrics", server.url())).await.unwrap();
    assert_eq!(answer.status(), 404);
}

/// Four tasks: one answered, one stopped, one failed, and one closed before any turn started.
#[tokio::test]
async fn tasks_are_counted_as_they_open_start_and_close() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut tasks = Vec::new();
    for text in ["one", "two", "three", "four"] {
        tasks.push(org.ask(&fox, text).await);
    }
    for task in &tasks[..3] {
        org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    }
    let close = async |task: &str, flag: Option<&str>| {
        let mut reply = json!({"as": fox, "closes": task, "text": "so far"});
        if let Some(flag) = flag {
            reply[flag] = json!(true);
        }
        org.runner.post("/v1/messages", reply).await.ok();
    };
    close(&tasks[0], None).await;
    close(&tasks[1], Some("stopped")).await;
    close(&tasks[2], Some("failed")).await;
    close(&tasks[3], Some("failed")).await;

    let text = org.server.metrics().await;
    assert_eq!(value(&text, "sb_tasks_opened_total "), 4.0);
    assert_eq!(value(&text, "sb_tasks_started_total "), 3.0);
    assert_eq!(value(&text, r#"sb_tasks_closed_total{outcome="answered"}"#), 1.0);
    assert_eq!(value(&text, r#"sb_tasks_closed_total{outcome="stopped"}"#), 1.0);
    assert_eq!(value(&text, r#"sb_tasks_closed_total{outcome="failed"}"#), 2.0);
    assert_eq!(value(&text, "sb_task_wait_seconds_count "), 3.0, "a task waits until its turn starts");
    assert_eq!(value(&text, r#"sb_task_wait_seconds_bucket{le="+Inf"}"#), 3.0);
    assert_eq!(value(&text, "sb_task_run_seconds_count "), 3.0, "a turn that never started did not run");
    assert!(value(&text, "sb_task_run_seconds_sum ") < 60.0, "a turn here takes a moment");
    assert!(!text.contains(&fox) && !tasks.iter().any(|t| text.contains(t)), "no agent or task is named");
}

/// A message that fails to be stored opens nothing, and a retry under the same key is one task, not two.
#[tokio::test]
async fn a_task_is_counted_once_however_often_its_message_is_sent() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let ask = json!({"to": [fox], "text": "once", "idempotency_key": "k1"});
    org.me.post("/v1/messages", ask.clone()).await.ok();
    org.me.post("/v1/messages", ask).await.ok();
    assert_eq!(value(&org.server.metrics().await, "sb_tasks_opened_total "), 1.0);
}

#[tokio::test]
async fn when_the_listening_connection_last_heard_anything_is_reported() {
    let server = TestServer::start().await;
    // Metrics are served before the server hears anything, and it answers nobody until it does.
    reqwest::get(format!("{}/healthz", server.url())).await.expect("the server answers once it hears");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    let heard = value(&server.metrics().await, "sb_listen_heard_timestamp_seconds ");
    assert!((now - 60.0..=now + 60.0).contains(&heard), "heard at {heard}, and it is {now}");
}

/// What docs/datadog has for people to import asks for metrics this server serves, by the names and labels Datadog's
/// Agent gives them: `sb_x_total` is `harbor.sb_x.count`, and a histogram has a `.count` and a `.sum`.
#[tokio::test]
async fn the_datadog_dashboard_and_monitors_ask_for_what_is_served() {
    let out = switchboard::audit_out::Out { stdout: true, ..Default::default() };
    let server = TestServer::sending_audit(out).await;
    server.org("acme").await.person("ann").await;
    let text = server.metrics().await;

    let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/datadog");
    let mut files = vec![docs.join("dashboard.json")];
    files.extend(std::fs::read_dir(docs.join("monitors")).unwrap().map(|f| f.unwrap().path()));
    let mut asked = 0;
    for file in files {
        let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        for query in json.to_string().split("harbor.").skip(1) {
            let (name, rest) = query.split_once('{').expect("a metric is followed by its scope");
            let served = match name.rsplit_once('.') {
                None => format!("# TYPE {name} gauge"),
                Some((name, "count")) if text.contains(&format!("# TYPE {name}_total counter")) => {
                    format!("# TYPE {name}_total counter")
                }
                Some((name, "count" | "sum")) => format!("# TYPE {name} histogram"),
                Some(_) => panic!("{}: {name} is no name the Agent gives", file.display()),
            };
            assert!(text.contains(&served), "{}: {name} is asked for, and nothing says `{served}`", file.display());
            let (scope, after) = rest.split_once('}').expect("a scope ends");
            let by = after.strip_prefix(" by {").and_then(|by| by.split('}').next());
            // `$host` and `host` are the Agent's own, and `*` is everything.
            let filters = scope.split(',').filter_map(|f| f.split_once(':')).map(|(label, _)| label);
            for label in filters.chain(by).filter(|label| *label != "host") {
                let metric = served.split(' ').nth(2).unwrap();
                let labelled = |l: &str| l.starts_with(metric) && l.contains(&format!("{label}=\""));
                assert!(text.lines().any(labelled), "{}: {name} has no label {label}", file.display());
            }
            asked += 1;
        }
    }
    assert!(asked > 20, "the files ask for {asked} metrics");
}
