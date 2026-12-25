//! What whoever runs a switchboard can watch at `/metrics` (src/metrics.rs).

use pretty_assertions::assert_eq;
use switchboard::testing::TestServer;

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
async fn an_open_stream_is_counted_while_it_is_open() {
    let server = TestServer::start().await;
    let org = server.org("acme").await;
    let stream = org.me.stream(None).await;
    let text = server.metrics().await;
    assert_eq!(value(&text, r#"sb_streams_open{who="person"}"#), 1.0);
    assert_eq!(value(&text, "sb_streams_opened_total "), 1.0);
    assert_eq!(value(&text, "sb_orgs_live "), 1.0);
    drop(stream);
    assert_eq!(until(&server, "sb_orgs_live ", 0.0).await, 0.0, "an org nobody is reading is not live");
    assert_eq!(value(&server.metrics().await, "sb_streams_opened_total "), 1.0);
}

/// The server answers before its listen connection is made, so this waits for it.
#[tokio::test]
async fn the_connection_that_hears_the_other_instances_is_reported() {
    let server = TestServer::start().await;
    assert_eq!(until(&server, "sb_listening ", 1.0).await, 1.0);
    assert_eq!(value(&server.metrics().await, "sb_listens_total "), 1.0);
}

#[tokio::test]
async fn metrics_are_not_served_where_people_reach_the_server() {
    let server = TestServer::start().await;
    let answer = reqwest::get(format!("{}/metrics", server.url())).await.unwrap();
    assert_eq!(answer.status(), 404);
}
