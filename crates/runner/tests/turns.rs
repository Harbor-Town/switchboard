//! The runner end to end: the built binary, signed in to a test switchboard, giving its agents' turns to the mock harness.

use futures_util::StreamExt;
use harbor_sdk::testing::{Caller, Hold, Org, PATIENCE, Stream, TestServer};
use pretty_assertions::assert_eq;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::process::{Child, Command};

/// The runner for `org`'s runner `local`, with these flags and these settings for the mock harness. It is killed
/// when dropped.
fn runner(org: &Org, flags: &[&str], env: &[(&str, &str)]) -> Child {
    runner_at(org.url(), org, flags, env)
}

/// The same, that reaches the switchboard at this address.
fn runner_at(url: &str, org: &Org, flags: &[&str], env: &[(&str, &str)]) -> Child {
    Command::new(exe())
        .args(["run", "--url", url])
        .args(flags)
        .args(NO_SANDBOX)
        .env("HARBOR_RUNNER_TOKEN", &org.runner.token)
        .env("HARBOR_HOME", home())
        .env("HARBOR_AGENTS", place())
        // The mock harness is on no key, whatever the one running the tests keeps in their environment for real ones.
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .current_dir(std::env::temp_dir())
        // A harness that will not stop is given half a second, not the five a real one is.
        .env("HARBOR_STOP_GRACE_MS", "500")
        // And it looks at its settings file five times a second, not every two seconds.
        .env("HARBOR_SETTINGS_POLL_MS", "200")
        .envs(env.iter().copied())
        .kill_on_drop(true)
        .spawn()
        .expect("the runner starts")
}

/// A Mac always has a sandbox, and these tests run their harnesses in it. Elsewhere there may be none, and a runner
/// with none runs nothing until it is told it may.
const NO_SANDBOX: &[&str] = if cfg!(target_os = "macos") { &[] } else { &["--unrestricted"] };

/// Where these runners keep their own files, instead of the real one of whoever runs the tests.
fn home() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("harbor-home-{}", std::process::id()))
}

/// What these runners have instead of `~/Harbor`.
fn place() -> std::path::PathBuf {
    let place = std::env::temp_dir().join(format!("harbor-place-{}", std::process::id()));
    std::fs::create_dir_all(&place).unwrap();
    dunce::canonicalize(place).unwrap()
}

/// Where their agents work.
fn agents() -> std::path::PathBuf {
    place().join("agents")
}

/// Whether this machine has one. Where it has none nothing is closed, and nothing asked for. GitHub's all have.
#[cfg(unix)]
fn has_sandbox() -> bool {
    ["/usr/bin/sandbox-exec", "/usr/bin/bwrap"].iter().any(|program| std::path::Path::new(program).exists())
}

/// A new folder for one test.
fn folder(name: &str, org: &Org) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("harbor-{name}-{}", org.runner_id));
    std::fs::create_dir_all(&dir).unwrap();
    // The path as a person would write it: on Windows, std's own is `\\?\C:\...`, a form no program is given.
    dunce::canonicalize(dir).unwrap()
}

/// The runner for `org`'s runner `local`, as a person's own: going by a settings file in `dir`, its token kept in a
/// file beside it.
fn runner_with_settings(org: &Org, dir: &std::path::Path, settings: Value, flags: &[&str]) -> Child {
    runner_with_settings_and(org, dir, settings, flags, &[])
}

/// The same, with these variables.
fn runner_with_settings_and(
    org: &Org,
    dir: &std::path::Path,
    settings: Value,
    flags: &[&str],
    env: &[(&str, &str)],
) -> Child {
    let mut all =
        json!({"url": org.url(), "token": {"in": "file", "path": dir.join("runner.token")}, "harness": "mock"});
    all.as_object_mut().unwrap().extend(settings.as_object().unwrap().clone());
    std::fs::write(dir.join("runner.toml"), toml::to_string(&all).unwrap()).unwrap();
    std::fs::write(dir.join("runner.token"), format!("{} {}", org.runner.token, org.url())).unwrap();
    Command::new(exe())
        .args(["run", "--config"])
        .arg(dir.join("runner.toml"))
        .args(flags)
        .env_remove("HARBOR_RUNNER_TOKEN")
        .env("HARBOR_HOME", home())
        .env("HARBOR_AGENTS", place())
        .env("HARBOR_SETTINGS_POLL_MS", "200")
        .envs(env.iter().copied())
        .current_dir(std::env::temp_dir())
        .kill_on_drop(true)
        .spawn()
        .expect("the runner starts")
}

fn config(dir: &std::path::Path, words: &[&str]) -> std::process::Output {
    std::process::Command::new(exe())
        .args(["config", "--config"])
        .arg(dir.join("runner.toml"))
        .args(words)
        .output()
        .unwrap()
}

/// The runner's setting that has its mock harnesses hold their turns until `hold` is released.
fn held(hold: &Hold) -> [(&str, &str); 1] {
    [("MOCK_HOLD", hold.path().to_str().unwrap())]
}

/// Everything on the stream about `task`, up to and including the first that `last` accepts.
async fn turn_until(stream: &mut Stream, task: &str, last: impl Fn(&Value) -> bool) -> Vec<Value> {
    let mut seen = Vec::new();
    loop {
        let e = stream.next().await;
        if e["task"] == task || e["body"]["closes"] == task {
            let done = last(&e);
            seen.push(e);
            if done {
                return seen;
            }
        }
    }
}

/// Everything on the stream about `task`, up to and including the reply that closes it.
async fn turn(stream: &mut Stream, task: &str) -> Vec<Value> {
    turn_until(stream, task, |e| e["kind"] == "message").await
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events.iter().filter_map(|e| e["kind"].as_str()).filter(|k| *k != "delta").collect()
}

fn reply(events: &[Value]) -> &Value {
    &events.last().unwrap()["body"]
}

async fn ask_and_wait(org: &Org, stream: &mut Stream, agent: &str, text: &str) -> Value {
    let task = org.ask(agent, text).await;
    stream.reply_to(&task).await["body"].clone()
}

#[rstest]
#[case::tools_allowed(&[], "allowed", "completed")]
#[case::tools_refused(&["--no-tools"], "refused", "failed")]
#[tokio::test]
async fn a_question_is_answered_with_the_harness_turn_on_the_stream(
    #[case] flags: &[&str],
    #[case] tool: &str,
    #[case] status: &str,
) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    // The turn is held after its first word until that word has come as a delta: a reply typed all at once may be
    // over before any is sent.
    let hold = Hold::new();
    let _runner = runner(&org, flags, &held(&hold));
    let task = org.ask(&fox, "hello").await;
    let mut events = turn_until(&mut stream, &task, |e| e["kind"] == "delta").await;
    hold.release();
    events.extend(turn(&mut stream, &task).await);

    assert_eq!(kinds(&events), vec!["task.started", "step", "step", "message"]);
    // A delta has no place among the events (PROTOCOL.md), so it may come between the two steps: they are found
    // among the stored events only.
    let stored: Vec<&Value> = events.iter().filter(|e| e["kind"] != "delta").collect();
    assert_eq!(
        stored[1]["body"],
        json!({"type": "tool_call", "id": "call-1", "title": "Look around", "kind": "read", "status": "pending"})
    );
    assert_eq!(stored[2]["body"], json!({"type": "tool_call_update", "id": "call-1", "status": status}));
    let text = reply(&events)["text"].as_str().unwrap();
    assert_eq!(text, format!("Mock turn 1 (tool {tool}). You said: @me says: hello"));
    let typed: String =
        events.iter().filter(|e| e["kind"] == "delta").map(|e| e["body"]["text"].as_str().unwrap()).collect();
    assert!(!typed.is_empty() && text.starts_with(&typed), "the deltas are the reply as it was typed: {typed:?}");
    assert_eq!((reply(&events).get("stopped"), events.last().unwrap()["actor"].as_str()), (None, Some(fox.as_str())));
    assert_eq!(org.task(&task).await["state"], "closed");
}

#[tokio::test]
async fn a_question_asked_while_the_runner_was_away_is_answered_when_it_starts() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let task = org.ask(&fox, "are you there").await;
    let _runner = runner(&org, &[], &[]);
    assert_eq!(
        stream.reply_to(&task).await["body"]["text"],
        "Mock turn 1 (tool allowed). You said: @me says: are you there"
    );
}

/// Started by the system, as the one the app keeps going in the background is: what an agent needs is known to the
/// person's login shell alone, and to who set the runner up. A token of Harbor's in that shell is not the runner's.
#[cfg(unix)]
#[tokio::test]
async fn a_runner_the_system_starts_has_what_the_persons_shell_has() {
    use std::os::unix::fs::PermissionsExt;

    let org = Org::new().await;
    let dir = folder("shell-env", &org);
    let program = |name: &str, text: &str| {
        std::fs::write(dir.join(name), text).unwrap();
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir.join(name)
    };
    let mock = env!("CARGO_BIN_EXE_mock-harness");
    let shell = program(
        "shell",
        &format!(
            "#!/bin/sh\nexport MINE='{mock}' HARBOR_RUNNER_TOKEN=x HARBOR_HOME=/x XDG_CONFIG_HOME=/x\nexec /bin/sh -c \"$4\"\n"
        ),
    );
    program("my-harness", "#!/bin/sh\nexec \"$MINE\"\n");
    let all = json!({"url": org.url(), "token": {"in": "file", "path": dir.join("runner.token")}, "harness": "my-harness", "harness_key": "none", "sandbox": false});
    std::fs::write(dir.join("runner.toml"), toml::to_string(&all).unwrap()).unwrap();
    std::fs::write(dir.join("runner.token"), format!("{} {}", org.runner.token, org.url())).unwrap();
    let _runner = Command::new(exe())
        .args(["run", "--config"])
        .arg(dir.join("runner.toml"))
        .args(["--shell-env", "--path-first"])
        .arg(&dir)
        .env_clear()
        .envs([("PATH", "/usr/bin:/bin".as_ref()), ("SHELL", shell.as_os_str()), ("HARBOR_HOME", home().as_ref())])
        .kill_on_drop(true)
        .spawn()
        .expect("the runner starts");
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let text = ask_and_wait(&org, &mut stream, &fox, "hello").await["text"].as_str().unwrap().to_owned();
    assert!(text.starts_with("Mock turn 1"), "{text}");
}

#[tokio::test]
async fn an_agent_made_while_the_runner_runs_is_hosted_and_one_changed_begins_a_new_session() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &[], &[]);
    ask_and_wait(&org, &mut stream, &fox, "one").await;
    // The runner has answered, so it is following the stream: what follows reaches it live.
    let owl = org.agent("owl").await;
    assert_eq!(
        ask_and_wait(&org, &mut stream, &owl, "hi").await["text"],
        "Mock turn 1 (tool allowed). You said: @me says: hi"
    );
    assert!(
        ask_and_wait(&org, &mut stream, &fox, "two").await["text"].as_str().unwrap().starts_with("Mock turn 2 "),
        "an unchanged agent keeps its session"
    );
    org.me.post(&format!("/v1/agents/{fox}"), json!({"instructions": "Be brief."})).await.ok();
    assert!(
        ask_and_wait(&org, &mut stream, &fox, "three").await["text"].as_str().unwrap().starts_with("Mock turn 1 "),
        "a changed agent begins again"
    );
}

/// A harness with no key that is signed in to nothing says so when asked for a session. The one who asked is told
/// what to do about it, and is not left waiting.
#[tokio::test]
async fn an_agent_whose_harness_is_not_signed_in_says_how_to_mend_it() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &[], &[("MOCK_SIGNED_OUT", "1")]);

    let task = org.ask(&fox, "hello").await;
    let events = turn(&mut stream, &task).await;
    assert_eq!(kinds(&events), vec!["task.started", "message"]);
    let text = reply(&events)["text"].as_str().unwrap();
    assert!(text.contains("not signed in on my runner's machine") && !text.contains("-32000"), "{text}");
    assert_eq!((&reply(&events)["failed"], org.task(&task).await["state"].as_str()), (&json!(true), Some("closed")));
}

/// A runner shared with the org tells the switchboard it keeps to API keys, which is when others may ask its agents,
/// and starts a harness on a key alone: an agent whose harness has none, or is opencode, answers whoever asked with
/// why, and nothing is run.
#[tokio::test]
async fn a_shared_runner_takes_the_orgs_asks_and_starts_nothing_without_an_api_key() {
    let mut org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    // Shared from when it is made, which is the only time that is said.
    let it = org.me.post("/v1/runners", json!({"name": "shared", "open_to_org": true})).await.ok();
    org.runner = Caller::new(org.url(), it["token"].as_str().unwrap());
    org.runner_id = it["id"].as_str().unwrap().to_owned();
    let made = async |handle: &str, harness: &str| {
        org.agent_with(json!({"handle": handle, "harness": harness})).await.ok()["id"].as_str().unwrap().to_owned()
    };
    let (owl, fox, kit) = (made("owl", "mock").await, made("fox", "claude").await, made("kit", "opencode").await);
    assert_eq!(bob.post("/v1/messages", json!({"to": [owl], "text": "hi"})).await.status, 403);

    let mut stream = org.me.stream(None).await;
    // No key of Claude's anywhere, whatever the one running the tests keeps for real.
    let none = [("HARBOR_TOKEN_STORE", "file"), ("CLAUDE_CODE_USE_BEDROCK", "0"), ("CLAUDE_CODE_USE_VERTEX", "0")];
    let _runner = runner(&org, &[], &none);
    stream.until(|e| e["kind"] == "runner.changed" && e["body"]["keys_only"] == true).await;
    let key = json!({"name": "XAI_API_KEY", "sealed": "any"});
    let said = org.me.post(&format!("/v1/runners/{}/key", org.runner_id), key).await;
    assert_eq!(said.status, 422, "no harness there would run on it");
    // Bob's conversations with the agents are his: he reads them on a stream of his own.
    let mut bobs = bob.stream(None).await;

    let asked = async |who: &Caller, stream: &mut Stream, agent: &str| {
        let sent = who.post("/v1/messages", json!({"to": [agent], "text": "hello"})).await.ok();
        let task = sent["body"]["opens"][0]["task"].as_str().unwrap().to_owned();
        (turn(stream, &task).await, task)
    };
    let (events, _) = asked(&bob, &mut bobs, &owl).await;
    assert!(reply(&events)["text"].as_str().unwrap().starts_with("Mock turn 1 "), "{events:?}");
    for (agent, says) in
        [(&fox, "starts claude on an API key alone"), (&kit, "opencode on a shared runner is coming soon")]
    {
        let (events, task) = asked(&bob, &mut bobs, agent).await;
        assert_eq!(kinds(&events), vec!["task.started", "message"], "no step, no delta: no harness ran");
        let text = reply(&events)["text"].as_str().unwrap();
        assert!(text.contains("my runner is shared with the space") && text.contains(says), "{text}");
        assert_eq!(
            (&reply(&events)["failed"], org.task(&task).await["state"].as_str()),
            (&json!(true), Some("closed"))
        );
    }
}

/// `runner sign-in mock ...` with the mock harness signed in once `file` exists. Gives whether it succeeded and what
/// it printed.
async fn sign_in(file: &std::path::Path, words: &[&str]) -> (bool, String) {
    let out = Command::new(exe())
        .args(["sign-in", "mock"])
        .args(words)
        .env("MOCK_SIGN_IN", file)
        .env("HARBOR_HOME", home())
        .env("HARBOR_AGENTS", place())
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
}

/// A harness is signed in by a way it offers itself, and an agent that could not answer for want of it then does,
/// with no restart of the runner.
#[rstest]
#[case::the_harness_does_it_when_asked("mock-login", "by itself")]
#[case::a_login_command_of_its_own_is_run("mock-command", "by its command")]
#[tokio::test]
async fn a_harness_signed_in_from_the_runner_answers_at_the_next_task(#[case] way: &str, #[case] how: &str) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let file = folder("sign-in", &org).join("signed-in");
    let _runner = runner(&org, &[], &[("MOCK_SIGN_IN", file.to_str().unwrap())]);

    let task = org.ask(&fox, "hello").await;
    let text = reply(&turn(&mut stream, &task).await)["text"].as_str().unwrap().to_owned();
    assert!(text.contains("not signed in on my runner's machine"), "{text}");

    let (ok, said) = sign_in(&file, &[way]).await;
    assert!(ok && said.contains("mock is signed in on this machine"), "{said}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), how);

    let answer = ask_and_wait(&org, &mut stream, &fox, "hello again").await;
    assert_eq!(answer["failed"], Value::Null, "{answer}");
}

/// The ways are the harness's own, listed for a program to draw as buttons. A key is not a sign-in, and a way the
/// harness does not offer is refused; neither signs anything in.
#[tokio::test]
async fn the_ways_to_sign_a_harness_in_are_listed_and_only_those_are_done() {
    let org = Org::new().await;
    let file = folder("sign-in-list", &org).join("signed-in");

    let (ok, said) = sign_in(&file, &["--list", "--json"]).await;
    assert!(ok, "{said}");
    let listed: Value = serde_json::from_str(&said).unwrap();
    let ways: Vec<(&str, &str, &str)> = listed["methods"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["id"].as_str().unwrap(), m["name"].as_str().unwrap(), m["kind"].as_str().unwrap()))
        .collect();
    assert_eq!(
        (listed["harness"].as_str(), ways),
        (
            Some("mock"),
            vec![
                ("mock-login", "Mock account", "sign-in"),
                ("mock-key", "API key", "key"),
                ("mock-command", "Mock login", "command")
            ]
        )
    );

    let (ok, said) = sign_in(&file, &["mock-key"]).await;
    assert!(!ok && said.contains("runner key set mock"), "{said}");
    let (ok, said) = sign_in(&file, &["mock-other"]).await;
    assert!(!ok && said.contains("offers no `mock-other`"), "{said}");
    let (ok, said) = sign_in(&file, &[]).await;
    assert!(!ok && said.contains("runner sign-in mock mock-login") && said.contains("say which way"), "{said}");
    assert!(!file.exists());
}

/// The switchboard lets a harness label hold a path, so an agent can name a real program. The runner must not run it.
#[tokio::test]
async fn an_agent_set_to_a_harness_the_runner_does_not_know_is_refused_and_nothing_runs() {
    let org = Org::new().await;
    // With / for \\ on Windows, which takes either: a label never holds a \\.
    let program = env!("CARGO_BIN_EXE_mock-harness").replace('\\', "/");
    let fox =
        org.agent_with(json!({"handle": "fox", "harness": program})).await.ok()["id"].as_str().unwrap().to_owned();
    let owl = org.agent_with(json!({"handle": "owl", "harness": "mock"})).await.ok()["id"].as_str().unwrap().to_owned();
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &[], &[]);

    let task = org.ask(&fox, "hello").await;
    let events = turn(&mut stream, &task).await;
    assert_eq!(kinds(&events), vec!["task.started", "message"], "no step, no delta: no harness ran");
    let text = reply(&events)["text"].as_str().unwrap();
    assert!(text.contains(&format!("the harness `{program}`, which my runner does not know")), "{text}");
    assert_eq!(org.task(&task).await["state"], "closed", "the one who asked is not left waiting");
    assert!(
        ask_and_wait(&org, &mut stream, &owl, "hello").await["text"].as_str().unwrap().starts_with("Mock turn 1 "),
        "a known label is looked up and run"
    );
}

#[rstest]
#[case::the_harness_obeys(&[])]
#[case::the_harness_hangs(&[("MOCK_IGNORE_CANCEL", "1")])]
#[tokio::test]
async fn a_turn_asked_to_stop_closes_with_what_it_had_and_stopped(#[case] env: &[(&str, &str)]) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    // The turn is held after its first word, so the stop lands partway however slow the machine.
    let hold = Hold::new();
    let _runner = runner(&org, &[], &[env, &held(&hold)].concat());
    let task = org.ask(&fox, "write a long answer").await;
    stream.until(|e| e["kind"] == "delta" && e["task"] == task).await;
    org.me.post(&format!("/v1/tasks/{task}/stop"), json!({})).await.ok();

    let body = stream.reply_to(&task).await["body"].clone();
    let text = body["text"].as_str().unwrap();
    assert_eq!(body["stopped"], true);
    assert!(text.starts_with("Mock") && !text.contains("You said"), "the reply is as far as it got: {text:?}");
    hold.release();
    // A harness that would not stop was killed, so the next turn is the first of a new one.
    let next = if env.is_empty() { "Mock turn 2 " } else { "Mock turn 1 " };
    assert!(ask_and_wait(&org, &mut stream, &fox, "again").await["text"].as_str().unwrap().starts_with(next));
}

#[tokio::test]
async fn a_task_stopped_before_its_turn_comes_is_closed_without_running() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    // The first turn is held until the stop is on the stream, so the second is still waiting when it lands.
    let hold = Hold::new();
    let _runner = runner(&org, &[], &held(&hold));
    let first = org.ask(&fox, "first").await;
    stream.until(|e| e["kind"] == "task.started" && e["task"] == first).await;
    let second = org.ask(&fox, "second").await;
    org.me.post(&format!("/v1/tasks/{second}/stop"), json!({})).await.ok();
    stream.until(|e| e["kind"] == "task.stop" && e["task"] == second).await;
    hold.release();

    assert_eq!(stream.reply_to(&first).await["body"].get("stopped"), None);
    let body = stream.reply_to(&second).await["body"].clone();
    assert_eq!((&body["text"], &body["stopped"]), (&json!("(Stopped before I started.)"), &json!(true)));
    assert!(!org.log().await.iter().any(|e| e["kind"] == "task.started" && e["task"] == second), "it never started");
}

/// Each agent works in a folder of its own, named by its id. A file from before has its folder in it, which is passed over.
#[tokio::test]
async fn each_agent_works_in_the_one_folder_named_by_its_id() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let dir = folder("settings", &org);
    let mut stream = org.me.stream(None).await;
    let old = json!({"version": 1, "sandbox": false, "folder": dir, "agents": {&fox: {"handle": "fox", "folder": dir.join("fox")}}});
    let _runner = runner_with_settings(&org, &dir, old, &[]);
    for agent in [&fox, &owl] {
        let said = ask_and_wait(&org, &mut stream, agent, "!cwd").await["text"].as_str().unwrap().to_owned();
        assert_eq!(said, format!("cwd {}", agents().join(agent).display()));
    }
    let saved: Value = toml::from_str(&std::fs::read_to_string(dir.join("runner.toml")).unwrap()).unwrap();
    assert_eq!(saved["agents"], json!({&fox: {"handle": "fox"}, &owl: {"handle": "owl"}}));
}

/// The settings say whether tools are allowed, and a run's flag overrides them without changing the file.
#[rstest]
#[case::as_the_file_says(json!({"tools": false}), &[], "refused")]
#[case::allowed_unless_it_says_otherwise(json!({}), &[], "allowed")]
#[case::a_flag_over_the_file(json!({}), &["--no-tools"], "refused")]
#[tokio::test]
async fn tools_are_allowed_or_not_as_the_settings_and_the_flags_say(
    #[case] settings: Value,
    #[case] flags: &[&str],
    #[case] tool: &str,
) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = folder("tools", &org);
    let mut stream = org.me.stream(None).await;
    let mut settings = settings;
    settings["sandbox"] = json!(false);
    let _runner = runner_with_settings(&org, &dir, settings.clone(), flags);
    assert_eq!(
        ask_and_wait(&org, &mut stream, &fox, "hello").await["text"],
        format!("Mock turn 1 (tool {tool}). You said: @me says: hello")
    );
    let saved: Value = toml::from_str(&std::fs::read_to_string(dir.join("runner.toml")).unwrap()).unwrap();
    assert_eq!(
        saved["tools"],
        settings.get("tools").cloned().unwrap_or(json!(true)),
        "a flag is never written to the file"
    );
}

/// An agent set to ask has what its harness asks passed on, and its turn waits for the owner.
#[rstest]
#[case::yes(Some("yes"), "allowed", None)]
#[case::no(Some("no"), "refused", None)]
#[case::nobody_answers(None, "refused", Some("expired"))]
#[tokio::test]
async fn an_agent_set_to_ask_waits_for_its_owner(
    #[case] option: Option<&str>,
    #[case] tool: &str,
    #[case] ended: Option<&str>,
) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = folder(&format!("ask-{tool}-{}", option.is_some()), &org);
    let mut stream = org.me.stream(None).await;
    let settings = json!({"version": 2, "sandbox": false, "agents": {&fox: {"approve": "ask"}}});
    let wait = if option.is_some() { "60000" } else { "300" };
    let _runner = runner_with_settings_and(&org, &dir, settings, &[], &[("HARBOR_ANSWER_WAIT_MS", wait)]);
    let task = org.ask(&fox, "hello").await;
    let asked = turn_until(&mut stream, &task, |e| e["body"]["type"] == "permission").await.pop().unwrap();
    assert_eq!(
        asked["body"],
        json!({"type": "permission", "id": "ask-9001", "call": "call-1", "title": "Look around", "kind": "read", "paths": ["/work/notes"],
            "options": [{"id": "yes", "name": "Allow", "kind": "allow_once"}, {"id": "no", "name": "Reject", "kind": "reject_once"}]})
    );
    if let Some(option) = option {
        let answer = |ask: &str, option: &str| {
            let (me, path, body) = (&org.me, format!("/v1/tasks/{task}/answer"), json!({"ask": ask, "option": option}));
            async move { me.post(&path, body).await.ok() }
        };
        // To another question, and with no such option: neither is taken for the answer.
        answer("ask-1", "yes").await;
        answer("ask-9001", "perhaps").await;
        answer("ask-9001", option).await;
    }
    let rest = turn(&mut stream, &task).await;
    let said =
        rest.iter().find(|e| e["body"]["type"] == "permission_update").map(|e| e["body"]["status"].as_str().unwrap());
    assert_eq!(said, ended);
    assert_eq!(rest.last().unwrap()["body"]["text"], format!("Mock turn 1 (tool {tool}). You said: @me says: hello"));
}

/// What is set is what holds from the next turn on, in a new session, as a harness keeps what it was always allowed.
#[tokio::test]
async fn what_an_agent_may_do_changes_at_its_next_turn() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = folder("ask-changed", &org);
    let mut stream = org.me.stream(None).await;
    // A file looked at only once an hour: it is the turn that reads it again.
    let _runner =
        runner_with_settings_and(&org, &dir, json!({"sandbox": false}), &[], &[("HARBOR_SETTINGS_POLL_MS", "3600000")]);
    let said = |tool: &str| format!("Mock turn 1 (tool {tool}). You said: @me says: hello");
    assert_eq!(ask_and_wait(&org, &mut stream, &fox, "hello").await["text"], said("allowed"));
    assert!(config(&dir, &["approve", "@fox", "deny"]).status.success());
    assert_eq!(ask_and_wait(&org, &mut stream, &fox, "hello").await["text"], said("refused"));
    assert!(!config(&dir, &["approve", "@owl", "deny"]).status.success());
    // By its id too, which is what the app goes by.
    assert!(config(&dir, &["approve", &fox, "allow"]).status.success());
    assert_eq!(ask_and_wait(&org, &mut stream, &fox, "hello").await["text"], said("allowed"));
}

/// A clarifying question is passed on whatever the agent's setting is, and its form comes back as it was filled in.
#[rstest]
#[case::answered(Some(json!({"question_0": "Blue"})), json!({"action": "accept", "content": {"question_0": "Blue"}}))]
#[case::left(Some(Value::Null), json!({"action": "decline"}))]
#[case::nobody_answers(None, json!({"action": "decline"}))]
#[tokio::test]
async fn a_clarifying_question_is_passed_on_and_its_answer_back(#[case] form: Option<Value>, #[case] told: Value) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = folder("clarify", &org);
    let mut stream = org.me.stream(None).await;
    let settings = json!({"version": 2, "sandbox": false, "agents": {&fox: {"approve": "deny"}}});
    let wait = if form.is_some() { "60000" } else { "300" };
    let env = [("HARBOR_ANSWER_WAIT_MS", wait), ("MOCK_TOOL", "0")];
    let _runner = runner_with_settings_and(&org, &dir, settings, &[], &env);
    let task = org.ask(&fox, "!ask").await;
    let asked = turn_until(&mut stream, &task, |e| e["body"]["type"] == "form").await.pop().unwrap();
    assert_eq!((&asked["body"]["id"], &asked["body"]["message"]), (&json!("ask-8001"), &json!("Which one?")));
    assert_eq!(asked["body"]["form"]["properties"]["question_0"]["oneOf"][1]["const"], "Blue");
    if let Some(form) = form {
        let path = format!("/v1/tasks/{task}/answer");
        // Leave to do something is no answer to it.
        org.me.post(&path, json!({"ask": "ask-8001", "option": "yes"})).await.ok();
        org.me.post(&path, json!({"ask": "ask-8001", "form": form})).await.ok();
    }
    let rest = turn(&mut stream, &task).await;
    assert_eq!(rest.last().unwrap()["body"]["text"], format!("told {told}"));
}

/// The owner alone may answer, so where they do not read what is asked it is refused at once.
#[tokio::test]
async fn a_question_the_owner_cannot_read_is_refused_at_once() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let dir = folder("ask-unread", &org);
    let mut heard = org.runner.stream(None).await;
    let settings = json!({"version": 2, "sandbox": false, "agents": {&fox: {"approve": "ask"}}});
    let _runner = runner_with_settings(&org, &dir, settings, &[]);
    // From one agent to another, in a conversation of their own.
    let sent = org.runner.post("/v1/messages", json!({"as": owl, "to": [fox], "text": "hello"})).await.ok();
    let task = sent["body"]["opens"][0]["task"].as_str().unwrap().to_owned();
    let all = turn(&mut heard, &task).await;
    assert!(
        all.iter()
            .any(|e| e["body"] == json!({"type": "permission_update", "id": "ask-9001", "status": "unreachable"}))
    );
    assert!(all.last().unwrap()["body"]["text"].as_str().unwrap().contains("(tool refused)"));
}

/// The time a harness waits for a person is not its own.
#[tokio::test]
async fn waiting_for_an_answer_does_not_count_towards_a_turn() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = folder("ask-long", &org);
    let mut stream = org.me.stream(None).await;
    let settings = json!({"version": 2, "sandbox": false, "agents": {&fox: {"approve": "ask"}}});
    let env = [("HARBOR_ANSWER_WAIT_MS", "3000"), ("HARBOR_TURN_LIMIT_MS", "1500")];
    let _runner = runner_with_settings_and(&org, &dir, settings, &[], &env);
    let task = org.ask(&fox, "hello").await;
    let all = turn(&mut stream, &task).await;
    assert!(all.last().unwrap()["body"]["text"].as_str().unwrap().contains("(tool refused)"), "{all:?}");
}

/// A turn that waits for an answer can still be stopped.
#[tokio::test]
async fn a_turn_that_asks_is_stopped_while_it_waits() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = folder("ask-stop", &org);
    let mut stream = org.me.stream(None).await;
    let settings = json!({"version": 2, "sandbox": false, "agents": {&fox: {"approve": "ask"}}});
    let _runner = runner_with_settings(&org, &dir, settings, &[]);
    let task = org.ask(&fox, "hello").await;
    turn_until(&mut stream, &task, |e| e["body"]["type"] == "permission").await;
    org.me.post(&format!("/v1/tasks/{task}/stop"), json!({})).await.ok();
    let rest = turn(&mut stream, &task).await;
    assert!(
        rest.iter().any(|e| e["body"] == json!({"type": "permission_update", "id": "ask-9001", "status": "cancelled"}))
    );
    assert_eq!(rest.last().unwrap()["body"]["stopped"], true);
}

#[test]
fn a_runner_with_no_settings_says_how_to_sign_in() {
    let dir = std::env::temp_dir().join(format!("harbor-none-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = std::process::Command::new(exe())
        .arg("run")
        .env_remove("HARBOR_RUNNER_TOKEN")
        .env("HARBOR_HOME", &dir)
        .current_dir(&dir)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && said.contains("runner login --url"), "{said}");
}

#[test]
fn the_runner_says_its_version_and_shows_its_settings() {
    let dir = std::env::temp_dir().join(format!("harbor-show-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let version = std::process::Command::new(exe()).arg("--version").output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        format!("runner {} (protocol 1)", env!("CARGO_PKG_VERSION"))
    );
    assert!(config(&dir, &["set", "sandbox", "off"]).status.success());
    let shown: Value = serde_json::from_slice(&config(&dir, &["show", "--json"]).stdout).unwrap();
    assert_eq!((&shown["options"][1]["key"], &shown["options"][1]["value"]), (&json!("sandbox"), &json!(false)));
    let refused = config(&dir, &["set", "sandbox", "perhaps"]);
    assert!(!refused.status.success() && String::from_utf8_lossy(&refused.stderr).contains("neither on nor off"));
}

#[cfg(unix)]
fn alive(pid: &str) -> bool {
    // One that ended, and that the runner has not looked at since, is listed still, as a zombie.
    let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", pid]).output().unwrap();
    let state = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    !state.is_empty() && !state.starts_with('Z')
}

#[cfg(unix)]
async fn gone(pid: &str) -> bool {
    for _ in 0..100 {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

/// In the sandbox an agent writes in its own folder and nowhere else of its person's, and cannot read where keys
/// are kept. Unrestricted, it can do what the person who started the runner can.
#[cfg(unix)]
#[rstest]
#[case::sandboxed(json!({}), "could not write", "could not read")]
#[case::unrestricted(json!({"sandbox": false}), "wrote", "read")]
#[tokio::test]
async fn an_agent_is_kept_to_its_folder_unless_the_runner_is_unrestricted(
    #[case] settings: Value,
    #[case] outside: &str,
    #[case] secret: &str,
) {
    if outside != "wrote" && !has_sandbox() {
        return;
    }
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = folder("sandbox", &org);
    let mut stream = org.me.stream(None).await;
    // Somewhere of the person's that is neither the agent's folder nor a temporary one, and a file of Harbor's own.
    let elsewhere = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("outside-{fox}.txt"));
    std::fs::create_dir_all(home()).unwrap();
    std::fs::write(home().join("some.token"), "harbor_r_secret").unwrap();
    let token = dunce::canonicalize(home()).unwrap().join("some.token");
    // A person's home folder, with keys in it, and links as some people have them.
    let person = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("person-{fox}"));
    std::fs::create_dir_all(person.join("dotfiles/ssh")).unwrap();
    std::os::unix::fs::symlink("dotfiles/ssh", person.join(".ssh")).unwrap();
    for file in [
        ".ssh/id_ed25519",
        ".ssh/id_ed25519.pub",
        ".ssh/work.pem",
        ".aws/credentials",
        "notes.txt",
        "dotfiles/gitconfig",
    ] {
        std::fs::create_dir_all(person.join(file).parent().unwrap()).unwrap();
        std::fs::write(person.join(file), "a file").unwrap();
    }
    std::os::unix::fs::symlink(person.join("dotfiles/gitconfig"), person.join(".gitconfig")).unwrap();
    let _runner = runner_with_settings_and(&org, &dir, settings, &[], &[("HOME", person.to_str().unwrap())]);
    let mut ask =
        async |text: String| ask_and_wait(&org, &mut stream, &fox, &text).await["text"].as_str().unwrap().to_owned();

    let inside = agents().join(&fox).join("made.txt");
    assert_eq!(ask(format!("!write {}", inside.display())).await, format!("wrote {}", inside.display()));
    let said = ask(format!("!write {}", elsewhere.display())).await;
    assert!(said.starts_with(outside), "{said}");
    let said = ask(format!("!read {}", token.display())).await;
    assert!(said.starts_with(secret), "{said}");
    for (file, want) in [
        (".ssh/id_ed25519", secret),
        ("dotfiles/ssh/id_ed25519", secret),
        (".ssh/work.pem", secret),
        (".ssh/id_ed25519.pub", "read"),
        (".aws/credentials", secret),
        ("notes.txt", secret),
        (".gitconfig", "read"),
    ] {
        let said = ask(format!("!read {}", person.join(file).display())).await;
        assert!(said.starts_with(want), "{said}");
    }
    // What is opened to it stays what it is, or a link in its place would open more at the next session.
    if outside != "wrote" {
        for its in [person.join(".cache"), person.join(".claude"), agents().join(&fox)] {
            let said = ask(format!("!swap {}", its.display())).await;
            assert!(said.starts_with("could not take away"), "{said}");
        }
        if cfg!(target_os = "macos") {
            let said = ask(format!("!mark {}", agents().join(&fox).display())).await;
            assert!(said.starts_with("could not mark"), "{said}");
        }
    }
    std::fs::write(&elsewhere, "mine").unwrap();
    let said = ask(format!("!read {}", elsewhere.display())).await;
    assert!(said.starts_with(secret), "{said}");
    assert_eq!(ask("!read /etc/hosts".into()).await, "read /etc/hosts", "the system can be read either way");
}

/// What is outside an agent's folder is read only with the yes of the computer's owner, whatever the agent is set to, and
/// as a copy. Nobody is asked about what holds keys.
#[cfg(unix)]
#[rstest]
#[case::yes("yes", "Yes. A copy is at ")]
#[case::no("no", "No: ")]
#[tokio::test]
async fn what_is_outside_an_agents_folder_is_read_when_its_owner_says_so(#[case] option: &str, #[case] told: &str) {
    if !has_sandbox() {
        return;
    }
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = folder(&format!("outside-{option}"), &org);
    let mut stream = org.me.stream(None).await;
    let elsewhere = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("outside-{fox}"));
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("notes.txt"), "mine").unwrap();
    let mut runner = runner_with_settings(&org, &dir, json!({}), &[]);

    let task = org.ask(&fox, &format!("!outside {}", elsewhere.display())).await;
    let asked = turn_until(&mut stream, &task, |e| e["body"]["paths"] == json!([elsewhere])).await.pop().unwrap();
    assert_eq!(asked["body"]["type"], "permission");
    let answer = json!({"ask": asked["body"]["id"], "option": option});
    org.me.post(&format!("/v1/tasks/{task}/answer"), answer).await.ok();
    let all = turn(&mut stream, &task).await;
    let said = all.last().unwrap()["body"]["text"].as_str().unwrap().to_owned();
    assert!(said.starts_with(told), "{said}");
    let copy = said.strip_prefix(told).and_then(|rest| rest.split(". To change").next()).filter(|_| option == "yes");
    if let Some(copy) = copy {
        let said = ask_and_wait(&org, &mut stream, &fox, &format!("!read {copy}/notes.txt")).await;
        assert!(said["text"].as_str().unwrap().starts_with("read"), "{said}");
    }
    let secret = dunce::canonicalize(home()).unwrap().join("outside-secret");
    std::fs::write(&secret, "harbor_r_secret").unwrap();
    let said = ask_and_wait(&org, &mut stream, &fox, &format!("!outside {}", secret.display())).await;
    assert!(said["text"].as_str().unwrap().starts_with("That cannot be read, whoever says so"), "{said}");

    // Stopped halfway through a turn, which has the session still open.
    let task = org.ask(&fox, &format!("!outside {}", elsewhere.display())).await;
    turn_until(&mut stream, &task, |e| e["body"]["paths"] == json!([elsewhere])).await;
    std::process::Command::new("kill").args(["-TERM", &runner.id().unwrap().to_string()]).status().unwrap();
    runner.wait().await.unwrap();
    assert!(copy.is_none_or(|copy| !std::path::Path::new(copy).exists()), "a copy goes with the runner");
}

/// A harness runs in a process group of its own, so what it started and left running goes when the runner does.
#[cfg(unix)]
#[rstest]
#[case::asked_to_stop("-TERM", &[], 0)]
#[case::interrupted("-INT", &[], 0)]
// Where a clean end says that it was refused, and would have launchd leave it stopped.
#[case::not_refused("-TERM", &["--refused-is-done"], 143)]
#[tokio::test]
async fn a_stopped_runner_takes_its_harnesses_and_what_they_started_with_it(
    #[case] signal: &str,
    #[case] flags: &[&str],
    #[case] code: i32,
) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let mut runner = runner(&org, &[&["--unrestricted"], flags].concat(), &[]);
    let said = ask_and_wait(&org, &mut stream, &fox, "!spawn").await["text"].as_str().unwrap().to_owned();
    let left_running = said.strip_prefix("spawned ").unwrap_or_else(|| panic!("{said}"));
    assert!(alive(left_running));

    std::process::Command::new("kill").args([signal, &runner.id().unwrap().to_string()]).status().unwrap();
    assert_eq!(runner.wait().await.unwrap().code(), Some(code));
    assert!(gone(left_running).await, "what the harness started is stopped too");
}

/// A harness that ended between two turns is started anew for the next one, which does not fail over it.
#[cfg(unix)]
#[tokio::test]
async fn a_harness_that_died_between_turns_is_started_again() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &[], &[]);
    let said = ask_and_wait(&org, &mut stream, &fox, "!die").await["text"].as_str().unwrap().to_owned();
    assert!(gone(said.strip_prefix("dying ").unwrap_or_else(|| panic!("{said}"))).await);
    let said = ask_and_wait(&org, &mut stream, &fox, "again").await;
    assert_eq!(said["text"], "Mock turn 1 (tool allowed). You said: @me says: again");
}

/// The first run of a harness downloads it, which can take minutes. Whoever asked does not wait for that to stop it.
#[tokio::test]
async fn a_turn_is_stopped_while_its_harness_is_still_starting() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let start = Hold::new();
    let _runner = runner(&org, &[], &[("MOCK_START", start.path().to_str().unwrap())]);
    let task = org.ask(&fox, "hello").await;
    stream.until(|e| e["kind"] == "task.started" && e["task"] == task).await;
    org.me.post(&format!("/v1/tasks/{task}/stop"), json!({})).await.ok();
    let body = stream.reply_to(&task).await["body"].clone();
    assert_eq!((&body["stopped"], &body["failed"]), (&json!(true), &Value::Null), "{body}");
    start.release();
    let said = ask_and_wait(&org, &mut stream, &fox, "again").await;
    assert_eq!(said["text"], "Mock turn 1 (tool allowed). You said: @me says: again");
}

/// An agent that was moved to another runner leaves nothing running here.
#[cfg(unix)]
#[tokio::test]
async fn the_harness_of_an_agent_moved_to_another_runner_is_stopped() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &["--unrestricted"], &[]);
    let said = ask_and_wait(&org, &mut stream, &fox, "!spawn").await["text"].as_str().unwrap().to_owned();
    let left_running = said.strip_prefix("spawned ").unwrap_or_else(|| panic!("{said}"));
    let other = org.me.post("/v1/runners", json!({"name": "elsewhere"})).await.ok();
    org.me.post(&format!("/v1/agents/{fox}"), json!({"runner": other["id"]})).await.ok();
    assert!(gone(left_running).await);
}

/// An agent that is moved away and back while it works still takes one turn at a time.
#[tokio::test]
async fn an_agent_moved_away_and_back_takes_one_turn_at_a_time() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let hold = Hold::new();
    let _runner = runner(&org, &[], &held(&hold));
    let first = org.ask(&fox, "one").await;
    stream.until(|e| e["kind"] == "delta" && e["task"] == first).await;
    let other = org.me.post("/v1/runners", json!({"name": "elsewhere"})).await.ok();
    for to in [other["id"].as_str().unwrap(), &org.runner_id] {
        org.me.post(&format!("/v1/agents/{fox}"), json!({"runner": to})).await.ok();
    }
    let second = org.ask(&fox, "two").await;
    while let Some(e) = stream.within(std::time::Duration::from_millis(700)).await {
        assert!(e["kind"] != "task.started" || e["task"] != second, "it began while the first was under way");
    }
    hold.release();
    for (task, said) in [(first, "one"), (second, "two")] {
        let body = stream.reply_to(&task).await["body"].clone();
        assert!(body["text"].as_str().unwrap().ends_with(said), "{body}");
    }
}

/// A runner that was started again takes each agent's session up where it was, and what the harness tells of it then is
/// not said again. What changed about the agent meanwhile is told it.
#[rstest]
#[case::resume("resume")]
#[case::load("load")]
#[tokio::test]
async fn an_agent_goes_on_with_its_session_after_its_runner_was_started_again(#[case] how: &str) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let env = [("MOCK_REMEMBERS", how)];
    let mut first = runner(&org, &[], &env);
    let said = ask_and_wait(&org, &mut stream, &fox, "one").await;
    assert_eq!(said["text"], "Mock turn 1 (tool allowed). You said: @me says: one");
    first.kill().await.unwrap();
    let _again = runner(&org, &[], &env);
    let said = ask_and_wait(&org, &mut stream, &fox, "two").await;
    assert_eq!(said["text"], "Mock turn 2 (tool allowed). You said: @me says: two");

    org.me.post(&format!("/v1/agents/{fox}"), json!({"instructions": "Be brief."})).await.ok();
    let told = ask_and_wait(&org, &mut stream, &fox, "!told").await["text"].as_str().unwrap().to_owned();
    assert!(told.contains("Your instructions are now these, and no others:\n\nBe brief.\n\n"), "{told}");
    let said = ask_and_wait(&org, &mut stream, &fox, "four").await;
    assert_eq!(said["text"], "Mock turn 4 (tool allowed). You said: @me says: four");
}

/// One that could not answer until it was signed in has lost nothing, and does not say that it has.
#[tokio::test]
async fn an_agent_that_has_only_failed_so_far_has_no_conversation_to_lose() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let remembers = ("MOCK_REMEMBERS", "resume");
    let mut first = runner(&org, &[], &[remembers, ("MOCK_SIGNED_OUT", "1")]);
    assert_eq!(ask_and_wait(&org, &mut stream, &fox, "one").await["failed"], true);
    first.kill().await.unwrap();
    let _again = runner(&org, &[], &[remembers]);
    let said = ask_and_wait(&org, &mut stream, &fox, "two").await;
    assert_eq!(said["text"], "Mock turn 1 (tool allowed). You said: @me says: two");
}

/// An agent whose session is gone says so to whoever it had spoken with, once, and answers.
#[tokio::test]
async fn an_agent_whose_session_is_gone_says_that_it_starts_afresh() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let dir = folder("afresh", &org);
    let run = || {
        let settings = json!({"version": 1, "sandbox": false});
        runner_with_settings_and(&org, &dir, settings, &[], &[("MOCK_REMEMBERS", "resume")])
    };
    let mut first = run();
    ask_and_wait(&org, &mut stream, &fox, "one").await;
    first.kill().await.unwrap();
    for file in std::fs::read_dir(agents().join(&fox)).unwrap().flatten() {
        if file.file_name().to_string_lossy().starts_with("mock-session-") {
            std::fs::remove_file(file.path()).unwrap();
        }
    }
    let _again = run();
    let said = ask_and_wait(&org, &mut stream, &fox, "two").await;
    assert_eq!(
        said["text"],
        "(I no longer have our earlier conversation, so I am starting afresh.)\n\nMock turn 1 (tool allowed). You said: @me says: two"
    );
    let said = ask_and_wait(&org, &mut stream, &fox, "three").await;
    assert_eq!(said["text"], "Mock turn 2 (tool allowed). You said: @me says: three");
}

/// The harness of an agent with nothing to do is closed, with what it left running, and is there again when asked.
#[cfg(unix)]
#[tokio::test]
async fn an_agent_with_nothing_to_do_has_its_harness_closed_and_goes_on_when_asked() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &["--unrestricted"], &[("MOCK_REMEMBERS", "resume"), ("HARBOR_IDLE_MS", "200")]);
    let said = ask_and_wait(&org, &mut stream, &fox, "!spawn").await["text"].as_str().unwrap().to_owned();
    assert!(gone(said.strip_prefix("spawned ").unwrap_or_else(|| panic!("{said}"))).await);
    let said = ask_and_wait(&org, &mut stream, &fox, "two").await;
    assert_eq!(said["text"], "Mock turn 2 (tool allowed). You said: @me says: two");
}

/// What waited behind the turn that a stopped runner cut short is not begun and not failed: it is there at the next start.
#[cfg(unix)]
#[tokio::test]
async fn a_runner_that_is_stopping_begins_nothing_more() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let hold = Hold::new();
    let mut stopped = runner(&org, &[], &held(&hold));
    let first = org.ask(&fox, "one").await;
    stream.until(|e| e["kind"] == "delta" && e["task"] == first).await;
    let second = org.ask(&fox, "two").await;
    std::process::Command::new("kill").args(["-TERM", &stopped.id().unwrap().to_string()]).status().unwrap();
    assert!(stopped.wait().await.unwrap().success());
    assert_eq!(
        (&org.task(&first).await["state"], &org.task(&second).await["state"]),
        (&json!("closed"), &json!("open"))
    );
    let _again = runner(&org, &[], &[]);
    let body = stream.reply_to(&second).await["body"].clone();
    assert!(body["text"].as_str().unwrap().ends_with("You said: @me says: two"), "{body}");
}

/// The app starts its runner with `--parent-pipe` and holds the other end of its standard input. When the app goes,
/// however it goes, the runner follows; a turn it was working is closed as failed so no one waits on it.
#[tokio::test]
async fn a_runner_ends_when_the_program_that_started_it_goes_away() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let hold = Hold::new();
    let mut runner = Command::new(exe())
        .args(["run", "--url", org.url(), "--unrestricted", "--parent-pipe"])
        .env("HARBOR_RUNNER_TOKEN", &org.runner.token)
        .env("HARBOR_HOME", home())
        .env("HARBOR_AGENTS", place())
        // Held for good: the turn is still under way when the runner goes.
        .envs(held(&hold))
        .current_dir(std::env::temp_dir())
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let task = org.ask(&fox, "a long answer please").await;
    loop {
        let e = stream.next().await;
        if e["kind"] == "task.started" && e["task"] == task {
            break;
        }
    }
    // Nobody reads what it says any more either.
    drop((runner.stdin.take(), runner.stderr.take()));
    let body = stream.reply_to(&task).await["body"].clone();
    assert_eq!(
        (&body["failed"], body["text"].as_str().unwrap().starts_with("My runner was stopped")),
        (&json!(true), true),
        "{body}"
    );
    assert!(runner.wait().await.unwrap().success());
    assert_eq!(org.task(&task).await["state"], "closed");
}

/// Two copies of one runner would each answer every task.
#[tokio::test]
async fn a_second_copy_of_a_runner_on_the_same_machine_does_not_start() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _first = runner(&org, &[], &[]);
    ask_and_wait(&org, &mut stream, &fox, "hello").await;
    let second = runner(&org, &[], &[]).wait_with_output().await.unwrap();
    assert!(!second.status.success());
    ask_and_wait(&org, &mut stream, &fox, "still there").await;
}

/// A Mac that sleeps drops the turn it was working.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn the_machine_is_kept_awake_while_a_task_runs_and_no_longer() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let hold = Hold::new();
    let runner = runner(&org, &[], &held(&hold));
    let keeping = || {
        std::process::Command::new("pgrep")
            .args(["-f", &format!("caffeinate -i -w {}", runner.id().unwrap())])
            .output()
            .unwrap()
            .status
            .success()
    };
    let task = org.ask(&fox, "take your time").await;
    loop {
        let e = stream.next().await;
        if e["kind"] == "delta" && e["task"] == task {
            break;
        }
    }
    assert!(keeping(), "awake while the turn runs");
    hold.release();
    stream.reply_to(&task).await;
    let freed = tokio::time::timeout(PATIENCE, async {
        while keeping() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
    freed.await.expect("and free to sleep after it");
}

/// Between tasks too, where the settings say so, from when they do until they no longer do or the runner has ended.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn the_machine_is_kept_awake_between_tasks_as_the_settings_say() {
    let org = Org::new().await;
    let dir = folder("awake", &org);
    let mut runner = runner_with_settings(&org, &dir, json!({"stay_awake": "plugged"}), &[]);
    let pid = runner.id().unwrap();
    let until = async |how: &str, kept: bool| {
        let keeping = || {
            let asked =
                std::process::Command::new("pgrep").args(["-f", &format!("caffeinate {how} -w {pid}")]).output();
            asked.unwrap().status.success()
        };
        let seen = tokio::time::timeout(PATIENCE, async {
            while keeping() != kept {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        });
        seen.await.unwrap_or_else(|_| panic!("{how} is kept: {}", !kept));
    };
    until("-s", true).await;
    // Ended by someone else, it is started again: the one seen after is another.
    let by = || {
        let asked = std::process::Command::new("pgrep").args(["-f", &format!("caffeinate -s -w {pid}")]).output();
        String::from_utf8(asked.unwrap().stdout).unwrap().trim().to_owned()
    };
    let first = by();
    assert!(std::process::Command::new("kill").arg(&first).status().unwrap().success());
    let again = tokio::time::timeout(PATIENCE, async {
        while by().is_empty() || by() == first {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
    again.await.expect("it is kept awake again");
    assert!(config(&dir, &["set", "stay_awake", "always"]).status.success());
    until("-i", true).await;
    until("-s", false).await;
    assert!(config(&dir, &["set", "stay_awake", "off"]).status.success());
    until("-i", false).await;
    assert!(config(&dir, &["set", "stay_awake", "plugged"]).status.success());
    until("-s", true).await;
    runner.start_kill().unwrap();
    until("-s", false).await;
}

/// The runner signed in from `.harbor.json` in `dir`, as `runner run` with no flags does.
fn runner_from_file(dir: &std::path::Path) -> Child {
    Command::new(exe())
        .arg("run")
        .args(NO_SANDBOX)
        .current_dir(dir)
        .env_remove("HARBOR_RUNNER_TOKEN")
        .env("HARBOR_HOME", home())
        .env("HARBOR_AGENTS", place())
        .kill_on_drop(true)
        .spawn()
        .expect("the runner starts")
}

/// What `harbor rotate` does for the runner: a new token, saved to the file if `save`, then the old one revoked with it.
async fn rotate(org: &Org, file: &std::path::Path, save: bool) -> String {
    let old = org.runner.get("/v1/me").await.ok()["token"]["id"].as_str().unwrap().to_owned();
    let new = org.runner.post("/v1/tokens", json!({"label": "harbor rotate"})).await.ok()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    if save {
        std::fs::write(file, json!({"url": org.url(), "runner_token": new}).to_string()).unwrap();
    }
    Caller::new(org.url(), &new).post(&format!("/v1/tokens/{old}/revoke"), json!({})).await.ok();
    new
}

/// `harbor rotate` saves the new token, then revokes the old one. The runner's stream is closed, and it signs in again
/// with what the file now holds. If the file holds nothing new yet, it watches the file rather than giving up.
#[rstest]
#[case::saved_before_the_revoke(true)]
#[case::saved_after_the_revoke(false)]
#[tokio::test]
async fn a_runner_whose_token_is_revoked_signs_in_with_the_new_one_in_its_file(#[case] saved_first: bool) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = std::env::temp_dir().join(format!("harbor-runner-{fox}"));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(".harbor.json");
    std::fs::write(&file, json!({"url": org.url(), "runner_token": org.runner.token}).to_string()).unwrap();
    let mut stream = org.me.stream(None).await;
    let _runner = runner_from_file(&dir);
    ask_and_wait(&org, &mut stream, &fox, "one").await;

    let new = rotate(&org, &file, saved_first).await;
    let task = org.ask(&fox, "two").await;
    if !saved_first {
        assert_eq!(
            stream.within(std::time::Duration::from_millis(500)).await.filter(|e| e["body"]["closes"] == task),
            None,
            "no answer on a revoked token"
        );
        std::fs::write(&file, json!({"url": org.url(), "runner_token": new}).to_string()).unwrap();
    }
    assert!(stream.reply_to(&task).await["body"]["text"].as_str().unwrap().contains("You said: @me says: two"));
    // Windows keeps a folder while the runner or its harness still works in it, so there it is only tidying. Elsewhere
    // a folder that will not go says something was left running.
    let removed = std::fs::remove_dir_all(&dir);
    if cfg!(unix) {
        removed.unwrap();
    }
}

/// A token given in HARBOR_RUNNER_TOKEN cannot be replaced, so the runner stops and says so rather than retrying forever.
#[tokio::test]
async fn a_runner_given_its_token_by_variable_stops_when_it_is_revoked() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let mut runner = runner(&org, &[], &[]);
    ask_and_wait(&org, &mut stream, &fox, "one").await;
    rotate(&org, std::path::Path::new("unused"), false).await;
    let status = tokio::time::timeout(PATIENCE, runner.wait()).await.expect("the runner stopped").unwrap();
    assert!(!status.success());
}

/// On a server that asks its issuer again, a runner whose owner's word has run out is not turned away for good: its
/// token is good, so it waits and carries on when the owner's app has shown the issuer's word again.
#[tokio::test]
async fn a_runner_waits_out_its_owners_word_running_out() {
    const ANN: &str = "ann@example.test";
    let server = TestServer::with_sessions().await;
    let org = server.org_signed_in("acme", ANN).await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    // Given its token by variable: a runner that took this for a refusal would stop, with no file to wait on.
    let mut runner = runner(&org, &[], &[("HARBOR_PROOF_WAIT_MS", "100")]);
    ask_and_wait(&org, &mut stream, &fox, "one").await;
    drop(stream);

    let mut open = harbor_sdk::Client::new(org.url(), &org.me.token, None).stream(None).await.unwrap();
    server.lapse();
    let closed = loop {
        let frame = tokio::time::timeout(PATIENCE, open.next()).await.expect("the stream is closed").unwrap().unwrap();
        if let Some(e) = harbor_sdk::refused(&frame) {
            break e;
        }
    };
    assert!(matches!(closed, harbor_sdk::Error::Waiting(_)), "{closed}");
    let (me, its) = (org.me.get("/v1/directory").await, org.runner.get("/v1/me").await);
    assert_eq!(
        (me.status, &me.body["needs"], its.status, &its.body["needs"]),
        (401, &json!("proof"), 401, &json!("proof"))
    );

    let id_token = server.issuer().token(ANN).await;
    Caller::new(org.url(), "").post("/v1/sign-in/proof", json!({"id_token": id_token})).await.ok();
    let mut stream = org.me.stream(None).await;
    let said = ask_and_wait(&org, &mut stream, &fox, "two").await;
    assert!(said["text"].as_str().unwrap().ends_with("You said: @me says: two"), "{said}");
    assert!(runner.try_wait().unwrap().is_none(), "the runner is still running");
}

/// Passes connections on to the server at `url`. Gives the address to use instead, and how many times a reply was
/// posted through it.
async fn watched(url: &str) -> (String, tokio::sync::watch::Receiver<usize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let server = url.strip_prefix("http://").unwrap().to_owned();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let here = format!("http://{}", listener.local_addr().unwrap());
    let (count, posts) = tokio::sync::watch::channel(0);
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let (server, count) = (server.clone(), count.clone());
            tokio::spawn(async move {
                let (mut from, mut to) = client.into_split();
                let (mut back, mut on) = tokio::net::TcpStream::connect(server).await.unwrap().into_split();
                let answers = tokio::spawn(async move { tokio::io::copy(&mut back, &mut to).await });
                let mut some = vec![0; 65536];
                while let Ok(n @ 1..) = from.read(&mut some).await {
                    if some[..n].starts_with(b"POST /v1/messages ") {
                        count.send_modify(|c| *c += 1);
                    }
                    if on.write_all(&some[..n]).await.is_err() {
                        break;
                    }
                }
                answers.abort();
            });
        }
    });
    (here, posts)
}

/// What a `line` does with what goes through it.
#[derive(Clone, Copy, PartialEq)]
enum Line {
    Open,
    /// Nothing gets through the connections there are, and neither end is told: what is left after a computer slept or
    /// changed networks. New ones are fine.
    Dead,
    /// Every connection is closed, and so is each new one.
    Cut,
}

/// Passes connections on to the server at `url`, or does not. Gives the address to use instead, what to set it with, and
/// how many connections it has closed.
async fn line(url: &str) -> (String, tokio::sync::watch::Sender<Line>, tokio::sync::watch::Receiver<usize>) {
    let server = url.strip_prefix("http://").unwrap().to_owned();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let here = format!("http://{}", listener.local_addr().unwrap());
    let (set, now) = tokio::sync::watch::channel(Line::Open);
    let (count, closed) = tokio::sync::watch::channel(0);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let (server, count, mut now) = (server.clone(), count.clone(), now.clone());
            tokio::spawn(async move {
                if *now.borrow_and_update() != Line::Cut {
                    let mut to = tokio::net::TcpStream::connect(server).await.unwrap();
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut client, &mut to) => return,
                        _ = now.changed() => {}
                    }
                    if *now.borrow() == Line::Dead {
                        // Both ends are held open, and neither is read.
                        std::future::pending::<()>().await;
                    }
                }
                count.send_modify(|c| *c += 1);
            });
        }
    });
    (here, set, closed)
}

/// A connection that died without a word, as they do when a computer sleeps, is given up, and what was asked meanwhile
/// is answered.
#[tokio::test]
async fn a_runner_whose_connection_died_unsaid_connects_again() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let (url, set, _) = line(org.url()).await;
    let _runner = runner_at(&url, &org, &[], &[("HARBOR_QUIET_MS", "2000")]);
    ask_and_wait(&org, &mut stream, &fox, "one").await;
    set.send(Line::Dead).unwrap();
    let said = ask_and_wait(&org, &mut stream, &fox, "two").await;
    assert!(said["text"].as_str().unwrap().ends_with("You said: @me says: two"), "{said}");
}

/// A turn that ends while the switchboard is out of reach is answered when it is back, however long that takes.
#[tokio::test]
async fn a_reply_waits_for_as_long_as_the_switchboard_is_out_of_reach() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let hold = Hold::new();
    let [held] = held(&hold);
    let (url, set, mut closed) = line(org.url()).await;
    // It is out of reach for longer than a switchboard that answers with trouble is given.
    let _runner = runner_at(&url, &org, &[], &[held, ("HARBOR_CLOSE_FOR_MS", "1")]);
    let task = org.ask(&fox, "hello").await;
    stream.until(|e| e["kind"] == "delta" && e["task"] == task).await;
    set.send(Line::Cut).unwrap();
    hold.release();
    let before = *closed.borrow();
    tokio::time::timeout(PATIENCE, closed.wait_for(|n| *n > before + 6)).await.expect("it tries again").unwrap();
    set.send(Line::Open).unwrap();
    let said = stream.reply_to(&task).await["body"]["text"].clone();
    assert!(said.as_str().unwrap().ends_with("You said: @me says: hello"), "{said}");
}

/// An org closed while a turn was under way, with another ask behind it, and was opened again. Nothing asked of the
/// runner is lost: the reply that was ready goes then, and the next turn is begun.
#[tokio::test]
async fn a_turn_under_way_when_its_org_closes_is_answered_once_it_opens_again() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let hold = Hold::new();
    let [held] = held(&hold);
    let (url, mut posts) = watched(org.url()).await;
    let _runner = runner_at(&url, &org, &[], &[held, ("HARBOR_PROOF_WAIT_MS", "100")]);
    let mut stream = org.me.stream(None).await;
    let first = org.ask(&fox, "one").await;
    stream.until(|e| e["kind"] == "delta" && e["task"] == first).await;
    let second = org.ask(&fox, "two").await;

    let limits = format!("/v1/admin/orgs/{}/limits", org.id);
    let admin = org.server.admin();
    admin.post(&limits, json!({"ends_at": "2020-01-01T00:00:00Z"})).await.ok();
    assert_eq!(org.runner.get("/v1/me").await.status, 401);
    hold.release();
    // Turned away with its reply, the runner comes again with it.
    tokio::time::timeout(PATIENCE, posts.wait_for(|n| *n >= 2)).await.expect("the reply is tried again").unwrap();
    admin.post(&limits, json!({"ends_at": null})).await.ok();

    let mut stream = org.me.stream(Some(0)).await;
    let replies = [stream.reply_to(&first).await, stream.reply_to(&second).await];
    let text = |r: &Value| r["body"]["text"].as_str().unwrap().to_owned();
    assert!(text(&replies[0]).ends_with("You said: @me says: one"), "{}", replies[0]);
    assert!(text(&replies[1]).ends_with("You said: @me says: two"), "{}", replies[1]);
}

/// A turn was under way when the runner's token was revoked. Its reply is refused, and is posted once the file holds a
/// new token: the turn's work is not lost, and the one who asked is not left waiting.
#[tokio::test]
async fn a_turn_whose_token_is_revoked_midway_is_answered_once_a_new_one_is_saved() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = std::env::temp_dir().join(format!("harbor-runner-{fox}"));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(".harbor.json");
    std::fs::write(&file, json!({"url": org.url(), "runner_token": org.runner.token}).to_string()).unwrap();
    let mut stream = org.me.stream(None).await;
    // The turn is held until the token is revoked, so its reply is sure to come after.
    let hold = Hold::new();
    let _runner = Command::new(exe())
        .arg("run")
        .args(NO_SANDBOX)
        .current_dir(&dir)
        .env_remove("HARBOR_RUNNER_TOKEN")
        .env("HARBOR_HOME", home())
        .env("HARBOR_AGENTS", place())
        .envs(held(&hold))
        .kill_on_drop(true)
        .spawn()
        .expect("the runner starts");

    let task = org.ask(&fox, "hello").await;
    stream.until(|e| e["kind"] == "delta" && e["task"] == task).await;
    let new = rotate(&org, &file, false).await;
    hold.release();
    assert_eq!(
        stream.within(std::time::Duration::from_millis(1500)).await.filter(|e| e["body"]["closes"] == task),
        None,
        "no reply on a revoked token"
    );
    std::fs::write(&file, json!({"url": org.url(), "runner_token": new}).to_string()).unwrap();

    assert_eq!(stream.reply_to(&task).await["body"]["text"], "Mock turn 1 (tool allowed). You said: @me says: hello");
    assert_eq!(
        ask_and_wait(&org, &mut stream, &fox, "again").await["text"],
        "Mock turn 2 (tool allowed). You said: @me says: again",
        "and the runner carries on in the same session"
    );
    assert_eq!(org.log().await.iter().filter(|e| e["body"]["closes"] == task).count(), 1, "the reply is stored once");
    // Windows keeps a folder while the runner or its harness still works in it, so there it is only tidying. Elsewhere
    // a folder that will not go says something was left running.
    let removed = std::fs::remove_dir_all(&dir);
    if cfg!(unix) {
        removed.unwrap();
    }
}

/// A switchboard that is counting requests refuses some with 429. The runner waits as asked and sends them again, so
/// the turn is whole: started, both steps, and one reply.
#[tokio::test]
async fn a_runner_told_to_slow_down_still_answers() {
    // The runner needs a dozen requests to sign in and work one turn, so eight at once is sure to run out partway.
    let org = TestServer::with_runner_rate("2/8").await.org("acme").await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let _runner = runner(&org, &[], &[]);
    let task = org.ask(&fox, "hello").await;
    let events = turn(&mut stream, &task).await;
    assert_eq!(kinds(&events), vec!["task.started", "step", "step", "message"]);
    assert_eq!(reply(&events)["text"], "Mock turn 1 (tool allowed). You said: @me says: hello");
    assert_eq!(org.log().await.iter().filter(|e| e["body"]["closes"] == task).count(), 1);
}

/// The runner under test: the one cargo built, or a released one that HARBOR_RUNNER names.
fn exe() -> std::path::PathBuf {
    harbor_sdk::testing::under_test("HARBOR_RUNNER", env!("CARGO_BIN_EXE_runner"))
}

/// An MCP server with one tool that says back what it was given. Gives its origin.
async fn stock_room() -> String {
    let answer = async |axum::Json(b): axum::Json<Value>| {
        let result = match b["method"].as_str().unwrap() {
            "initialize" => json!({"protocolVersion": "2025-06-18", "serverInfo": {"name": "stock"}}),
            "tools/list" => json!({"tools": [{"name": "find_part", "inputSchema": {"type": "object"}}]}),
            "tools/call" => {
                let text = format!("12 of {}", b["params"]["arguments"]["name"].as_str().unwrap());
                json!({"content": [{"type": "text", "text": text}]})
            }
            _ => Value::Null,
        };
        axum::Json(json!({"jsonrpc": "2.0", "id": b["id"], "result": result}))
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().route("/mcp", axum::routing::post(answer));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    origin
}

#[tokio::test]
async fn an_agent_is_handed_the_tools_of_an_extension_that_is_on_for_it_and_calls_one() {
    let origin = stock_room().await;
    let org = TestServer::calling(&origin).await.org("acme").await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let dir = folder("tools", &org);
    let runner = runner_with_settings(&org, &dir, json!({}), NO_SANDBOX);
    let said = async |stream: &mut Stream, text: &str| ask_and_wait(&org, stream, &fox, text).await["text"].clone();
    assert_eq!(said(&mut stream, "!tools").await, "tools: ");

    let new = json!({"kind": "extension", "name": "stock-room", "url": format!("{origin}/mcp")});
    org.me.post("/v1/connections", new).await.ok();
    let switch = format!("/v1/agents/{fox}/connections/stock-room");
    org.me.post(&switch, json!({"on": true})).await.ok();
    assert_eq!(said(&mut stream, "!tools").await, "tools: stock-room.find_part", "from its next turn");
    assert_eq!(said(&mut stream, r#"!tool stock-room find_part {"name":"chain"}"#).await, "it said 12 of chain");

    // Where the runner allows its agents no tools, they are handed none.
    config(&dir, &["set", "tools", "off"]);
    assert_eq!(said(&mut stream, "!tools").await, "tools: ");
    config(&dir, &["set", "tools", "on"]);
    org.me.post(&switch, json!({"on": false})).await.ok();
    assert_eq!(said(&mut stream, "!tools").await, "tools: ");
    drop(runner);
}

/// Switching a connection on does not cost an agent its conversation, and a session taken up by a runner that was
/// started again is handed the tools where they are now.
#[tokio::test]
async fn a_session_that_is_taken_up_again_has_the_tools_of_now() {
    let origin = stock_room().await;
    let org = TestServer::calling(&origin).await.org("acme").await;
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let dir = folder("tools-again", &org);
    let run = || runner_with_settings_and(&org, &dir, json!({}), NO_SANDBOX, &[("MOCK_REMEMBERS", "resume")]);
    let said = async |stream: &mut Stream, text: &str| {
        ask_and_wait(&org, stream, &fox, text).await["text"].as_str().unwrap().to_owned()
    };
    let mut first = run();
    assert!(said(&mut stream, "one").await.starts_with("Mock turn 1 "));

    let new = json!({"kind": "extension", "name": "stock-room", "url": format!("{origin}/mcp")});
    org.me.post("/v1/connections", new).await.ok();
    org.me.post(&format!("/v1/agents/{fox}/connections/stock-room"), json!({"on": true})).await.ok();
    assert_eq!(said(&mut stream, "!tools").await, "tools: stock-room.find_part");
    assert!(said(&mut stream, "three").await.starts_with("Mock turn 3 "), "the conversation it had");

    first.kill().await.unwrap();
    let _again = run();
    assert_eq!(said(&mut stream, r#"!tool stock-room find_part {"name":"chain"}"#).await, "it said 12 of chain");
    assert!(said(&mut stream, "five").await.starts_with("Mock turn 5 "));
}

/// Its owner sends a key from somewhere else, sealed: the runner keeps it as if it had been given it there, says so, and
/// an agent's next turn begins anew with it. One that was sealed to another runner is not taken.
#[tokio::test]
async fn a_key_sent_from_elsewhere_is_kept_and_taken_up() {
    use harbor_sdk::sealed::{for_key, seal};
    let org = Org::new().await;
    let dir = folder("sent-key", &org);
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    let env = [("HARBOR_HOME", dir.to_str().unwrap()), ("HARBOR_TOKEN_STORE", "file")];
    let _runner = runner(&org, &[], &env);
    ask_and_wait(&org, &mut stream, &fox, "one").await;

    let listed = org.me.get("/v1/runners").await.ok();
    let lock = listed["runners"][0]["lock"].as_str().expect("it says its lock").to_owned();
    let path = format!("/v1/runners/{}/key", org.runner_id);
    let to = |runner: &str| json!({"name": "ANTHROPIC_API_KEY", "sealed": seal(&lock, "sk-sent", &for_key(runner, "ANTHROPIC_API_KEY")).unwrap()});
    assert_eq!(org.me.post(&path, to("another")).await.status, 422);
    let there = || {
        std::fs::read_dir(&dir)
            .unwrap()
            .any(|f| f.unwrap().file_name().to_string_lossy().starts_with("key-ANTHROPIC_API_KEY"))
    };
    assert!(!there());

    assert_eq!(org.me.post(&path, to(&org.runner_id)).await.ok()["name"], "ANTHROPIC_API_KEY");
    assert!(there());
    let text = ask_and_wait(&org, &mut stream, &fox, "two").await["text"].as_str().unwrap().to_owned();
    assert!(text.starts_with("Mock turn 1 "), "it began again: {text}");

    org.me.post(&path, json!({"name": "ANTHROPIC_API_KEY"})).await.ok();
    assert!(!there());
}

/// What a runner was lent gives way to its owner's own key of the same name, from the next turn on and when it is started
/// with it again. A key of another provider's takes it from nobody.
#[tokio::test]
async fn what_was_lent_gives_way_to_the_owners_own_key() {
    use harbor_sdk::sealed::{for_key, seal};
    let org = Org::new().await;
    let dir = folder("lent", &org);
    let fox = org.agent("fox").await;
    let mut stream = org.me.stream(None).await;
    // Stands for what goes with a lent key: with it the mock harness calls no tool.
    let env = [
        ("HARBOR_HOME", dir.to_str().unwrap()),
        ("HARBOR_TOKEN_STORE", "file"),
        ("HARBOR_LENT", "ANTHROPIC_API_KEY,MOCK_TOOL"),
        ("ANTHROPIC_API_KEY", "sk-lent"),
        ("MOCK_TOOL", "0"),
    ];
    let running = runner(&org, &[], &env);
    let on_the_lent = async |stream: &mut Stream| {
        !ask_and_wait(&org, stream, &fox, "go").await["text"].as_str().unwrap().contains("tool allowed")
    };
    assert!(on_the_lent(&mut stream).await);

    let listed = org.me.get("/v1/runners").await.ok();
    let lock = listed["runners"][0]["lock"].as_str().unwrap();
    let path = format!("/v1/runners/{}/key", org.runner_id);
    for (name, lent) in [("OPENAI_API_KEY", true), ("ANTHROPIC_API_KEY", false)] {
        let sealed = seal(lock, "sk-mine", &for_key(&org.runner_id, name)).unwrap();
        let said = org.me.post(&path, json!({"name": name, "sealed": sealed})).await.ok();
        assert_eq!(said["set_there"], json!([]), "{name}");
        assert_eq!(on_the_lent(&mut stream).await, lent, "{name}");
    }

    drop(running);
    let _again = runner(&org, &[], &env);
    assert!(!on_the_lent(&mut stream).await);
}
