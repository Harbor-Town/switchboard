//! `harbor rotate`, the built command, against a test switchboard: what is in `.harbor.json` and which tokens still
//! work, when it succeeds and when it fails partway.

use std::path::PathBuf;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::testing::{Client, Org};

/// A folder with a `.harbor.json` for `org`, holding these tokens.
fn folder(org: &Org, name: &str, person: &str, runner: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("harbor-cli-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".harbor.json"), json!({"url": org.url(), "person_token": person, "runner_token": runner}).to_string()).unwrap();
    dir
}

fn saved(dir: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join(".harbor.json")).unwrap()).unwrap()
}

/// Run `harbor rotate` in `dir`. Gives whether it succeeded, and everything it printed.
async fn rotate(dir: &std::path::Path) -> (bool, String) {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_harbor")).arg("rotate").current_dir(dir).output().await.expect("harbor runs");
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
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
    assert_eq!(states(&org.me).await, (1, 1), "the person's old token works, and the new one made on the way is revoked");
    std::fs::remove_dir_all(&dir).unwrap();
}
