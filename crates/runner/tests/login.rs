//! Signing a runner in and out, and a runner replacing its own token, against a real switchboard and a test issuer.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::issuer::{AUDIENCE, Issuer};
use switchboard::testing::{Client, Org, TestServer};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// A folder for one test's settings, named for the test and the org's server.
fn folder(name: &str, org: &Org) -> PathBuf {
    let dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("login-{name}-{}", org.url().rsplit(':').next().unwrap()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The runner, keeping its tokens in files beside its settings so that no test touches a real keychain.
fn runner(dir: &Path, words: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_runner"));
    cmd.args(words).arg("--config").arg(dir.join("runner.json"));
    cmd.env("HARBOR_TOKEN_STORE", "file")
        .env("HARBOR_HOME", dir)
        .env_remove("HARBOR_RUNNER_TOKEN")
        .env("MOCK_DELAY_MS", "1")
        .current_dir(std::env::temp_dir())
        .kill_on_drop(true);
    cmd
}

fn settings(dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("runner.json")).unwrap()).unwrap()
}

/// Run to the end, giving whether it succeeded and everything it printed.
async fn ran(mut cmd: Command, stdin: Option<&str>) -> (bool, String) {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut pipe = child.stdin.take().unwrap();
    pipe.write_all(stdin.unwrap_or_default().as_bytes()).await.unwrap();
    drop(pipe);
    let out = child.wait_with_output().await.unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[tokio::test]
async fn a_person_signs_a_runner_in_from_a_terminal_and_out_again() {
    let issuer = Issuer::start();
    let org = TestServer::with_oidc(&issuer.url, AUDIENCE, None, &[]).await.org("acme").await;
    let dir = folder("device", &org);
    // Bob was invited and has joined, as the app has him do.
    org.me.post("/v1/invites", json!({"email": "bob@example.test", "role": "member"})).await.ok();
    let bob = Client::new(org.url(), "")
        .post("/v1/sign-in", json!({"id_token": issuer.token("bob@example.test"), "handle": "bob"}))
        .await
        .ok();
    let bob_is = Client::new(org.url(), bob["token"].as_str().unwrap());

    let mut login = runner(&dir, &["login", "--url", org.url(), "--name", "laptop", "--no-browser"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(login.stdout.take().unwrap()).lines();
    // It shows a code and waits. Bob signs in with it in a browser.
    let code = loop {
        let line = lines.next_line().await.unwrap().expect("the code is shown before it ends");
        if line.trim().starts_with("TEST-") {
            break line.trim().to_owned();
        }
    };
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(login.try_wait().unwrap().is_none(), "it waits while nobody has signed in");
    issuer.approve(&code, "bob@example.test");
    assert!(login.wait().await.unwrap().success());

    let saved = settings(&dir);
    let id = saved["runner"].as_str().unwrap();
    let token_file = dir.join(format!("runner-{id}.token"));
    assert_eq!(
        (&saved["name"], &saved["org"], &saved["url"], &saved["token"]),
        (&json!("laptop"), &json!("acme"), &json!(org.url()), &json!({"in": "file", "path": token_file}))
    );
    let token = std::fs::read_to_string(&token_file).unwrap();
    let me = Client::new(org.url(), &token).get("/v1/me").await.ok();
    assert_eq!(
        (&me["runner"], &me["name"], &me["owner"]),
        (&json!(id), &json!("laptop"), &bob["person"]["id"]),
        "the runner is the one who signed in's"
    );
    // The token that made the runner was Bob's for a moment, and is not left good.
    let tokens = bob_is.get("/v1/tokens").await.ok();
    let made_with: Vec<&Value> =
        tokens["tokens"].as_array().unwrap().iter().filter(|t| t["label"] == "runner login").collect();
    assert!(!made_with.is_empty(), "{tokens}");
    assert!(made_with.iter().all(|t| !t["revoked_at"].is_null()), "{tokens}");

    let (ok, said) = ran(runner(&dir, &["login", "--url", org.url(), "--no-browser"]), None).await;
    assert!(!ok && said.contains("already signed in") && said.contains("runner logout"), "{said}");

    let (ok, said) = ran(runner(&dir, &["logout"]), None).await;
    assert!(ok && said.contains("revoked"), "{said}");
    assert_eq!(Client::new(org.url(), &token).get("/v1/me").await.status, 401);
    let saved = settings(&dir);
    assert_eq!(
        (saved.get("runner"), &saved["token"], &saved["url"], token_file.exists()),
        (None, &json!({"in": "env"}), &json!(org.url()), false),
        "signed out, with its other settings kept"
    );
}

#[tokio::test]
async fn someone_in_two_orgs_says_which_the_runner_is_for() {
    let issuer = Issuer::start();
    let server = TestServer::with_oidc(&issuer.url, AUDIENCE, None, &[]).await;
    let (acme, other) = (server.org("acme").await, server.org("other").await);
    let dir = folder("orgs", &acme);
    for org in [&acme, &other] {
        org.me.post("/v1/invites", json!({"email": "bob@example.test", "role": "member"})).await.ok();
        Client::new(org.url(), "")
            .post("/v1/sign-in", json!({"id_token": issuer.token("bob@example.test"), "handle": "bob", "org": org.id}))
            .await
            .ok();
    }
    let sign_in = async |flags: &[&str]| {
        let mut login = runner(&dir, &[&["login", "--url", acme.url(), "--no-browser"], flags].concat())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(login.stdout.take().unwrap()).lines();
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.trim().starts_with("TEST-") {
                issuer.approve(line.trim(), "bob@example.test");
            }
        }
        let out = login.wait_with_output().await.unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (ok, said) = sign_in(&[]).await;
    assert!(!ok && said.contains("--org") && said.contains("acme") && said.contains("other"), "{said}");
    let (ok, said) = sign_in(&["--org", "other"]).await;
    assert!(ok, "{said}");
    assert_eq!(settings(&dir)["org"], "other");
}

#[tokio::test]
async fn a_program_hands_a_runner_its_token_on_standard_input() {
    let org = Org::new().await;
    let dir = folder("stdin", &org);
    let (ok, said) =
        ran(runner(&dir, &["login", "--url", org.url(), "--token-stdin"]), Some(&format!("{}\n", org.runner.token)))
            .await;
    assert!(ok, "{said}");
    assert!(!said.contains(&org.runner.token), "the token is never shown");
    let saved = settings(&dir);
    assert_eq!(
        (&saved["runner"], &saved["name"], &saved["org"]),
        (&json!(org.runner_id), &json!("local"), &json!("acme"))
    );
    assert_eq!(std::fs::read_to_string(dir.join(format!("runner-{}.token", org.runner_id))).unwrap(), org.runner.token);

    let (ok, said) = ran(
        runner(&folder("stdin-person", &org), &["login", "--url", org.url(), "--token-stdin"]),
        Some(&org.me.token),
    )
    .await;
    assert!(!ok && said.contains("a person's, not a runner's"), "{said}");
}

/// A runner that keeps its own token makes a new one when the old is close to running out, keeps it where the old
/// one was, and revokes the old. One handed its token each time it starts is left alone: it has nowhere to keep one.
#[rstest::rstest]
#[case::kept_by_the_runner(false, true)]
#[case::handed_to_it(true, false)]
#[tokio::test]
async fn a_runner_replaces_a_token_close_to_running_out_if_it_keeps_its_own(
    #[case] by_variable: bool,
    #[case] replaced: bool,
) {
    let org = Org::new().await;
    let dir = folder(if by_variable { "renew-env" } else { "renew" }, &org);
    let made = org.me.post("/v1/runners", json!({"name": "short", "days": 5})).await.ok();
    let (id, old) = (made["id"].as_str().unwrap(), made["token"].as_str().unwrap());
    let (ok, said) = ran(runner(&dir, &["login", "--url", org.url(), "--token-stdin"]), Some(old)).await;
    assert!(ok, "{said}");
    let token_file = dir.join(format!("runner-{id}.token"));

    let mut run = runner(&dir, &["run", "--harness", "mock"]);
    if by_variable {
        run.env("HARBOR_RUNNER_TOKEN", old);
    }
    let _run = run.spawn().unwrap();
    let kept = || std::fs::read_to_string(&token_file).unwrap();
    for _ in 0..100 {
        if kept() != old {
            break;
        }
        tokio::time::sleep(Duration::from_millis(if replaced { 100 } else { 20 })).await;
    }
    assert_eq!(kept() != old, replaced);
    // The runner keeps the new token before it revokes the old, so the revoke can come a moment later.
    let mut status = 0;
    for _ in 0..50 {
        status = Client::new(org.url(), old).get("/v1/me").await.status;
        if !replaced || status == 401 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(status, if replaced { 401 } else { 200 }, "the old token is revoked once the new one is kept");
    if replaced {
        let me = Client::new(org.url(), &kept()).get("/v1/me").await.ok();
        assert_eq!(me["runner"], id);
        assert!(me["token"]["expires_in_days"].as_i64().unwrap() > 30, "{me}");
    }
}
