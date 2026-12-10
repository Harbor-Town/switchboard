//! The API keys the harnesses run on, and `runner key`, which keeps them on this machine.
//!
//! A harness is started on an API key: one in the runner's environment under the harness's own name for it
//! (`ANTHROPIC_API_KEY`), or one kept here with `runner key set`, which the Harbor app's Keys screen calls. A kept
//! key is where the runner's token is (`harbor_sdk::secret`): the keychain on a Mac and on Windows, elsewhere a file
//! in Harbor's own folder that only its owner reads. An agent in the sandbox reads neither, and the harness is
//! handed the key in its environment as it starts.
//!
//! opencode is the one harness that is started without a key, on its free models. It runs models of many
//! providers, so it is handed every kept key it has a name for (`OPENCODE`), and uses the one its model is of.
//!
//! Any other harness with no key is not started, with one exception. A Claude, ChatGPT or Google plan signed in on a
//! machine is one person's, so a runner uses it only where its owner has said the machine is their own computer
//! (`signed_in` in the settings, which the Harbor app turns on for the runner it hosts). A server's runner is never
//! told so, and runs on keys alone.

use std::io::{IsTerminal, Read};

use anyhow::{Context, Result, bail};
use harbor_sdk::secret::{Kept, place};
use serde_json::{Value, json};

use crate::acp::{Given, known};

/// What each harness takes its API key from: any one of these is enough. The last two of Claude's are switches
/// (`SWITCHES`), which say the key is a cloud provider's own. opencode has its own list (`OPENCODE`), and a harness
/// in neither is a command line of the runner's own, which is its owner's to set up.
const KEYS: [(&str, &[&str]); 3] = [
    ("claude", &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX"]),
    ("codex", &["OPENAI_API_KEY", "CODEX_API_KEY"]),
    // Not GOOGLE_API_KEY: gemini takes that one for Vertex alone, which the runner does not sign it in to.
    ("gemini", &["GEMINI_API_KEY"]),
];

/// The keys opencode reads, one for each provider whose models it can run: the names opencode itself takes them
/// from (models.dev's `env` of each provider). The first is opencode's own, for OpenCode Zen. None is needed: with
/// no key it runs its free models.
const OPENCODE: [&str; 10] = [
    "OPENCODE_API_KEY",
    "OPENROUTER_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GROQ_API_KEY",
    "XAI_API_KEY",
    "DEEPSEEK_API_KEY",
    "MISTRAL_API_KEY",
];

/// What a person calls each key that can be kept, and whether a screen offers it: the others are second names for
/// the same provider, kept only by whoever asks for one by name.
const TITLES: [(&str, &str, bool); 12] = [
    ("ANTHROPIC_API_KEY", "Anthropic", true),
    ("ANTHROPIC_AUTH_TOKEN", "Anthropic auth token", false),
    ("OPENAI_API_KEY", "OpenAI", true),
    ("CODEX_API_KEY", "Codex", false),
    ("GEMINI_API_KEY", "Google Gemini", true),
    ("GOOGLE_API_KEY", "Google", false),
    ("OPENCODE_API_KEY", "OpenCode Zen", true),
    ("OPENROUTER_API_KEY", "OpenRouter", true),
    ("GROQ_API_KEY", "Groq", true),
    ("XAI_API_KEY", "xAI", true),
    ("DEEPSEEK_API_KEY", "DeepSeek", true),
    ("MISTRAL_API_KEY", "Mistral", true),
];

/// The harnesses that take keys, each with the names it takes them under.
fn harnesses() -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
    KEYS.iter().copied().chain([("opencode", &OPENCODE[..])])
}

/// The names in `KEYS` that turn something on, and hold no key. One set to `0` or `false` is off, which is how the
/// harness itself reads it, and so is not a key. They are read from the environment alone: there is nothing in one
/// to keep.
const SWITCHES: [&str; 2] = ["CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX"];

/// Whether `value`, what an environment variable in `KEYS` holds, gives the harness a key.
fn gives_a_key(name: &str, value: &str) -> bool {
    if SWITCHES.contains(&name) {
        return ["1", "true", "yes", "on"].contains(&value.trim().to_ascii_lowercase().as_str());
    }
    !value.trim().is_empty()
}

/// What to start the harness `cmd` with, or why it is not started. `env` gives what an environment variable holds
/// and `kept` the key kept here under a name. `signed_in` is the setting: this is its owner's own computer.
///
/// The environment comes first: with a key there, nothing kept is handed over. A harness with no key anywhere is
/// refused, or where `signed_in` is left to what it is signed in to itself. opencode is never refused, and is handed
/// each kept key whose name the environment does not already set, since each is another provider's.
pub fn decide(
    cmd: &[String],
    signed_in: bool,
    env: impl Fn(&str) -> Option<String>,
    kept: impl Fn(&str) -> Option<String>,
) -> Result<Given> {
    let harness = which(cmd);
    if harness == Some("opencode") {
        let keys = OPENCODE
            .iter()
            .filter(|k| !env(k).is_some_and(|value| gives_a_key(k, &value)))
            .filter_map(|k| Some(((*k).to_owned(), kept(k).filter(|value| gives_a_key(k, value))?)))
            .collect();
        return Ok(Given { keys, plan: false });
    }
    let Some((name, keys)) = KEYS.iter().find(|(name, _)| harness == Some(name)) else {
        // A command line of the runner's own is its owner's to set up: no key is handed to it, and on their own
        // computer it is left what is signed in there, as any other harness is.
        return Ok(Given { keys: Vec::new(), plan: signed_in });
    };
    if keys.iter().any(|k| env(k).is_some_and(|value| gives_a_key(k, &value))) {
        return Ok(Given::default());
    }
    let keys: Vec<(String, String)> = keys
        .iter()
        .filter(|k| !SWITCHES.contains(k))
        .filter_map(|k| Some(((*k).to_owned(), kept(k).filter(|value| gives_a_key(k, value))?)))
        .collect();
    if !keys.is_empty() {
        return Ok(Given { keys, plan: false });
    }
    if signed_in {
        return Ok(Given { keys, plan: true });
    }
    bail!(
        "my runner has no API key for {name}. Give it one in the Harbor app's Keys, or on its machine with `runner key set {name}`. A plan signed in there is used only on its owner's own computer, which `runner config set signed_in on` says it is"
    )
}

/// `decide`, from this runner's environment and the keys kept on this machine.
///
/// A kept key that cannot be read is an error, not a missing key: a harness must not quietly run on something else
/// than the key it was given.
pub fn given(cmd: &[String], signed_in: bool) -> Result<Given> {
    let unread = std::cell::RefCell::new(None);
    let given = decide(cmd, signed_in, in_env, |name| {
        load(name).unwrap_or_else(|e| {
            unread.borrow_mut().get_or_insert(e.context(format!("my runner could not read the key kept for {name}")));
            None
        })
    });
    match unread.into_inner() {
        Some(e) => Err(e),
        None => given,
    }
}

/// The harness a command line is: one of the known ones exactly, or its package at another version, which takes
/// the same keys. None is a command line of the runner's own.
fn which(cmd: &[String]) -> Option<&'static str> {
    // `@scope/name@1.2.3` and `name@1.2.3` without the version.
    let package = |word: &str| word.rfind('@').filter(|at| *at > 0).map(|at| word[..at].to_owned());
    harnesses().map(|(name, _)| name).find(|name| {
        known(name).is_some_and(|line| {
            let packages: Vec<String> = line.iter().filter_map(|word| package(word)).collect();
            line == cmd || cmd.iter().any(|word| package(word).is_some_and(|p| packages.contains(&p)))
        })
    })
}

/// When the kept keys last changed, for a runner to start its harnesses again with what is kept now.
pub fn changed() -> Option<std::time::SystemTime> {
    std::fs::metadata(marker()).and_then(|m| m.modified()).ok()
}

fn marker() -> std::path::PathBuf {
    harbor_sdk::settings::dir().join("keys.changed")
}

fn in_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Where the key called `name` is kept on this machine. Always in Harbor's own folder or the keychain, whatever
/// `--config` says: the keys are the person's, not one runner's.
fn store(name: &str) -> Kept {
    place(&format!("key-{name}"), &harbor_sdk::settings::dir())
}

fn load(name: &str) -> Result<Option<String>> {
    Ok(store(name).load()?)
}

/// The name a key is kept under, from what a person wrote: a harness (`claude`, which is its first name) or the
/// name itself, in either case.
fn named(word: &str) -> Result<&'static str> {
    let upper = word.to_ascii_uppercase();
    harnesses()
        .find(|(harness, _)| *harness == word.to_ascii_lowercase())
        .map(|(_, keys)| keys[0])
        .or_else(|| TITLES.iter().map(|(name, _, _)| *name).find(|name| *name == upper))
        .with_context(|| {
            format!(
                "there is no key `{word}`; there are {}, and by name {}",
                harnesses().map(|(harness, keys)| format!("{harness} ({})", keys[0])).collect::<Vec<_>>().join(", "),
                TITLES.iter().map(|(name, _, _)| *name).collect::<Vec<_>>().join(", ")
            )
        })
}

/// Every harness that runs on a key, with where its key comes from, and every key that can be kept, and never a
/// key itself: what `runner key list` and the app's Keys screen show. `from` is `environment`, `kept`, or null for
/// none. `runs_on` is `key`, `sign-in`, `free models` (opencode with no key), or null for a harness that is refused.
pub fn describe(signed_in: bool, env: impl Fn(&str) -> Option<String>, kept: impl Fn(&str) -> Option<String>) -> Value {
    let has = |k: &str| kept(k).is_some_and(|value| gives_a_key(k, &value));
    let keys: Vec<Value> = TITLES
        .iter()
        .map(|(name, title, offered)| {
            let set = env(name).is_some_and(|value| gives_a_key(name, &value));
            json!({
                "name": name,
                "title": title,
                "offered": offered,
                "for": harnesses().filter(|(_, keys)| keys.contains(name)).map(|(harness, _)| harness).collect::<Vec<_>>(),
                "from": if set { Some("environment") } else if has(name) { Some("kept") } else { None },
                "kept": has(name),
            })
        })
        .collect();
    let harnesses: Vec<Value> = harnesses()
        .map(|(harness, keys)| {
            let in_env = keys.iter().find(|k| env(k).is_some_and(|value| gives_a_key(k, &value)));
            let is_kept: Vec<&str> = keys.iter().filter(|k| !SWITCHES.contains(k) && has(k)).copied().collect();
            let from = match (in_env, is_kept.first()) {
                (Some(_), _) => Some("environment"),
                (None, Some(_)) => Some("kept"),
                (None, None) => None,
            };
            json!({
                "harness": harness,
                "key": keys[0],
                "from": from,
                "name": in_env.or(is_kept.first()),
                "kept": is_kept,
                "runs_on": match from {
                    Some(_) => Some("key"),
                    None if harness == "opencode" => Some("free models"),
                    None if signed_in => Some("sign-in"),
                    None => None,
                },
            })
        })
        .collect();
    json!({"harnesses": harnesses, "keys": keys, "signed_in": signed_in, "store": if harbor_sdk::secret::has_keychain() { "keychain" } else { "file" }})
}

/// The key on standard input: its first line that is not empty. A key is never an argument, which everyone on the
/// machine can see.
fn read_key() -> Result<String> {
    if std::io::stdin().is_terminal() {
        eprintln!("Paste the key and press Enter (it is not shown):");
        let mut line = String::new();
        let read = unseen(|| std::io::stdin().read_line(&mut line));
        eprintln!();
        read?;
        return Ok(line.trim().to_owned());
    }
    let mut all = String::new();
    std::io::stdin().take(64 * 1024).read_to_string(&mut all).context("the key on standard input is not text")?;
    Ok(all.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_owned())
}

/// Run `read` with the terminal not showing what is typed, so a pasted key stays out of its scrollback.
#[cfg(unix)]
fn unseen<T>(read: impl FnOnce() -> T) -> T {
    // SAFETY: termios is plain data, and both calls are given a valid file descriptor and a pointer to it.
    unsafe {
        let mut was: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &mut was) != 0 {
            return read();
        }
        let mut quiet = was;
        quiet.c_lflag &= !libc::ECHO;
        libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &quiet);
        let out = read();
        libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &was);
        out
    }
}

#[cfg(not(unix))]
fn unseen<T>(read: impl FnOnce() -> T) -> T {
    read()
}

/// `runner key [list [--json] | set NAME | remove NAME]`
pub fn command(words: &[String], json: bool, signed_in: bool) -> Result<()> {
    match words.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] | ["list"] => {
            let d = describe(signed_in, in_env, |name| load(name).ok().flatten());
            if json {
                println!("{}", serde_json::to_string_pretty(&d)?);
                return Ok(());
            }
            for h in d["harnesses"].as_array().into_iter().flatten() {
                let name = h["name"].as_str().unwrap_or_default();
                println!(
                    "  {:<8} {}",
                    h["harness"].as_str().unwrap_or_default(),
                    match (h["from"].as_str(), h["runs_on"].as_str()) {
                        (Some("environment"), _) => format!("{name}, from the runner's environment"),
                        (Some(_), _) => format!("{name}, kept on this machine"),
                        (None, Some("free models")) => "no key: runs on its free models".to_owned(),
                        (None, Some(_)) => "no key: runs on what is signed in on this computer".to_owned(),
                        (None, None) =>
                            format!("no key: `runner key set {}`", h["harness"].as_str().unwrap_or_default()),
                    }
                );
            }
        }
        ["set", word] => {
            let name = named(word)?;
            let key = read_key()?;
            if key.is_empty() {
                bail!("no key was given: it is read from standard input, as in `runner key set {word} < key.txt`");
            }
            if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
                bail!("that is not a key: a key is one word");
            }
            let store = store(name);
            store.save(&key).with_context(|| format!("could not keep the key in {store}"))?;
            let _ = std::fs::write(marker(), b"");
            println!("{name} is kept in {store}. Agents take it up at their next task.");
        }
        ["remove", word] => {
            let name = named(word)?;
            let store = store(name);
            store.forget().with_context(|| format!("could not remove the key from {store}"))?;
            let _ = std::fs::write(marker(), b"");
            println!("{name} is no longer kept on this machine. Agents go without it from their next task.");
        }
        _ => bail!("usage: runner key [list [--json] | set <harness or name> | remove <harness or name>]"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;
    use crate::acp::command as line;

    fn held<'a>(set: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| set.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
    }

    #[rstest]
    #[case::claude_without_a_key("claude", &[], false)]
    #[case::claude_with_its_key("claude", &["ANTHROPIC_API_KEY"], true)]
    #[case::claude_on_a_cloud_providers("claude", &["CLAUDE_CODE_USE_BEDROCK"], true)]
    #[case::claude_with_a_plans_token_alone("claude", &["CLAUDE_CODE_OAUTH_TOKEN"], false)]
    #[case::codex_with_another_harnesss_key("codex", &["ANTHROPIC_API_KEY"], false)]
    #[case::codex_with_either_of_its_keys("codex", &["CODEX_API_KEY"], true)]
    #[case::gemini_without_a_key("gemini", &[], false)]
    #[case::opencode_needs_none("opencode", &[], true)]
    #[case::the_mock_needs_none("mock", &[], true)]
    fn a_harness_starts_only_with_an_api_key(#[case] harness: &str, #[case] set: &[&str], #[case] starts: bool) {
        let said =
            decide(&known(harness).unwrap(), false, |name| set.contains(&name).then(|| "1".to_owned()), |_| None);
        assert_eq!(said.as_ref().ok(), starts.then(Given::default).as_ref(), "{said:?}");
        if let Err(e) = said {
            let e = e.to_string();
            assert!(e.contains(harness) && e.contains("API key") && e.contains("plan"), "{e}");
        }
    }

    #[rstest]
    #[case::a_key("ANTHROPIC_API_KEY", "sk-ant-1", true)]
    #[case::a_key_set_to_nothing("ANTHROPIC_API_KEY", " ", false)]
    #[case::a_switch_on("CLAUDE_CODE_USE_BEDROCK", "1", true)]
    #[case::a_switch_said_on("CLAUDE_CODE_USE_VERTEX", "True", true)]
    #[case::a_switch_off("CLAUDE_CODE_USE_BEDROCK", "0", false)]
    #[case::a_switch_said_off("CLAUDE_CODE_USE_VERTEX", "false", false)]
    fn a_switch_that_is_off_is_not_a_key(#[case] name: &str, #[case] value: &str, #[case] starts: bool) {
        let said = decide(&known("claude").unwrap(), false, held(&[(name, value)]), |_| None);
        assert_eq!(said.is_ok(), starts, "{said:?}");
    }

    #[test]
    fn a_command_line_of_the_runners_own_is_its_owners_to_set_up() {
        let own = line("npx -y some-acp-agent@1.0.0");
        assert_eq!(decide(&own, false, |_| None, held(&[("ANTHROPIC_API_KEY", "k")])).unwrap(), Given::default());
        // On its owner's own computer it is left what is signed in there, as a known harness is.
        assert_eq!(decide(&own, true, |_| None, |_| None).unwrap(), Given { keys: Vec::new(), plan: true });
    }

    /// A known harness at another version is still that harness: it takes the same keys, and is refused the same.
    #[rstest]
    #[case::claude("npx -y @agentclientprotocol/claude-agent-acp@0.114.0", "ANTHROPIC_API_KEY")]
    #[case::with_no_version("npx -y @agentclientprotocol/claude-agent-acp@latest", "ANTHROPIC_API_KEY")]
    #[case::gemini("npx @google/gemini-cli@1.0.0 --acp", "GEMINI_API_KEY")]
    fn a_known_harness_at_another_version_takes_the_same_keys(#[case] cmd: &str, #[case] key: &str) {
        assert!(decide(&line(cmd), false, |_| None, |_| None).is_err());
        let kept = [(key, "kept")];
        assert_eq!(decide(&line(cmd), false, |_| None, held(&kept)).unwrap(), Given { keys: keys(&kept), plan: false });
    }

    /// gemini takes GOOGLE_API_KEY for Vertex alone, which the runner does not sign it in to.
    #[test]
    fn a_google_key_is_not_geminis() {
        let google = [("GOOGLE_API_KEY", "k")];
        assert!(decide(&known("gemini").unwrap(), false, held(&google), held(&google)).is_err());
    }

    fn keys(set: &[(&str, &str)]) -> Vec<(String, String)> {
        set.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    /// A kept key is handed to the harness it is for, and to no other. With none handed, the harness is refused.
    #[rstest]
    #[case::its_own("claude", &[("ANTHROPIC_API_KEY", "sk-kept")], &[("ANTHROPIC_API_KEY", "sk-kept")])]
    #[case::both_of_its_own(
        "codex",
        &[("OPENAI_API_KEY", "a"), ("CODEX_API_KEY", "b")],
        &[("OPENAI_API_KEY", "a"), ("CODEX_API_KEY", "b")]
    )]
    #[case::another_harnesss("gemini", &[("ANTHROPIC_API_KEY", "sk-kept")], &[])]
    #[case::an_empty_one("claude", &[("ANTHROPIC_API_KEY", " ")], &[])]
    #[case::a_switch_is_never_kept("claude", &[("CLAUDE_CODE_USE_BEDROCK", "1")], &[])]
    fn a_kept_key_is_handed_to_its_own_harness(
        #[case] harness: &str,
        #[case] kept: &[(&str, &str)],
        #[case] handed: &[(&str, &str)],
    ) {
        let said = decide(&known(harness).unwrap(), false, |_| None, held(kept));
        assert_eq!(said.ok(), (!handed.is_empty()).then(|| Given { keys: keys(handed), plan: false }));
    }

    /// opencode runs with no key, and is handed each provider's kept key that the environment does not already set.
    #[test]
    fn opencode_is_handed_every_kept_key_it_has_a_name_for() {
        let said = decide(
            &known("opencode").unwrap(),
            false,
            held(&[("OPENAI_API_KEY", "from-env")]),
            held(&[("OPENROUTER_API_KEY", "or"), ("OPENAI_API_KEY", "kept"), ("CODEX_API_KEY", "not-its")]),
        );
        assert_eq!(said.unwrap(), Given { keys: keys(&[("OPENROUTER_API_KEY", "or")]), plan: false });
    }

    /// Every name a harness takes a key under can be kept, and has a title to be shown by.
    #[test]
    fn every_key_a_harness_takes_has_a_title() {
        for (harness, keys) in harnesses() {
            for key in keys.iter().filter(|k| !SWITCHES.contains(k)) {
                assert!(TITLES.iter().any(|(name, _, _)| name == key), "{harness}'s {key}");
            }
        }
    }

    #[test]
    fn a_key_in_the_environment_comes_before_one_kept() {
        let said = decide(
            &known("claude").unwrap(),
            true,
            held(&[("ANTHROPIC_AUTH_TOKEN", "from-env")]),
            held(&[("ANTHROPIC_API_KEY", "sk-kept")]),
        );
        assert_eq!(said.unwrap(), Given::default());
    }

    /// An empty variable is no key, and does not stand in the way of the one kept.
    #[test]
    fn an_empty_variable_leaves_the_kept_key_in_use() {
        let said = decide(
            &known("claude").unwrap(),
            false,
            held(&[("ANTHROPIC_API_KEY", "")]),
            held(&[("ANTHROPIC_API_KEY", "sk-kept")]),
        );
        assert_eq!(said.unwrap(), Given { keys: keys(&[("ANTHROPIC_API_KEY", "sk-kept")]), plan: false });
    }

    /// On its owner's own computer a harness with no key runs on what is signed in there. With a key, it runs on
    /// the key there too.
    #[rstest]
    #[case::no_key(&[], Given { keys: vec![], plan: true })]
    #[case::a_kept_key(&[("GEMINI_API_KEY", "g")], Given { keys: keys(&[("GEMINI_API_KEY", "g")]), plan: false })]
    fn a_harness_with_no_key_runs_on_the_sign_in_of_its_owners_own_computer(
        #[case] kept: &[(&str, &str)],
        #[case] want: Given,
    ) {
        assert_eq!(decide(&known("gemini").unwrap(), true, |_| None, held(kept)).unwrap(), want);
    }

    #[rstest]
    #[case::a_harness("claude", Some("ANTHROPIC_API_KEY"))]
    #[case::a_harness_in_capitals("Codex", Some("OPENAI_API_KEY"))]
    #[case::a_name("GOOGLE_API_KEY", Some("GOOGLE_API_KEY"))]
    #[case::a_name_in_small_letters("anthropic_auth_token", Some("ANTHROPIC_AUTH_TOKEN"))]
    #[case::a_switch("CLAUDE_CODE_USE_BEDROCK", None)]
    #[case::opencode("opencode", Some("OPENCODE_API_KEY"))]
    #[case::a_name_only_opencode_takes("openrouter_api_key", Some("OPENROUTER_API_KEY"))]
    #[case::a_harness_that_needs_none("mock", None)]
    #[case::anything_else("PATH", None)]
    fn a_key_is_kept_under_a_harnesss_own_name_for_it(#[case] word: &str, #[case] name: Option<&str>) {
        assert_eq!(named(word).ok(), name);
    }

    /// What a screen is told: where each harness's key comes from, and never the key.
    #[test]
    fn the_list_says_where_each_key_comes_from_and_never_the_key() {
        let d = describe(
            false,
            held(&[("OPENAI_API_KEY", "sk-env-secret")]),
            held(&[("ANTHROPIC_API_KEY", "sk-kept-secret"), ("OPENAI_API_KEY", "sk-kept-too")]),
        );
        assert_eq!(
            d["harnesses"],
            json!([
                {"harness": "claude", "key": "ANTHROPIC_API_KEY", "from": "kept", "name": "ANTHROPIC_API_KEY", "kept": ["ANTHROPIC_API_KEY"], "runs_on": "key"},
                {"harness": "codex", "key": "OPENAI_API_KEY", "from": "environment", "name": "OPENAI_API_KEY", "kept": ["OPENAI_API_KEY"], "runs_on": "key"},
                {"harness": "gemini", "key": "GEMINI_API_KEY", "from": null, "name": null, "kept": [], "runs_on": null},
                {"harness": "opencode", "key": "OPENCODE_API_KEY", "from": "environment", "name": "OPENAI_API_KEY", "kept": ["ANTHROPIC_API_KEY", "OPENAI_API_KEY"], "runs_on": "key"},
            ])
        );
        assert_eq!(
            (&d["keys"][0], &d["keys"][2], &d["keys"][7]),
            (
                &json!({"name": "ANTHROPIC_API_KEY", "title": "Anthropic", "offered": true, "for": ["claude", "opencode"], "from": "kept", "kept": true}),
                &json!({"name": "OPENAI_API_KEY", "title": "OpenAI", "offered": true, "for": ["codex", "opencode"], "from": "environment", "kept": true}),
                &json!({"name": "OPENROUTER_API_KEY", "title": "OpenRouter", "offered": true, "for": ["opencode"], "from": null, "kept": false}),
            )
        );
        assert_eq!(describe(false, |_| None, |_| None)["harnesses"][3]["runs_on"], "free models");
        assert!(!d.to_string().contains("secret") && !d.to_string().contains("sk-"), "{d}");
        assert_eq!(describe(true, |_| None, |_| None)["harnesses"][2]["runs_on"], "sign-in");
    }
}
