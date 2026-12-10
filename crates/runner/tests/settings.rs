//! Several runner programs changing one settings file at once, and where a runner keeps it when nothing says.
//! What `Settings::change` does with a file it cannot read is tested beside it, in the sdk.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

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
/// `runner key ...` with its keys kept as files in `dir`, and `key` on its standard input.
fn key(dir: &Path, words: &[&str], key: &str) -> std::process::Output {
    use std::io::Write;
    let mut cmd = Command::new(exe());
    cmd.arg("key").args(words).arg("--config").arg(dir.join("runner.json"));
    cmd.env("HARBOR_HOME", dir).env("HARBOR_TOKEN_STORE", "file").current_dir(std::env::temp_dir());
    for set in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX"] {
        cmd.env_remove(set);
    }
    cmd.env("OPENAI_API_KEY", "sk-from-the-environment").env_remove("CODEX_API_KEY");
    cmd.env_remove("GEMINI_API_KEY").env_remove("GOOGLE_API_KEY");
    for opencodes in ["OPENCODE", "OPENROUTER", "GROQ", "XAI", "DEEPSEEK", "MISTRAL"] {
        cmd.env_remove(format!("{opencodes}_API_KEY"));
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(key.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn listed(dir: &Path) -> Vec<(String, Option<String>, Option<String>)> {
    let out = key(dir, &["list", "--json"], "");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("sk-"), "a key is never shown: {text}");
    let list: Value = serde_json::from_str(&text).unwrap();
    let said = |v: &Value| v.as_str().map(str::to_owned);
    list["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| (h["harness"].as_str().unwrap().to_owned(), said(&h["from"]), said(&h["runs_on"])))
        .collect()
}

fn row(harness: &str, from: Option<&str>, runs_on: Option<&str>) -> (String, Option<String>, Option<String>) {
    (harness.to_owned(), from.map(str::to_owned), runs_on.map(str::to_owned))
}

#[test]
fn a_key_is_kept_from_standard_input_listed_without_being_shown_and_removed() {
    let dir = folder("keys");
    assert_eq!(
        listed(&dir),
        vec![
            row("claude", None, None),
            row("codex", Some("environment"), Some("key")),
            row("gemini", None, None),
            // opencode runs OpenAI's models too, on the same key.
            row("opencode", Some("environment"), Some("key")),
        ]
    );

    let out = key(&dir, &["set", "claude"], "sk-ant-kept\n");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("sk-ant-kept"), "the key is not said back");
    let file = dir.join("key-ANTHROPIC_API_KEY.token");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "sk-ant-kept");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(listed(&dir)[0], row("claude", Some("kept"), Some("key")));

    // Asked how it would be on its owner's own computer, before any runner there says so.
    let would: Value = serde_json::from_slice(&key(&dir, &["list", "--json", "--signed-in"], "").stdout).unwrap();
    assert_eq!((&would["signed_in"], &would["harnesses"][2]["runs_on"]), (&json!(true), &json!("sign-in")));
    assert_eq!(listed(&dir)[2], row("gemini", None, None));

    // On its owner's own computer, a harness with no key runs on what is signed in there.
    assert!(config(&dir, &["set", "signed_in", "on"]).status().unwrap().success());
    assert_eq!(listed(&dir)[2], row("gemini", None, Some("sign-in")));

    assert!(key(&dir, &["remove", "ANTHROPIC_API_KEY"], "").status.success());
    assert!(!file.exists());
    assert_eq!(listed(&dir)[0], row("claude", None, Some("sign-in")));

    // A key only opencode takes is kept by its own name, in either case.
    assert!(key(&dir, &["set", "openrouter_api_key"], "sk-or-kept").status.success());
    assert_eq!(std::fs::read_to_string(dir.join("key-OPENROUTER_API_KEY.token")).unwrap(), "sk-or-kept");
}

#[test]
fn a_key_that_is_empty_or_more_than_a_word_or_for_no_harness_is_not_kept() {
    let dir = folder("keys-refused");
    for (words, given, why) in [
        (["set", "claude"], "\n", "no key was given"),
        (["set", "claude"], "two words\n", "not a key"),
        (["set", "mock"], "sk-1\n", "there is no key `mock`"),
        (["set", "CLAUDE_CODE_USE_BEDROCK"], "1\n", "there is no key"),
    ] {
        let out = key(&dir, &words, given);
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && said.contains(why), "{words:?}: {said}");
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "nothing is kept");
}

fn exe() -> std::path::PathBuf {
    harbor_sdk::testing::under_test("HARBOR_RUNNER", env!("CARGO_BIN_EXE_runner"))
}
