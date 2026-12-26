//! `harbor`, the built command, against a test switchboard. `rotate`: what is in `.harbor.json` and which tokens
//! still work, when it succeeds and when it fails partway. And the commands an org's admin runs: `invite`, `invites`,
//! `people`, `role`, `remove`, and `init --email`.

use std::path::PathBuf;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::testing::{Client, Org};

/// A folder with a `.harbor.json` for `org`, holding these tokens.
fn folder(org: &Org, name: &str, person: &str, runner: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("harbor-cli-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(".harbor.json"),
        json!({"url": org.url(), "person_token": person, "runner_token": runner}).to_string(),
    )
    .unwrap();
    dir
}

fn saved(dir: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join(".harbor.json")).unwrap()).unwrap()
}

/// Run `harbor` with these arguments in `dir`. Gives whether it succeeded, and everything it printed.
async fn harbor(dir: &std::path::Path, args: &[&str]) -> (bool, String) {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_harbor"))
        .args(args)
        .env("SB_ADMIN_TOKEN", "test-admin")
        .current_dir(dir)
        .output()
        .await
        .expect("harbor runs");
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// Run a `harbor` command that must succeed. Gives what it printed.
async fn ran(dir: &std::path::Path, args: &[&str]) -> String {
    let (ok, printed) = harbor(dir, args).await;
    assert!(ok, "harbor {args:?}: {printed}");
    printed
}

async fn rotate(dir: &std::path::Path) -> (bool, String) {
    harbor(dir, &["rotate"]).await
}

/// The invite code in the link a command printed: what follows `#invite=` on the line that is the link.
fn code_in(printed: &str, url: &str) -> String {
    let link = printed.lines().find(|l| l.starts_with(url)).unwrap_or_else(|| panic!("no link in: {printed}"));
    link.strip_prefix(&format!("{url}/v1/sign-in#invite="))
        .unwrap_or_else(|| panic!("not an invite link: {link}"))
        .to_owned()
}

/// How many of the caller's tokens are in each state.
async fn states(as_who: &Client) -> (usize, usize) {
    let tokens = as_who.get("/v1/tokens").await.ok();
    let count = |state: &str| tokens["tokens"].as_array().unwrap().iter().filter(|t| t["state"] == state).count();
    (count("active"), count("revoked"))
}

#[tokio::test]
async fn rotate_saves_new_tokens_and_revokes_the_old_ones() {
    let org = Org::new().await;
    let dir = folder(&org, "rotate", &org.me.token, &org.runner.token);
    let (ok, printed) = rotate(&dir).await;
    assert!(ok, "{printed}");

    let now = saved(&dir);
    let (person, runner) = (now["person_token"].as_str().unwrap(), now["runner_token"].as_str().unwrap());
    assert!(person != org.me.token && runner != org.runner.token, "both are new");
    assert!(!printed.contains(person) && !printed.contains(runner), "a token is never printed");
    org.me.get("/v1/me").await.fails(401);
    org.runner.get("/v1/me").await.fails(401);
    assert_eq!(states(&Client::new(org.url(), person)).await, (1, 1));
    assert_eq!(states(&Client::new(org.url(), runner)).await, (1, 1));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The runner's token in the file is dead, which rotate finds only after it has made the person a new one. That one
/// is taken back, so no token is left active that no one holds.
#[tokio::test]
async fn a_rotate_that_fails_partway_changes_nothing_and_takes_back_what_it_made() {
    let org = Org::new().await;
    let dir = folder(&org, "partway", &org.me.token, "harbor_not-a-token");
    let before = saved(&dir);
    let (ok, printed) = rotate(&dir).await;
    assert!(!ok && printed.contains("nothing was rotated") && !printed.contains("still active"), "{printed}");

    assert_eq!(saved(&dir), before, "the file is as it was");
    assert_eq!(
        states(&org.me).await,
        (1, 1),
        "the person's old token works, and the new one made on the way is revoked"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn an_admin_invites_lists_promotes_and_removes_from_the_command_line() {
    let org = Org::new().await;
    let dir = folder(&org, "people", &org.me.token, &org.runner.token);

    let printed = ran(&dir, &["invite", "Bob@Example.test"]).await;
    assert!(printed.contains("invited Bob@Example.test as a member") && printed.contains("works once"), "{printed}");
    let code = code_in(&printed, org.url());
    let listed = ran(&dir, &["invites"]).await;
    assert!(
        listed.contains("bob@example.test") && listed.contains("open") && !listed.contains("harbor_i_"),
        "{listed}"
    );

    let bob = Client::new(org.url(), "").post("/v1/sign-in", json!({"invite": code, "handle": "bob"})).await.ok();
    let bob = Client::new(org.url(), bob["token"].as_str().unwrap());
    let people = ran(&dir, &["people"]).await;
    let rows: Vec<Vec<&str>> = people.lines().map(|l| l.split_whitespace().collect()).collect();
    assert_eq!(rows, [vec!["@bob", "member", "bob@example.test"], vec!["@me", "admin"]]);

    assert!(ran(&dir, &["role", "bob", "admin"]).await.contains("@bob is now an admin"));
    bob.get("/v1/invites").await.ok();
    let (ok, printed) = harbor(&dir, &["role", "bob", "owner"]).await;
    assert!(!ok && printed.contains("a role is"), "{printed}");

    assert!(ran(&dir, &["remove", "bob"]).await.contains("@bob is removed"));
    bob.get("/v1/me").await.fails(401);
    assert!(ran(&dir, &["people"]).await.lines().any(|l| l.starts_with("@bob") && l.contains("removed")));

    let printed = ran(&dir, &["invite", "cat@example.test", "--admin", "--days", "2"]).await;
    assert!(printed.contains("as an admin"), "{printed}");
    let id = ran(&dir, &["invites"])
        .await
        .lines()
        .find(|l| l.contains("cat@example.test"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned();
    assert!(ran(&dir, &["invite", "revoke", &id]).await.contains("cat@example.test is revoked"));
    Client::new(org.url(), "")
        .post("/v1/sign-in", json!({"invite": code_in(&printed, org.url()), "handle": "cat"}))
        .await
        .fails(401);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn init_with_an_email_prints_the_link_its_person_signs_in_with() {
    let server = switchboard::testing::TestServer::start().await;
    let dir = std::env::temp_dir().join(format!("harbor-cli-init-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let printed =
        ran(&dir, &["init", "--url", server.url(), "--org", "acme", "--person", "ann", "--email", "ann@example.test"])
            .await;
    assert!(printed.contains("@ann is ann@example.test"), "{printed}");
    assert!(!printed.contains(saved(&dir)["person_token"].as_str().unwrap()), "a token is never printed");

    let ann = Client::new(server.url(), "")
        .post("/v1/sign-in", json!({"invite": code_in(&printed, server.url())}))
        .await
        .ok();
    assert_eq!(
        (&ann["person"]["handle"], &ann["person"]["role"], &ann["org_slug"]),
        (&json!("ann"), &json!("admin"), &json!("acme"))
    );
    let people = Client::new(server.url(), ann["token"].as_str().unwrap()).get("/v1/people").await.ok();
    assert_eq!(
        people["people"].as_array().unwrap().len(),
        1,
        "the link signs in the person init made, and makes no one"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn an_invite_on_a_server_with_an_issuer_prints_the_code_a_mailing_service_checks() {
    let issuer = switchboard::issuer::Issuer::start();
    let server =
        switchboard::testing::TestServer::with_oidc(&issuer.url, switchboard::issuer::AUDIENCE, None, &[]).await;
    let org = server.org("acme").await;
    let dir = folder(&org, "issuer", &org.me.token, &org.runner.token);
    let printed = ran(&dir, &["invite", "bob@example.test"]).await;
    assert!(printed.contains(&format!("through {}", issuer.url)) && !printed.contains("#invite="), "{printed}");

    let code = printed.lines().find(|l| l.starts_with("harbor_i_")).unwrap_or_else(|| panic!("no code in: {printed}"));
    let checked = Client::new(org.url(), "").post("/v1/invites/check", json!({"code": code})).await.ok();
    assert_eq!(
        (&checked["open"], &checked["email"], &checked["org_slug"]),
        (&json!(true), &json!("bob@example.test"), &json!("acme"))
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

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
