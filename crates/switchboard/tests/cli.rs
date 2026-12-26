//! The `switchboard` program as whoever runs it meets it: what it logs, and its own commands. `harbor`, for everyone
//! else, is tested in its own crate.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::testing::Org;

/// Start `switchboard` beside a test server's database with `SB_LOG` set so, and give the first line it logs. A
/// second value is what it printed if it stopped instead.
async fn first_log_line(log: &str) -> Result<String, String> {
    use tokio::io::AsyncBufReadExt;
    let org = Org::new().await;
    let mut server = tokio::process::Command::new(env!("CARGO_BIN_EXE_switchboard"))
        .env("DATABASE_URL", org.server.database_url())
        .env("SB_LISTEN", "127.0.0.1:0")
        .env("SB_LOG", log)
        .env("RUST_LOG", "info")
        .env("NO_COLOR", "1")
        .env_remove("SB_METRICS")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("switchboard runs");
    let mut lines = tokio::io::BufReader::new(server.stdout.take().unwrap()).lines();
    match tokio::time::timeout(switchboard::testing::PATIENCE, lines.next_line()).await.expect("it says something") {
        Ok(Some(line)) => Ok(line),
        _ => {
            let out = server.wait_with_output().await.unwrap();
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }
}

#[tokio::test]
async fn the_server_logs_json_when_asked_and_a_line_to_read_when_not() {
    let line = first_log_line("json").await.unwrap();
    let logged: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line}"));
    assert_eq!(logged["level"], "INFO");
    assert!(logged["timestamp"].is_string(), "{line}");
    assert!(logged["message"].as_str().is_some_and(|m| m.contains("listening on")), "{line}");

    let line = first_log_line("text").await.unwrap();
    assert!(serde_json::from_str::<Value>(&line).is_err() && line.contains("listening on"), "{line}");

    let refused = first_log_line("xml").await.unwrap_err();
    assert!(refused.contains("SB_LOG: `xml` is neither `text` nor `json`"), "{refused}");
}

#[tokio::test]
async fn a_request_the_server_failed_is_logged_with_the_id_it_was_answered_with() {
    use diesel_async::SimpleAsyncConnection;
    use tokio::io::AsyncBufReadExt;
    let org = Org::new().await;
    let mut server = tokio::process::Command::new(env!("CARGO_BIN_EXE_switchboard"))
        .env("DATABASE_URL", org.server.database_url())
        .env("SB_LISTEN", "127.0.0.1:0")
        .env("SB_LOG", "json")
        .env("RUST_LOG", "info")
        .env_remove("SB_METRICS")
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("switchboard runs");
    let mut lines = tokio::io::BufReader::new(server.stdout.take().unwrap()).lines();
    let mut next = async || -> Value {
        let line = tokio::time::timeout(switchboard::testing::PATIENCE, lines.next_line()).await;
        serde_json::from_str(&line.expect("it says something").unwrap().expect("a line")).expect("JSON")
    };
    let said = next().await;
    let url = said["message"].as_str().unwrap().split("listening on ").nth(1).expect("its address").to_owned();

    // A database with a table gone is the server's failure and not the caller's.
    let (person, _) = org.person("ada").await;
    org.server.pool().get().await.unwrap().batch_execute("ALTER TABLE conversation RENAME TO gone").await.unwrap();
    let asked = reqwest::Client::new().get(format!("{url}/v1/conversations")).bearer_auth(&person.token);
    let answer = asked.send().await.unwrap();
    assert_eq!(answer.status(), 500);
    let id = answer.headers()["x-request-id"].to_str().unwrap().to_owned();

    let failed = loop {
        let line = next().await;
        if line["message"] == "a request failed" {
            break line;
        }
    };
    assert_eq!(failed["request_id"], id, "{failed}");
    assert_eq!(failed["level"], "WARN");
    assert_eq!(failed["method"], "GET");
    assert_eq!(failed["route"], "/v1/conversations");
    assert_eq!(failed["status"], 500);
    assert!(failed["seconds"].is_number(), "{failed}");
}

/// Run `switchboard` with these arguments on this database. Gives whether it succeeded, and everything it printed.
async fn switchboard_command(database: &str, args: &[&str]) -> (bool, String) {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_switchboard"))
        .args(args)
        .env("DATABASE_URL", database)
        .output()
        .await
        .expect("switchboard runs");
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[tokio::test]
async fn the_audit_log_is_printed_when_asked_and_exported_as_the_same_lines() {
    use tokio::io::AsyncBufReadExt;
    let org = Org::new().await;
    org.person("bob").await;
    let kept = org.me.get("/v1/audit?after=0").await.ok()["entries"].as_array().unwrap().len();
    let database = org.server.database_url();
    let mut server = tokio::process::Command::new(env!("CARGO_BIN_EXE_switchboard"))
        .env("DATABASE_URL", database)
        .env("SB_LISTEN", "127.0.0.1:0")
        .env("SB_AUDIT_STDOUT", "on")
        .env("RUST_LOG", "info")
        .env("NO_COLOR", "1")
        .env_remove("SB_METRICS")
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("switchboard runs");
    // Among what the server logs for a person to read, the entries are whole lines of JSON.
    let mut lines = tokio::io::BufReader::new(server.stdout.take().unwrap()).lines();
    let mut printed = Vec::new();
    while printed.len() < kept {
        let line = tokio::time::timeout(switchboard::testing::PATIENCE, lines.next_line()).await;
        let line = line.expect("it says something").unwrap().expect("a line");
        if let Ok(entry) = serde_json::from_str::<Value>(&line) {
            assert_eq!(entry["target"], "audit", "{line}");
            if entry["audit"]["org"] == json!(org.id) {
                printed.push(entry);
            }
        }
    }
    let numbers: Vec<i64> = printed.iter().map(|e| e["audit"]["seq"].as_i64().unwrap()).collect();
    assert_eq!(numbers, (1..=kept as i64).collect::<Vec<_>>());

    let (ok, exported) = switchboard_command(database, &["audit", "export"]).await;
    assert!(ok, "{exported}");
    let exported: Vec<Value> = exported.lines().map(|l| serde_json::from_str(l).expect("a line of JSON")).collect();
    let ours: Vec<&Value> = exported.iter().filter(|e| e["audit"]["org"] == json!(org.id)).collect();
    assert_eq!(ours, printed.iter().collect::<Vec<_>>());
    // The server's own entries are exported too: the org being made is one.
    assert!(exported.iter().any(|e| e["audit"]["org"].is_null()), "{exported:?}");

    let today = chrono::Utc::now().date_naive();
    let (_, of_today) = switchboard_command(database, &["audit", "export", "--day", &today.to_string()]).await;
    let (_, of_tomorrow) =
        switchboard_command(database, &["audit", "export", "--day", &today.succ_opt().unwrap().to_string()]).await;
    let (_, of_long_ago) = switchboard_command(database, &["audit", "export", "--day", "2001-01-01"]).await;
    // A test run over midnight has its entries on either side of it.
    assert_eq!(of_today.lines().count() + of_tomorrow.lines().count(), exported.len());
    assert_eq!(of_long_ago, "");

    let (ok, refused) = switchboard_command(database, &["audit", "export", "--day", "yesterday"]).await;
    assert!(!ok && refused.contains("--day: `yesterday` is not a day"), "{refused}");
    let (ok, refused) = switchboard_command(database, &["org", "add", "acme", "--day", "2026-01-01"]).await;
    assert!(!ok && refused.contains("--day is for `switchboard audit export`"), "{refused}");
}
