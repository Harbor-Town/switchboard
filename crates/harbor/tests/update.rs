//! `harbor update`: which installer it runs for what a machine has, in what order, and when it runs none. The installers
//! here are stand-ins that write down that they ran; the real ones are run against each release candidate in the lab.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use axum::Router;
use axum::extract::State;
use axum::http::Uri;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use pretty_assertions::assert_eq;

struct Machine {
    dir: tempfile::TempDir,
    site: String,
    /// The public half of the key its site signs with.
    key: String,
}

fn program(at: &Path, text: &str) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(at, format!("#!/bin/sh\n{text}\n")).unwrap();
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A site whose newest release for this system is `newest`, and which has an installer of any name for any version.
async fn site(newest: &'static str) -> (String, String) {
    let pair = Ed25519KeyPair::generate().unwrap();
    let key = STANDARD.encode(pair.public_key().as_ref());
    let release = |version: &str| format!(r#"{{"latest": "{version}", "oldest_supported": "0.4.2"}}"#);
    // The other system's is one that no test here expects.
    let (app, switchboard) = if cfg!(target_os = "macos") { (newest, "7.7.7") } else { ("7.7.7", newest) };
    let latest = format!(r#"{{"releases": {{"app": {}, "switchboard": {}}}}}"#, release(app), release(switchboard));
    let signature = STANDARD.encode(pair.sign(latest.as_bytes()).as_ref());
    let answer = |State((latest, signature)): State<(String, String)>, uri: Uri| async move {
        match uri.path() {
            "/latest.json" => latest,
            "/latest.json.sig" => signature,
            path => format!("echo \"{path} $*\" >>\"$HOME/ran\"\n[ ! -e \"$HOME/fails\" ]\n"),
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(
        async move { axum::serve(listener, Router::new().fallback(answer).with_state((latest, signature))).await },
    );
    (url, key)
}

impl Machine {
    async fn new(newest: &'static str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        program(&dir.path().join("bin/sudo"), "exec \"$@\"");
        let (site, key) = site(newest).await;
        Self { dir, site, key }
    }

    fn switchboard(self, version: &str) -> Self {
        self.image(&format!("ghcr.io/harbor-town/switchboard:{version}"))
    }

    /// A switchboard whose container is there and does not run, made from this image.
    fn image(self, image: &str) -> Self {
        std::fs::create_dir(self.dir.path().join("switchboard")).unwrap();
        program(&self.dir.path().join("bin/docker"), &format!("[ \"$1\" = inspect ] && echo '{image}'"));
        self
    }

    fn server(self, version: &str) -> Self {
        program(&self.dir.path().join("runner/runner"), &format!("echo 'runner {version} (protocol 1)'"));
        self
    }

    fn computer(self, version: Option<&str>) -> Self {
        let place = self.dir.path().join(".local/share/harbor");
        program(&place.join("bin/runner"), "");
        program(&place.join("bin/harbor"), "echo \"harbor $*\" >>\"$HOME/ran\"");
        if let Some(version) = version {
            std::fs::write(place.join("version"), format!("{version}\n")).unwrap();
        }
        self
    }

    /// Whether it went well, what it said, and what was run, a line each.
    async fn update(&self, args: &[&str]) -> (bool, String, Vec<String>) {
        let at = self.dir.path();
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_harbor"))
            .arg("update")
            .args(args)
            .env("PATH", format!("{}:/usr/bin:/bin", at.join("bin").display()))
            .env("HOME", at)
            .env("HARBOR_HOME", at.join("settings"))
            .env("HARBOR_TOKEN_STORE", "file")
            .env("HARBOR_RELEASE_KEY", &self.key)
            .env("HARBOR_DOWNLOADS", &self.site)
            .env("HARBOR_SWITCHBOARD_DIR", at.join("switchboard"))
            .env("HARBOR_RUNNER_DIR", at.join("runner"))
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .unwrap();
        let ran = std::fs::read_to_string(at.join("ran")).unwrap_or_default();
        let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        (out.status.success(), said, ran.lines().map(|l| l.trim().to_owned()).collect())
    }
}

#[tokio::test]
async fn a_switchboard_is_brought_up_to_date_before_the_runner_beside_it() {
    let machine = Machine::new("0.5.0").await.server("0.4.3").switchboard("0.4.3");
    let (ok, said, ran) = machine.update(&[]).await;
    assert!(ok, "{said}");
    let [switchboard, runner] = &ran[..] else { panic!("{ran:?}") };
    assert!(switchboard.starts_with("/0.5.0/harbor-install-switchboard-0.5.0-linux.sh"), "{switchboard}");
    assert!(runner.starts_with("/0.5.0/harbor-install-0.5.0-linux.sh"), "{runner}");
}

#[tokio::test]
async fn a_runner_is_left_as_it_is_when_the_switchboards_installer_fails() {
    let machine = Machine::new("0.5.0").await.server("0.4.3").switchboard("0.4.3");
    std::fs::write(machine.dir.path().join("fails"), "").unwrap();
    let (ok, said, ran) = machine.update(&[]).await;
    assert!(!ok && said.contains("the installer of the switchboard stopped"), "{said}");
    assert_eq!(ran.len(), 1, "{ran:?}");
}

#[tokio::test]
async fn a_check_changes_nothing() {
    let machine = Machine::new("0.5.0").await.server("0.4.3");
    let (ok, said, ran) = machine.update(&["--check"]).await;
    assert!(ok && said.contains("0.4.3") && said.contains("0.5.0"), "{said}");
    assert_eq!(ran, Vec::<String>::new());
}

/// Whoever serves the files can name no release that was not signed.
#[tokio::test]
async fn a_newest_release_that_harbor_did_not_sign_is_not_installed() {
    let mut machine = Machine::new("0.5.0").await.server("0.4.3");
    machine.key = harbor_sdk::latest::KEY.into();
    let (ok, said, ran) = machine.update(&[]).await;
    assert!(!ok && said.contains("its signature is not Harbor's"), "{said}");
    assert_eq!(ran, Vec::<String>::new());
}

#[tokio::test]
async fn nothing_is_taken_back_to_an_older_release() {
    let machine = Machine::new("0.4.3").await.server("0.5.0");
    let (ok, said, ran) = machine.update(&[]).await;
    assert!(ok && said.contains("is left as it is"), "{said}");
    assert_eq!(ran, Vec::<String>::new());
    let (ok, said, ran) = machine.update(&["--to", "0.4.3"]).await;
    assert!(!ok && said.contains("is newer than 0.4.3"), "{said}");
    assert_eq!(ran, Vec::<String>::new());
}

#[tokio::test]
async fn a_switchboard_that_cannot_say_what_it_is_is_left_alone() {
    let machine = Machine::new("0.4.3").await.image("");
    let (ok, said, ran) = machine.update(&["--to", "0.4.3"]).await;
    assert!(!ok && said.contains("does not say which version it is"), "{said}");
    assert_eq!(ran, Vec::<String>::new());
}

/// Never moved to the public image without a word: its owner says where the new one is.
#[tokio::test]
async fn a_switchboard_from_a_registry_of_its_owners_is_told_its_new_image() {
    let machine = Machine::new("0.5.0").await.image("registry.corp/switchboard:0.4.3");
    let (ok, said, ran) = machine.update(&[]).await;
    assert!(!ok && said.contains("registry.corp/switchboard:0.4.3") && said.contains("--image"), "{said}");
    assert_eq!(ran, Vec::<String>::new());
    let (ok, said, ran) = machine.update(&["--image", "registry.corp/switchboard:0.5.0"]).await;
    assert!(ok, "{said}");
    assert!(ran[0].ends_with("--image registry.corp/switchboard:0.5.0"), "{ran:?}");
}

/// A person's computer is set up already: its programs are replaced, and the new one starts its runner. One whose
/// programs were as they should be keeps its runner, and the turns that is in the middle of.
#[tokio::test]
async fn a_persons_computer_starts_its_runner_anew_only_when_the_programs_changed() {
    let os = if cfg!(target_os = "macos") { "macos" } else { "linux" };
    let installer = format!("/0.4.4/harbor-install-computer-0.4.4-{os}.sh --no-setup");
    let machine = Machine::new("0.5.0").await.computer(None);
    let (ok, said, ran) = machine.update(&["--to", "0.4.4"]).await;
    assert!(ok, "{said}");
    assert_eq!(ran, std::slice::from_ref(&installer));
    std::fs::write(machine.dir.path().join(".local/share/harbor/restart"), "").unwrap();
    let (ok, said, ran) = machine.update(&["--to", "0.4.4"]).await;
    assert!(ok, "{said}");
    assert_eq!(ran, [installer.clone(), installer, "harbor update --started".to_owned()]);
}

#[tokio::test]
async fn a_machine_with_nothing_of_harbors_and_a_version_that_is_none_are_said_to_be_so() {
    let (ok, said, _) = Machine::new("0.5.0").await.update(&[]).await;
    assert!(!ok && said.contains("nothing for this to update"), "{said}");
    for to in [&["--to", "newest"][..], &["--to"], &["--to", "../0.4.3"], &["now"]] {
        let (ok, said, ran) = Machine::new("0.5.0").await.server("0.4.3").update(to).await;
        assert!(!ok && said.contains("harbor update [--check]"), "{said}");
        assert_eq!(ran, Vec::<String>::new());
    }
}
