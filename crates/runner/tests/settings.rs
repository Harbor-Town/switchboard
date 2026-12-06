//! Several runner programs changing one settings file at once, and where a runner keeps it when nothing says.
//! What `Settings::change` does with a file it cannot read is tested beside it, in the sdk.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pretty_assertions::assert_eq;
use serde_json::Value;

fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("settings-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `runner config ...` against `dir/runner.json`, as its own program.
fn config(dir: &Path, words: &[&str]) -> Command {
    let mut cmd = Command::new(exe());
    cmd.arg("config").args(words).arg("--config").arg(dir.join("runner.json"));
    cmd.env("HARBOR_HOME", dir)
        .env_remove("HARBOR_RUNNER_TOKEN")
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null());
    cmd
}

fn settings(dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("runner.json")).unwrap()).unwrap()
}

#[test]
fn programs_changing_the_file_at_once_each_keep_the_others_changes() {
    let dir = folder("together");
    // Twelve programs start together: eight each give a different agent a folder, four each change a setting.
    let agents: Vec<String> = (0..8).map(|n| format!("00000000-0000-0000-0000-00000000000{n}")).collect();
    let mut running = Vec::new();
    for (n, id) in agents.iter().enumerate() {
        let to = dir.join(format!("work/{n}"));
        running.push(config(&dir, &["agent", id, to.to_str().unwrap()]).stderr(Stdio::piped()).spawn().unwrap());
    }
    for (key, value) in [("model", "tiny"), ("harness", "mock"), ("sandbox", "off"), ("tools", "off")] {
        running.push(config(&dir, &["set", key, value]).stderr(Stdio::piped()).spawn().unwrap());
    }
    for child in running {
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    let now = settings(&dir);
    assert_eq!(now["agents"].as_object().unwrap().len(), 8, "every agent's folder is kept: {now}");
    assert_eq!(
        (now["model"].as_str(), now["harness"].as_str(), now["sandbox"].as_bool(), now["tools"].as_bool()),
        (Some("tiny"), Some("mock"), Some(false), Some(false)),
        "every setting is kept: {now}"
    );
}

#[test]
fn with_nothing_said_the_settings_are_in_the_one_folder_the_system_gives_harbor() {
    let home = folder("home");
    let mut cmd = Command::new(exe());
    cmd.args(["config", "path"])
        .env_remove("HARBOR_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("APPDATA", home.join("AppData/Roaming"))
        .env("LOCALAPPDATA", home.join("AppData/Local"));
    // Windows gives a program its settings folder only where the person's AppData is, as every real one's is.
    for dir in ["AppData/Roaming", "AppData/Local"] {
        std::fs::create_dir_all(home.join(dir)).unwrap();
    }
    let out = cmd.output().unwrap();
    let path = String::from_utf8(out.stdout).unwrap();
    let path = Path::new(path.trim());
    let want = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/town.harbor.Harbor")
    } else if cfg!(windows) {
        home.join("AppData/Local/Harbor/config")
    } else {
        home.join(".config/harbor")
    };
    assert_eq!(path, want.join("runner.json"));
}

/// The runner under test: the one cargo built, or a released one that HARBOR_RUNNER names.
fn exe() -> std::path::PathBuf {
    harbor_sdk::testing::under_test("HARBOR_RUNNER", env!("CARGO_BIN_EXE_runner"))
}
