//! Signing a runner in and out, and a runner replacing its own token, against a real switchboard and a test issuer.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use harbor_sdk::testing::{Caller as Client, Org, TestServer};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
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
    let mut cmd = Command::new(exe());
    cmd.args(words).arg("--config").arg(dir.join("runner.toml"));
    cmd.env("HARBOR_TOKEN_STORE", "file")
        .env("HARBOR_HOME", dir)
        .env_remove("HARBOR_RUNNER_TOKEN")
        .current_dir(std::env::temp_dir())
        .kill_on_drop(true);
    cmd
}

/// The token kept in `file`, which is kept with the switchboard it is for.
fn kept_for(file: &Path, url: &str) -> String {
    let kept = std::fs::read_to_string(file).unwrap();
    let (token, its) = kept.split_once(' ').expect("a token and its switchboard");
    assert_eq!(its, url);
    token.to_owned()
}

fn settings(dir: &Path) -> Value {
    toml::from_str(&std::fs::read_to_string(dir.join("runner.toml")).unwrap()).unwrap()
}

/// Run to the end, giving whether it succeeded and everything it printed. One that turns its words down ends without
/// reading its input, and may have before it is written: what it said is what matters then, not the closed pipe.
async fn ran(mut cmd: Command, stdin: Option<&str>) -> (bool, String) {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut pipe = child.stdin.take().unwrap();
    let wrote = pipe.write_all(stdin.unwrap_or_default().as_bytes()).await;
    assert!(wrote.as_ref().err().is_none_or(|e| e.kind() == std::io::ErrorKind::BrokenPipe), "{wrote:?}");
    drop(pipe);
    let out = child.wait_with_output().await.unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[tokio::test]
async fn a_person_signs_a_runner_in_from_a_terminal_and_out_again() {
    let server = TestServer::with_oidc().await;
    let (issuer, org) = (server.issuer(), server.org("acme").await);
    let dir = folder("device", &org);
    // Bob was invited and has joined, as the app has him do.
    org.me.post("/v1/invites", json!({"email": "bob@example.test", "role": "member"})).await.ok();
    let bob = Client::new(org.url(), "")
        .post("/v1/sign-in", json!({"id_token": issuer.token("bob@example.test").await, "handle": "bob"}))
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
    issuer.approve(&code, "bob@example.test").await;
    assert!(login.wait().await.unwrap().success());

    let saved = settings(&dir);
    let id = saved["runner"].as_str().unwrap();
    let token_file = dir.join("runner-tokens").join(format!("runner-{id}.token"));
    assert_eq!(
        (&saved["name"], &saved["org"], &saved["org_id"], &saved["url"], &saved["token"]),
        (
            &json!("laptop"),
            &json!("acme"),
            &json!(org.id),
            &json!(org.url()),
            &json!({"in": "file", "path": token_file})
        )
    );
    let token = kept_for(&token_file, org.url());
    let me = Client::new(org.url(), &token).get("/v1/me").await.ok();
    assert_eq!(
        (&me["runner"], &me["name"], &me["owner"]),
        (&json!(id), &json!("laptop"), &bob["person"]["id"]),
        "the runner is the one who signed in's"
    );
    let listed = bob_is.get("/v1/runners").await.ok();
    let it = listed["runners"].as_array().unwrap().iter().find(|r| r["id"] == json!(id)).unwrap();
    assert_eq!(it["open_to_org"], json!(false), "it takes asks from Bob alone");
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

/// `runner login --shared` makes the runner shared with the org, and is for the sign-in that makes a runner: with a
/// token, the runner is made already and is what it was made as.
#[tokio::test]
async fn a_runner_is_signed_in_as_shared_with_the_org() {
    let server = TestServer::with_oidc().await;
    let (issuer, org) = (server.issuer(), server.org("acme").await);
    let dir = folder("shared", &org);
    org.me.post("/v1/invites", json!({"email": "bob@example.test", "role": "member"})).await.ok();
    Client::new(org.url(), "")
        .post("/v1/sign-in", json!({"id_token": issuer.token("bob@example.test").await, "handle": "bob"}))
        .await
        .ok();

    let (ok, said) =
        ran(runner(&dir, &["login", "--url", org.url(), "--shared", "--token-stdin"]), Some("hbr_none\n")).await;
    assert!(!ok && said.contains("--shared"), "{said}");
    let (ok, said) = ran(runner(&dir, &["login", "--url", org.url(), "--open-to-org"]), None).await;
    assert!(!ok && said.contains("is now --shared"), "{said}");

    let mut login = runner(&dir, &["login", "--url", org.url(), "--name", "rack", "--shared", "--no-browser"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(login.stdout.take().unwrap()).lines();
    let code = loop {
        let line = lines.next_line().await.unwrap().expect("the code is shown before it ends");
        if line.trim().starts_with("TEST-") {
            break line.trim().to_owned();
        }
    };
    issuer.approve(&code, "bob@example.test").await;
    let mut said = String::new();
    while let Some(line) = lines.next_line().await.unwrap() {
        said.push_str(&line);
    }
    assert!(login.wait().await.unwrap().success());
    assert!(said.contains("shared with the space"), "{said}");

    let listed = org.me.get("/v1/runners").await.ok();
    let it = listed["runners"].as_array().unwrap().iter().find(|r| r["name"] == "rack").unwrap();
    assert_eq!((&it["open_to_org"], &it["keys_only"]), (&json!(true), &json!(false)), "shared, and yet to connect");
}

#[tokio::test]
async fn someone_in_two_orgs_says_which_the_runner_is_for() {
    let server = TestServer::with_oidc().await;
    let issuer = server.issuer();
    let (acme, other) = (server.org("acme").await, server.org("other").await);
    let dir = folder("orgs", &acme);
    for org in [&acme, &other] {
        org.me.post("/v1/invites", json!({"email": "bob@example.test", "role": "member"})).await.ok();
        Client::new(org.url(), "")
            .post(
                "/v1/sign-in",
                json!({"id_token": issuer.token("bob@example.test").await, "handle": "bob", "org": org.id}),
            )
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
                issuer.approve(line.trim(), "bob@example.test").await;
            }
        }
        let out = login.wait_with_output().await.unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (ok, said) = sign_in(&[]).await;
    assert!(!ok && said.contains("--org") && said.contains("acme") && said.contains("other"), "{said}");
    let (ok, said) = sign_in(&["--org", "other"]).await;
    assert!(ok, "{said}");
    let saved = settings(&dir);
    assert_eq!(saved["org"], "other");
    let listed = other.me.get("/v1/runners").await.ok();
    assert!(listed["runners"].as_array().unwrap().iter().any(|r| r["id"] == saved["runner"]), "{listed}");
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
    assert_eq!(
        kept_for(&dir.join("runner-tokens").join(format!("runner-{}.token", org.runner_id)), org.url()),
        org.runner.token
    );

    let (ok, said) = ran(
        runner(&folder("stdin-person", &org), &["login", "--url", org.url(), "--token-stdin"]),
        Some(&org.me.token),
    )
    .await;
    assert!(!ok && said.contains("a person's, not a runner's"), "{said}");
}

/// A machine is added with a code that someone signed in elsewhere asked for: the runner is theirs, called what they
/// said, and the code is not kept and does not work again.
#[tokio::test]
async fn a_code_on_stdin_makes_the_machine_a_runner_of_whoever_asked() {
    let org = Org::new().await;
    let dir = folder("code", &org);
    let asked = org.me.post("/v1/enrolments", json!({"name": "the desk"})).await.ok();
    let code = asked["code"].as_str().unwrap();
    let (ok, said) =
        ran(runner(&dir, &["login", "--url", org.url(), "--code-stdin"]), Some(&format!("{code}\n"))).await;
    assert!(ok, "{said}");
    assert!(!said.contains(code), "the code is never shown");
    let saved = settings(&dir);
    assert_eq!((&saved["name"], &saved["org"], &saved["org_id"]), (&json!("the desk"), &json!("acme"), &json!(org.id)));
    let id = saved["runner"].as_str().unwrap();
    let token = kept_for(&dir.join("runner-tokens").join(format!("runner-{id}.token")), org.url());
    let me = Client::new(org.url(), &token).get("/v1/me").await.ok();
    assert_eq!((&me["runner"], &me["owner"]), (&json!(id), &asked["owner"]));

    let again = folder("code-again", &org);
    let (ok, said) = ran(runner(&again, &["login", "--url", org.url(), "--code-stdin"]), Some(code)).await;
    assert!(!ok && said.contains("would not add this machine: 404") && said.contains("ask for a new one"), "{said}");
    assert!(!again.join("runner.toml").exists(), "nothing is saved");
    let (ok, said) = ran(runner(&again, &["login", "--url", org.url(), "--code-stdin"]), Some("")).await;
    assert!(!ok && said.contains("no code came on standard input"), "{said}");
    let marked = ran(runner(&again, &["login", "--url", org.url(), "--code-stdin"]), Some("\u{feff}\r\n")).await;
    assert!(!marked.0 && marked.1.contains("no code came on standard input"), "{}", marked.1);
    // The runner's name was said when the code was asked for, so it is not said again here.
    let named = ["login", "--url", org.url(), "--code-stdin", "--name", "another"];
    let (ok, said) = ran(runner(&again, &named), Some(code)).await;
    assert!(!ok && said.contains("--name") && said.contains("a runner's already"), "{said}");
}

/// A runner that keeps its own token makes a new one when the old is close to running out, keeps it where the old
/// one was, and revokes the old. One handed its token each time it starts is left alone: it has nowhere to keep one.
/// One kept loose beside the settings, as runners signed in before `runner-tokens` keep it, is moved there.
#[rstest::rstest]
#[case::kept_by_the_runner(false, true, false)]
#[case::handed_to_it(true, false, false)]
#[case::kept_loose(false, true, true)]
#[tokio::test]
async fn a_runner_replaces_a_token_close_to_running_out_if_it_keeps_its_own(
    #[case] by_variable: bool,
    #[case] replaced: bool,
    #[case] loose: bool,
) {
    let org = Org::new().await;
    let dir = folder(
        match (by_variable, loose) {
            (true, _) => "renew-env",
            (_, true) => "renew-loose",
            _ => "renew",
        },
        &org,
    );
    let made = org.me.post("/v1/runners", json!({"name": "short", "days": 40})).await.ok();
    let (id, old) = (made["id"].as_str().unwrap(), made["token"].as_str().unwrap());
    let (ok, said) = ran(runner(&dir, &["login", "--url", org.url(), "--token-stdin"]), Some(old)).await;
    assert!(ok, "{said}");
    let (tokens, loose_file) = (dir.join("runner-tokens"), dir.join(format!("runner-{id}.token")));
    let token_file = tokens.join(format!("runner-{id}.token"));
    if loose {
        std::fs::rename(&token_file, &loose_file).unwrap();
        std::fs::remove_dir(&tokens).unwrap();
        let mut saved = settings(&dir);
        saved["token"] = json!({"in": "file", "path": loose_file});
        std::fs::write(dir.join("runner.toml"), toml::to_string(&saved).unwrap()).unwrap();
    }

    let mut run = runner(&dir, &["run", "--harness", "mock"]);
    if by_variable {
        run.env("HARBOR_RUNNER_TOKEN", old);
    }
    let _run = run.spawn().unwrap();
    let kept = || token_file.exists().then(|| kept_for(&token_file, org.url()));
    // The new token is written, then the settings name its place, then the loose one is removed: a moved one is waited
    // for in all three.
    let moved = || !loose || (settings(&dir)["token"]["path"] == json!(token_file) && !loose_file.exists());
    for _ in 0..100 {
        if kept().is_some_and(|k| k != old) && moved() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(if replaced { 100 } else { 20 })).await;
    }
    assert_eq!(kept().is_some_and(|k| k != old), replaced);
    if loose {
        assert_eq!(settings(&dir)["token"], json!({"in": "file", "path": token_file}), "the settings say where");
        assert!(!loose_file.exists(), "the loose one is gone");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&tokens).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }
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
        let me = Client::new(org.url(), &kept().unwrap()).get("/v1/me").await.ok();
        assert_eq!(me["runner"], id);
        assert!(me["token"]["expires_in_days"].as_i64().unwrap() > 30, "{me}");
    }
}

/// The settings say where the token is kept and which switchboard to call, and anything on the machine that can
/// start the runner can give it settings of its own, an agent it runs among them. The token still goes only to the
/// switchboard it was kept for: not to another named on the command line, nor to one in a settings file made up to
/// name the runner's token.
#[tokio::test]
async fn a_kept_token_is_sent_to_no_switchboard_but_its_own() {
    let org = Org::new().await;
    let dir = folder("bound", &org);
    let (ok, said) = ran(runner(&dir, &["login", "--url", org.url(), "--token-stdin"]), Some(&org.runner.token)).await;
    assert!(ok, "{said}");
    let token_file = dir.join("runner-tokens").join(format!("runner-{}.token", org.runner_id));

    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let elsewhere = format!("http://{}", other.local_addr().unwrap());
    let (ok, said) = ran(runner(&dir, &["run", "--harness", "mock", "--url", &elsewhere]), None).await;
    assert!(
        !ok && said.contains(&format!("is for the switchboard at {}, and is not sent to {elsewhere}", org.url())),
        "{said}"
    );

    let made_up = folder("bound-made-up", &org);
    std::fs::write(
        made_up.join("runner.toml"),
        toml::to_string(
            &json!({"url": elsewhere, "runner": org.runner_id, "token": {"in": "file", "path": token_file}}),
        )
        .unwrap(),
    )
    .unwrap();
    let (ok, said) = ran(runner(&made_up, &["run", "--harness", "mock"]), None).await;
    assert!(!ok && said.contains("is not sent to"), "{said}");
    let (_, said) = ran(runner(&made_up, &["logout"]), None).await;
    assert!(!said.contains(&org.runner.token), "{said}");

    let called = tokio::time::timeout(Duration::from_millis(300), other.accept()).await;
    assert!(called.is_err(), "nothing called the other switchboard");
    org.runner.get("/v1/me").await.ok();
}

/// The runner under test: the one cargo built, or a released one that HARBOR_RUNNER names.
fn exe() -> std::path::PathBuf {
    harbor_sdk::testing::under_test("HARBOR_RUNNER", env!("CARGO_BIN_EXE_runner"))
}
