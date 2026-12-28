//! `harbor setup`: a computer with nothing of Harbor's on it, to an agent on it that answers. The built command and the
//! built runner, against a test switchboard, with the mock harness in the machine's own sandbox. What starts the runner
//! at login is left out (`--no-service`): it would be this machine's own.

#![cfg(unix)]

use std::path::Path;
use std::process::Stdio;

use harbor_sdk::testing::{Org, TestServer, runner_program};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::Command;

/// A command with a home folder of its own.
fn at(program: &Path, dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(program);
    c.args(args)
        .env("HOME", dir)
        .env("HARBOR_HOME", dir.join("harbor"))
        .env("HARBOR_TOKEN_STORE", "file")
        .env("HARBOR_SITE", "http://127.0.0.1:1")
        // It is beside `harbor` in a build, and wherever a release put it for its own tests.
        .env("HARBOR_RUNNER_DIR", runner_program().parent().unwrap())
        .env_remove("HARBOR_URL")
        .env_remove("HARBOR_TOKEN")
        .env_remove("HARBOR_RUNNER_TOKEN")
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    c
}

async fn harbor(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = at(Path::new(env!("CARGO_BIN_EXE_harbor")), dir, args).output().await.unwrap();
    let said = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8_lossy(&said).into_owned())
}

/// `org.me`, signed in as `harbor login` leaves it, on a computer with nothing else.
fn signed_in(org: &Org) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("harbor");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("person.json"), json!({"url": org.url(), "org": "acme", "person": "me"}).to_string())
        .unwrap();
    std::fs::write(home.join("person-cli.token"), format!("{} {}", org.me.token, org.url())).unwrap();
    dir
}

async fn on_it(org: &Org, computer: &str) -> (usize, Vec<String>) {
    let runners = org.me.get("/v1/runners").await.ok();
    let ours: Vec<&Value> = runners["runners"].as_array().unwrap().iter().filter(|r| r["name"] == computer).collect();
    let directory = org.me.get("/v1/directory").await.ok();
    let agents = directory["actors"].as_array().unwrap().iter().filter(|a| a["runner"] == ours[0]["id"]);
    (ours.len(), agents.map(|a| a["handle"].as_str().unwrap().to_owned()).collect())
}

#[tokio::test]
async fn a_new_computer_gets_an_agent_that_answers_and_asking_again_makes_no_second() {
    let server = TestServer::start().await;
    let org = server.org("acme").await;
    let dir = signed_in(&org);
    let args = ["setup", "--harness", "mock", "--computer", "laptop", "--agent", "@scout", "--no-service"];
    // The second time nothing is named, and what was chosen stays.
    for args in [&args[..], &["setup", "--no-service"]] {
        let (ok, said) = harbor(dir.path(), args).await;
        assert!(ok && said.contains("mock answers") && said.contains("harbor chat scout"), "{said}");
        assert_eq!(on_it(&org, "laptop").await, (1, vec!["scout".to_owned()]));
    }

    // The org is called something else now, and this is the same computer in it.
    let name = format!("/v1/admin/orgs/{}/name", org.id);
    server.admin().post(&name, json!({"slug": "bread", "name": "Bread"})).await.ok();
    let person = format!("/v1/admin/orgs/{}/people/{}/name", org.id, org.me_id);
    server.admin().post(&person, json!({"handle": "baker", "name": "Me"})).await.ok();
    let (ok, said) = harbor(dir.path(), &["setup", "--no-service"]).await;
    assert!(ok, "{said}");
    assert_eq!(on_it(&org, "laptop").await, (1, vec!["scout".to_owned()]));
    // What it is called now is kept, so that signing in again later asks for the org by a name it has.
    let kept: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("harbor").join("person.json")).unwrap()).unwrap();
    assert_eq!((&kept["org"], &kept["org_id"]), (&json!("bread"), &json!(org.id)));
    assert_eq!(kept["person"], "baker");

    let _runner = at(&runner_program(), dir.path(), &["run"]).stderr(Stdio::null()).spawn().unwrap();
    let (ok, said) = harbor(dir.path(), &["ask", "scout", "hello there"]).await;
    assert!(ok && said.contains("hello there"), "{said}");
}

#[tokio::test]
async fn a_harness_that_does_not_answer_makes_no_agent_and_says_why() {
    let server = TestServer::start().await;
    let org = server.org("acme").await;
    let dir = signed_in(&org);
    let args = ["setup", "--harness", "/nowhere/harness", "--computer", "laptop", "--no-service"];
    let (ok, said) = harbor(dir.path(), &args).await;
    assert!(!ok && said.contains("nothing here answered") && said.contains("/nowhere/harness:"), "{said}");
    assert_eq!(on_it(&org, "laptop").await, (1, vec![]));
}

/// A runner taken away is not started over and over: launchd is told by a clean end, and systemd by a 77.
#[tokio::test]
async fn a_runner_that_was_removed_ends_as_whoever_keeps_it_up_understands() {
    let server = TestServer::start().await;
    let org = server.org("acme").await;
    let dir = signed_in(&org);
    let (ok, said) = harbor(dir.path(), &["setup", "--harness", "mock", "--computer", "laptop", "--no-service"]).await;
    assert!(ok, "{said}");
    let (ok, said) = harbor(dir.path(), &["computer", "remove", "laptop"]).await;
    assert!(ok, "{said}");
    for (args, code) in [(&["run"][..], 77), (&["run", "--refused-is-done"], 0)] {
        let out = at(&runner_program(), dir.path(), args).output().await.unwrap();
        assert_eq!(out.status.code(), Some(code), "{}", String::from_utf8_lossy(&out.stderr));
    }
}
