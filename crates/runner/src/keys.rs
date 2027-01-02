//! The API keys the harnesses run on, and `harbor runner key`, which keeps them on this machine.
//!
//! A harness is started on an API key: one in the runner's environment under the harness's own name for it
//! (`ANTHROPIC_API_KEY`), or one kept here with `harbor runner key set`, which the Harbor app's Keys screen calls. A kept
//! key is where the runner's token is (`harbor_sdk::secret`): the keychain on a Mac and on Windows, elsewhere a file
//! in Harbor's own folder that only its owner reads. An agent in the sandbox reads neither, and the harness is
//! handed the key in its environment as it starts.
//!
//! opencode is the one harness that is started without a key, on its free models. It runs models of many
//! providers, so it is handed every kept key it has a name for (`OPENCODE`), and uses the one its model is of.
//!
//! Any other harness with no key is started all the same, and runs on what it is signed in to itself on the machine: a
//! Claude or ChatGPT plan, which is how a person's own computer mostly runs. Gemini is to be given a key: Google takes
//! its sign-in from business accounts alone since June 18, 2026. Whose sign-in a machine holds is its owner's
//! business, and a key always comes before it. A harness with neither says so when it is asked for a session, and
//! `not_signed_in` is what the agent then answers.
//!
//! That is a runner of one person's, which takes asks from them alone. A runner shared with the org (`open_to_org`
//! in PROTOCOL.md) works for everyone in it, and a plan is one person's: there a harness is started on an API key
//! or not at all (`decide_shared`), and the agent says why not.

use anyhow::{Context, Result, bail};
use harbor_sdk::secret::{Kept, place};
use harbor_sdk::settings::SHARED_KEYS;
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

/// What to start the harness `cmd` with. `env` gives what an environment variable holds and `kept` the key kept
/// here under a name.
///
/// The environment comes first: with a key there, nothing kept is handed over. A harness with no key anywhere is
/// left to what it is signed in to itself. opencode is handed each kept key whose name the environment does not
/// already set, since each is another provider's.
pub fn decide(cmd: &[String], env: impl Fn(&str) -> Option<String>, kept: impl Fn(&str) -> Option<String>) -> Given {
    let harness = which(cmd);
    if harness == Some("opencode") {
        let keys = OPENCODE
            .iter()
            .filter(|k| !env(k).is_some_and(|value| gives_a_key(k, &value)))
            .filter_map(|k| Some(((*k).to_owned(), kept(k).filter(|value| gives_a_key(k, value))?)))
            .collect();
        return Given { keys, plan: false, shared: false };
    }
    let Some((_, keys)) = KEYS.iter().find(|(name, _)| harness == Some(name)) else {
        // A command line of the runner's own is its owner's to set up: no key is handed to it. With a key of any
        // harness's in the environment it is taken to run on that, and otherwise is left what is signed in on the
        // machine, as any other harness is.
        let has_a_key = KEYS.iter().flat_map(|(_, keys)| *keys).any(|k| env(k).is_some_and(|v| gives_a_key(k, &v)));
        return Given { keys: Vec::new(), plan: !has_a_key, shared: false };
    };
    if keys.iter().any(|k| env(k).is_some_and(|value| gives_a_key(k, &value))) {
        return Given::default();
    }
    let keys: Vec<(String, String)> = keys
        .iter()
        .filter(|k| !SWITCHES.contains(k))
        .filter_map(|k| Some(((*k).to_owned(), kept(k).filter(|value| gives_a_key(k, value))?)))
        .collect();
    Given { plan: keys.is_empty(), keys, shared: false }
}

/// `decide` for a runner shared with the org: what to start the harness `cmd` with, or what its agent answers
/// instead of starting it. Only a key in `SHARED_KEYS` starts a harness here, and what is not known to be allowed
/// is refused:
///
/// - a harness with such a key, in the environment or kept, runs on it, as in `decide`;
/// - one with none is not left to what is signed in on the machine;
/// - opencode, which runs many providers' models and free ones with no key at all, is not started yet;
/// - a command line of the runner's own is started only on the key its owner `stated` for it (the `harness_key`
///   setting), which is handed to it if it is a kept one. Nothing can be told of such a program from outside it,
///   so its owner answers for what it runs on.
pub fn decide_shared(
    cmd: &[String],
    stated: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
    kept: impl Fn(&str) -> Option<String>,
) -> Result<Given, String> {
    const SHARED: &str = "my runner is shared with the space";
    let in_env = |k: &str| env(k).is_some_and(|value| gives_a_key(k, &value));
    let is_kept = |k: &str| kept(k).filter(|value| !SWITCHES.contains(&k) && gives_a_key(k, value));
    let harness = which(cmd);
    if harness == Some("opencode") {
        return Err(format!(
            "{SHARED}, and opencode on a shared runner is coming soon: it does not run there yet. Set me to claude, codex or gemini, or ask the runner's owner to keep it to themselves"
        ));
    }
    if let Some((name, keys)) = KEYS.iter().find(|(name, _)| harness == Some(name)) {
        let keys: Vec<&str> = keys.iter().filter(|k| SHARED_KEYS.contains(k)).copied().collect();
        if keys.iter().any(|k| in_env(k)) {
            return Ok(Given { keys: Vec::new(), plan: false, shared: true });
        }
        let kept: Vec<(String, String)> = keys.iter().filter_map(|k| Some(((*k).to_owned(), is_kept(k)?))).collect();
        if kept.is_empty() {
            return Err(format!(
                "{SHARED}, and a shared runner starts {name} on an API key alone ({}), never on what is signed in on its machine. Its owner gives it one in the Harbor app's Keys, or on that machine with `harbor runner key set {name}`",
                keys.join(", ")
            ));
        }
        return Ok(Given { keys: kept, plan: false, shared: true });
    }
    // The mock holds nothing and reaches no provider: it is started as it is anywhere.
    if known("mock").is_some_and(|mock| mock == cmd) {
        return Ok(Given { shared: true, ..decide(cmd, &env, &kept) });
    }
    let Some(stated) = stated.filter(|name| SHARED_KEYS.contains(name)) else {
        return Err(format!(
            "{SHARED}, and my harness is a command line of its owner's own, which a shared runner starts only once the owner has said which API key it runs on: `harbor runner config set harness_key <name>`, one of {}",
            SHARED_KEYS.join(", ")
        ));
    };
    if in_env(stated) {
        return Ok(Given { keys: Vec::new(), plan: false, shared: true });
    }
    match is_kept(stated) {
        Some(key) => Ok(Given { keys: vec![(stated.to_owned(), key)], plan: false, shared: true }),
        None => Err(format!(
            "{SHARED}, and its owner says my harness runs on {stated}, which is neither in my runner's environment nor kept on its machine"
        )),
    }
}

/// Who a runner works for, which settles what it may start a harness on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shared<'a> {
    /// It is shared with the org, not one person's own.
    pub shared: bool,
    /// The key its owner says a command line of their own runs on (the `harness_key` setting).
    pub stated: Option<&'a str>,
}

/// What an agent answers when its harness `cmd` says it is neither signed in nor given a key.
pub fn not_signed_in(cmd: &[String]) -> String {
    match which(cmd) {
        Some("gemini") => "gemini needs an API key, and my runner has none for it: Google no longer lets personal accounts sign in to it. Make a key at https://aistudio.google.com/apikey and give it to me in the Harbor app's Keys, or on my runner's machine with `harbor runner key set gemini`. A business account with Gemini Code Assist Standard or Enterprise can sign in there instead".to_owned(),
        Some(name) => format!(
            "{name} is not signed in on my runner's machine, and my runner has no API key for it. Give it a key in the Harbor app's Keys, or on that machine with `harbor runner key set {name}`; or sign {name} in there"
        ),
        None => "my harness is not signed in on my runner's machine. Sign it in there, or give it its key in the runner's environment".to_owned(),
    }
}

/// `decide`, from this runner's environment and the keys kept on this machine.
///
/// A kept key that cannot be read is an error, not a missing key: a harness must not quietly run on something else
/// than the key it was given.
pub fn given(cmd: &[String], whose: Shared) -> Result<Given> {
    let unread = std::cell::RefCell::new(None);
    let kept = |name: &str| {
        load(name).unwrap_or_else(|e| {
            unread.borrow_mut().get_or_insert(e.context(format!("my runner could not read the key kept for {name}")));
            None
        })
    };
    let given = match whose.shared {
        true => decide_shared(cmd, whose.stated, in_env, kept),
        false => Ok(decide(cmd, in_env, kept)),
    };
    match (unread.into_inner(), given) {
        (Some(e), _) => Err(e),
        (None, Ok(given)) => Ok(given),
        (None, Err(refused)) => Err(anyhow::anyhow!(refused)),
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
    if harbor_sdk::secret::inside() {
        bail!("a runner started inside the agents' sandbox reads no kept key");
    }
    Ok(store(name).load()?)
}

/// Say that the kept keys changed (`changed`). A key is kept or gone by now, so failing to say so is only told.
fn mark() {
    let marker = marker();
    let made = marker.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&marker, b""));
    if let Err(e) = made {
        say!(
            "runner: could not write {}: {e}. A runner that is running takes this up when it is started again",
            marker.display()
        );
    }
}

/// The name a key is kept under, from what a person wrote: a harness (`claude`, which is its first name) or the
/// name itself, in either case.
fn named(word: &str) -> Result<&'static str> {
    let upper = word.to_ascii_uppercase();
    harnesses()
        .find(|(harness, _)| *harness == word.to_ascii_lowercase())
        .map(|(_, keys)| keys[0])
        .or_else(|| TITLES.iter().map(|(name, _, _)| *name).find(|name| *name == upper))
        // And by whose it is, as in the name of a model.
        .or_else(|| PROVIDERS.iter().find(|(whose, _)| *whose == word.to_ascii_lowercase()).map(|(_, names)| names[0]))
        .with_context(|| {
            format!(
                "there is no key `{word}`; there are {}, and by name {}",
                harnesses().map(|(harness, keys)| format!("{harness} ({})", keys[0])).collect::<Vec<_>>().join(", "),
                TITLES.iter().map(|(name, _, _)| *name).collect::<Vec<_>>().join(", ")
            )
        })
}

/// Every harness that runs on a key, with where its key comes from, and every key that can be kept, and never a
/// key itself: what `harbor runner key list` and the app's Keys screen show. `from` is `environment`, `kept`, or null for
/// none. `runs_on` is `key`, `free models` (opencode with no key), or `sign-in`: what the harness is signed in to itself.
/// `shared` is what the harness would run on were this runner shared with the org (`decide_shared`): `key`, `no key`,
/// which is a harness that is not started there, or `coming soon` for opencode.
pub fn describe(env: impl Fn(&str) -> Option<String>, kept: impl Fn(&str) -> Option<String>) -> Value {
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
            let shared = keys
                .iter()
                .filter(|k| SHARED_KEYS.contains(k))
                .any(|k| env(k).is_some_and(|value| gives_a_key(k, &value)) || (!SWITCHES.contains(k) && has(k)));
            json!({
                "harness": harness,
                "key": keys[0],
                "shared": match shared {
                    _ if harness == "opencode" => "coming soon",
                    true => "key",
                    false => "no key",
                },
                "from": from,
                "name": in_env.or(is_kept.first()),
                "kept": is_kept,
                "runs_on": match from {
                    Some(_) => "key",
                    None if harness == "opencode" => "free models",
                    None => "sign-in",
                },
            })
        })
        .collect();
    json!({"harnesses": harnesses, "keys": keys, "store": if harbor_sdk::secret::has_keychain() { "keychain" } else { "file" }})
}

/// Keep a key on this machine under what a person calls it, and say the name it is kept under.
pub fn keep(word: &str, key: &str) -> Result<&'static str> {
    let name = named(word)?;
    if key.is_empty() || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("that is not a key: a key is one word");
    }
    let store = store(name);
    store.save(key).with_context(|| format!("could not keep the key in {store}"))?;
    mark();
    Ok(name)
}

/// Whether this runner was started with a key of this name, which comes before the one it keeps: a trial's computer runs on
/// the trial's until that is over.
pub fn started_with(name: &str) -> bool {
    in_env(name).is_some_and(|v| gives_a_key(name, &v))
}

/// Keep it no longer.
pub fn forget(word: &str) -> Result<&'static str> {
    let name = named(word)?;
    let store = store(name);
    store.forget().with_context(|| format!("could not remove the key from {store}"))?;
    mark();
    Ok(name)
}

/// The providers whose models opencode names by these words before a `/`, and the keys it takes for each.
const PROVIDERS: [(&str, &[&str]); 9] = [
    ("anthropic", &["ANTHROPIC_API_KEY"]),
    ("openai", &["OPENAI_API_KEY"]),
    ("google", &["GEMINI_API_KEY", "GOOGLE_API_KEY"]),
    ("openrouter", &["OPENROUTER_API_KEY"]),
    ("groq", &["GROQ_API_KEY"]),
    ("xai", &["XAI_API_KEY"]),
    ("deepseek", &["DEEPSEEK_API_KEY"]),
    ("mistral", &["MISTRAL_API_KEY"]),
    ("opencode", &["OPENCODE_API_KEY"]),
];

/// What an agent answers when opencode does not have the model it is set to, because there is no key here for whose it
/// is. None if that is not why: there is such a key, or it is nobody's this knows.
pub fn no_key_for(cmd: &[String], model: &str, given: &Given) -> Option<String> {
    if which(cmd) != Some("opencode") {
        return None;
    }
    let (whose, _) = model.split_once('/')?;
    let (_, names) = PROVIDERS.iter().find(|(p, _)| *p == whose)?;
    let has = |name: &&str| started_with(name) || given.keys.iter().any(|(kept, _)| kept == name);
    if names.iter().any(has) {
        return None;
    }
    let title = TITLES.iter().find(|(name, _, _)| *name == names[0]).map_or(whose, |(_, title, _)| title);
    Some(format!(
        "I need an API key before I can go on. I am set to {model}, and this computer has no key for {title}. Whoever owns it can give it one from their own machine: `harbor key set {whose}`. To have me use another provider's model: `harbor set <my name> --model <provider/model>`"
    ))
}

/// `harbor runner key [list [--json] | set NAME | remove NAME]`
pub fn command(words: &[String], json: bool) -> Result<()> {
    match words.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] | ["list"] => {
            // A kept key that cannot be read fails every turn (`given`), so the list does not call it no key.
            let unread = std::cell::RefCell::new(None);
            let d = describe(in_env, |name| {
                load(name).unwrap_or_else(|e| {
                    unread.borrow_mut().get_or_insert(e.context(format!("could not read the key kept for {name}")));
                    None
                })
            });
            if let Some(e) = unread.into_inner() {
                return Err(e);
            }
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
                        (None, _) => "no key: runs on what it is signed in to on this machine".to_owned(),
                    }
                );
            }
        }
        ["set", word] => {
            // Said before they are asked for one.
            named(word)?;
            let key = harbor_sdk::secret::typed()?;
            if key.is_empty() {
                bail!(
                    "no key was given: it is read from standard input, as in `harbor runner key set {word} < key.txt`"
                );
            }
            let name = keep(word, &key)?;
            let store = store(name);
            println!("{name} is kept in {store}. Agents take it up at their next task.");
        }
        ["remove", word] => {
            let name = forget(word)?;
            println!("{name} is no longer kept on this machine. Agents go without it from their next task.");
        }
        _ => bail!("usage: harbor runner key [list [--json] | set <harness or name> | remove <harness or name>]"),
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

    /// With a key of its own in the environment a harness runs on that, and with none on what it is signed in to.
    #[rstest]
    #[case::claude_without_a_key("claude", &[], true)]
    #[case::claude_with_its_key("claude", &["ANTHROPIC_API_KEY"], false)]
    #[case::claude_on_a_cloud_providers("claude", &["CLAUDE_CODE_USE_BEDROCK"], false)]
    #[case::claude_with_a_plans_token_alone("claude", &["CLAUDE_CODE_OAUTH_TOKEN"], true)]
    #[case::codex_with_another_harnesss_key("codex", &["ANTHROPIC_API_KEY"], true)]
    #[case::codex_with_either_of_its_keys("codex", &["CODEX_API_KEY"], false)]
    #[case::gemini_without_a_key("gemini", &[], true)]
    #[case::opencode_runs_its_free_models("opencode", &[], false)]
    #[case::a_command_line_of_the_runners_own("mock", &[], true)]
    fn a_harness_with_no_key_is_left_its_own_sign_in(#[case] harness: &str, #[case] set: &[&str], #[case] plan: bool) {
        let said = decide(&known(harness).unwrap(), |name| set.contains(&name).then(|| "1".to_owned()), |_| None);
        assert_eq!(said, Given { keys: Vec::new(), plan, shared: false });
    }

    #[rstest]
    #[case::a_known_harness("claude", &["claude", "runner key set claude", "Keys"])]
    #[case::gemini_which_is_to_have_a_key("gemini", &["needs an API key", "runner key set gemini", "Keys", "business"])]
    #[case::a_command_line_of_the_runners_own("mock", &["not signed in"])]
    fn an_agent_whose_harness_is_not_signed_in_says_how_to_mend_it(#[case] harness: &str, #[case] says: &[&str]) {
        let said = not_signed_in(&known(harness).unwrap());
        assert!(says.iter().all(|word| said.contains(word)), "{said}");
    }

    #[rstest]
    #[case::a_key("ANTHROPIC_API_KEY", "sk-ant-1", true)]
    #[case::a_key_set_to_nothing("ANTHROPIC_API_KEY", " ", false)]
    #[case::a_switch_on("CLAUDE_CODE_USE_BEDROCK", "1", true)]
    #[case::a_switch_said_on("CLAUDE_CODE_USE_VERTEX", "True", true)]
    #[case::a_switch_off("CLAUDE_CODE_USE_BEDROCK", "0", false)]
    #[case::a_switch_said_off("CLAUDE_CODE_USE_VERTEX", "false", false)]
    fn a_switch_that_is_off_is_not_a_key(#[case] name: &str, #[case] value: &str, #[case] is_key: bool) {
        let said = decide(&known("claude").unwrap(), held(&[(name, value)]), |_| None);
        assert_eq!(said.plan, !is_key, "{said:?}");
    }

    #[test]
    fn a_command_line_of_the_runners_own_is_its_owners_to_set_up() {
        let own = line("npx -y some-acp-agent@1.0.0");
        // It is handed no key, and left what is signed in on the machine, as a known harness is.
        let said = decide(&own, |_| None, held(&[("ANTHROPIC_API_KEY", "k")]));
        assert_eq!(said, Given { keys: Vec::new(), plan: true, shared: false });
        // With a key in the environment, which it reads for itself, it is asked to take that.
        assert_eq!(decide(&own, held(&[("OPENAI_API_KEY", "k")]), |_| None), Given::default());
    }

    /// A known harness at another version is still that harness: it takes the same keys.
    #[rstest]
    #[case::claude("npx -y @agentclientprotocol/claude-agent-acp@0.114.0", "ANTHROPIC_API_KEY")]
    #[case::with_no_version("npx -y @agentclientprotocol/claude-agent-acp@latest", "ANTHROPIC_API_KEY")]
    #[case::gemini("npx @google/gemini-cli@1.0.0 --acp", "GEMINI_API_KEY")]
    fn a_known_harness_at_another_version_takes_the_same_keys(#[case] cmd: &str, #[case] key: &str) {
        let kept = [(key, "kept")];
        assert_eq!(decide(&line(cmd), |_| None, held(&kept)), Given { keys: keys(&kept), plan: false, shared: false });
    }

    /// gemini takes GOOGLE_API_KEY for Vertex alone, which the runner does not sign it in to.
    #[test]
    fn a_google_key_is_not_geminis() {
        let google = [("GOOGLE_API_KEY", "k")];
        assert_eq!(
            decide(&known("gemini").unwrap(), held(&google), held(&google)),
            Given { keys: vec![], plan: true, shared: false }
        );
    }

    fn keys(set: &[(&str, &str)]) -> Vec<(String, String)> {
        set.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    /// A kept key is handed to the harness it is for, and to no other. With none handed, the harness is left its own sign-in.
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
        let said = decide(&known(harness).unwrap(), |_| None, held(kept));
        assert_eq!(said, Given { keys: keys(handed), plan: handed.is_empty(), shared: false });
    }

    /// opencode runs with no key, and is handed each provider's kept key that the environment does not already set.
    #[test]
    fn opencode_is_handed_every_kept_key_it_has_a_name_for() {
        let said = decide(
            &known("opencode").unwrap(),
            held(&[("OPENAI_API_KEY", "from-env")]),
            held(&[("OPENROUTER_API_KEY", "or"), ("OPENAI_API_KEY", "kept"), ("CODEX_API_KEY", "not-its")]),
        );
        assert_eq!(said, Given { keys: keys(&[("OPENROUTER_API_KEY", "or")]), plan: false, shared: false });
    }

    /// On a runner shared with the org a harness is started on an API key, from the environment or kept, and is
    /// handed no bearer token that is kept beside it.
    #[rstest]
    #[case::claude_with_its_key_in_the_environment("claude", &[("ANTHROPIC_API_KEY", "k")], &[], &[])]
    #[case::claude_on_a_cloud_providers("claude", &[("CLAUDE_CODE_USE_VERTEX", "1")], &[], &[])]
    #[case::claude_with_a_kept_key(
        "claude",
        &[],
        &[("ANTHROPIC_API_KEY", "sk-kept"), ("ANTHROPIC_AUTH_TOKEN", "bearer")],
        &[("ANTHROPIC_API_KEY", "sk-kept")]
    )]
    #[case::codex("codex", &[("CODEX_API_KEY", "k")], &[], &[])]
    #[case::gemini("gemini", &[], &[("GEMINI_API_KEY", "kept")], &[("GEMINI_API_KEY", "kept")])]
    #[case::the_mock_which_holds_nothing("mock", &[], &[], &[])]
    fn a_shared_runner_starts_a_harness_on_an_api_key(
        #[case] harness: &str,
        #[case] env: &[(&str, &str)],
        #[case] kept: &[(&str, &str)],
        #[case] handed: &[(&str, &str)],
    ) {
        let said = decide_shared(&known(harness).unwrap(), None, held(env), held(kept)).unwrap();
        assert_eq!(said, Given { keys: keys(handed), plan: harness == "mock", shared: true });
    }

    /// What is not an API key starts nothing there, and the agent says what would: a plan's sign-in, a bearer token,
    /// a switch that is off, opencode, and a command line nobody has answered for.
    #[rstest]
    #[case::claude_with_no_key("claude", &[], &["API key alone", "ANTHROPIC_API_KEY", "runner key set claude"])]
    #[case::claude_with_a_plans_token("claude", &[("CLAUDE_CODE_OAUTH_TOKEN", "t")], &["API key alone"])]
    #[case::claude_with_a_bearer_token("claude", &[("ANTHROPIC_AUTH_TOKEN", "t")], &["API key alone"])]
    #[case::claude_with_a_switch_off("claude", &[("CLAUDE_CODE_USE_BEDROCK", "0")], &["API key alone"])]
    #[case::codex_with_another_harnesss_key("codex", &[("ANTHROPIC_API_KEY", "k")], &["OPENAI_API_KEY"])]
    #[case::opencode_even_with_a_key("opencode", &[("OPENAI_API_KEY", "k")], &["coming soon"])]
    #[case::a_command_line_of_the_owners("my-agent --acp", &[("OPENAI_API_KEY", "k")], &["config set harness_key"])]
    fn a_shared_runner_starts_nothing_on_a_sign_in(
        #[case] harness: &str,
        #[case] env: &[(&str, &str)],
        #[case] says: &[&str],
    ) {
        let cmd = known(harness).unwrap_or_else(|| line(harness));
        // Kept or in the environment, it is the same.
        for said in [decide_shared(&cmd, None, held(env), |_| None), decide_shared(&cmd, None, |_| None, held(env))] {
            let said = said.unwrap_err();
            assert!(said.starts_with("my runner is shared with the space"), "{said}");
            assert!(says.iter().all(|word| said.contains(word)), "{said}");
        }
    }

    /// A command line of the owner's own runs on the key the owner says it does: one it reads from the environment
    /// itself, or a kept one, which it is then handed.
    #[test]
    fn a_shared_runner_starts_its_owners_command_line_on_the_key_they_state() {
        let (own, key) = (line("my-agent --acp"), [("OPENAI_API_KEY", "k")]);
        let said = |stated, env: &[(&str, &str)], kept: &[(&str, &str)]| {
            decide_shared(&own, Some(stated), held(env), held(kept))
        };
        assert_eq!(said("OPENAI_API_KEY", &key, &[]), Ok(Given { keys: vec![], plan: false, shared: true }));
        assert_eq!(said("OPENAI_API_KEY", &[], &key), Ok(Given { keys: keys(&key), plan: false, shared: true }));
        let missing = said("GEMINI_API_KEY", &key, &key).unwrap_err();
        assert!(missing.contains("GEMINI_API_KEY, which is neither"), "{missing}");
        // What is not a key a shared runner runs on is not one because it is stated.
        let token = [("ANTHROPIC_AUTH_TOKEN", "t")];
        assert!(said("ANTHROPIC_AUTH_TOKEN", &token, &token).unwrap_err().contains("config set harness_key"));
    }

    /// Every key a shared runner runs on is a key of some harness's, so that the setting's choices are real ones.
    #[test]
    fn every_key_a_shared_runner_runs_on_is_some_harnesss() {
        let all: Vec<&str> = KEYS.iter().flat_map(|(_, keys)| *keys).copied().collect();
        assert_eq!(SHARED_KEYS.iter().filter(|k| !all.contains(k)).collect::<Vec<_>>(), Vec::<&&str>::new());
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
            held(&[("ANTHROPIC_AUTH_TOKEN", "from-env")]),
            held(&[("ANTHROPIC_API_KEY", "sk-kept")]),
        );
        assert_eq!(said, Given::default());
    }

    /// An empty variable is no key, and does not stand in the way of the one kept.
    #[test]
    fn an_empty_variable_leaves_the_kept_key_in_use() {
        let said = decide(
            &known("claude").unwrap(),
            held(&[("ANTHROPIC_API_KEY", "")]),
            held(&[("ANTHROPIC_API_KEY", "sk-kept")]),
        );
        assert_eq!(said, Given { keys: keys(&[("ANTHROPIC_API_KEY", "sk-kept")]), plan: false, shared: false });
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
            held(&[("OPENAI_API_KEY", "sk-env-secret")]),
            held(&[("ANTHROPIC_API_KEY", "sk-kept-secret"), ("OPENAI_API_KEY", "sk-kept-too")]),
        );
        assert_eq!(
            d["harnesses"],
            json!([
                {"harness": "claude", "key": "ANTHROPIC_API_KEY", "from": "kept", "name": "ANTHROPIC_API_KEY", "kept": ["ANTHROPIC_API_KEY"], "runs_on": "key", "shared": "key"},
                {"harness": "codex", "key": "OPENAI_API_KEY", "from": "environment", "name": "OPENAI_API_KEY", "kept": ["OPENAI_API_KEY"], "runs_on": "key", "shared": "key"},
                {"harness": "gemini", "key": "GEMINI_API_KEY", "from": null, "name": null, "kept": [], "runs_on": "sign-in", "shared": "no key"},
                {"harness": "opencode", "key": "OPENCODE_API_KEY", "from": "environment", "name": "OPENAI_API_KEY", "kept": ["ANTHROPIC_API_KEY", "OPENAI_API_KEY"], "runs_on": "key", "shared": "coming soon"},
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
        assert_eq!(describe(|_| None, |_| None)["harnesses"][3]["runs_on"], "free models");
        assert!(!d.to_string().contains("secret") && !d.to_string().contains("sk-"), "{d}");
    }

    #[test]
    fn a_model_with_no_key_for_it_says_which_key_is_wanted() {
        let cmd = known("opencode").unwrap();
        let with = |name: &str| Given { keys: vec![(name.to_owned(), "k".to_owned())], ..Given::default() };
        let said = no_key_for(&cmd, "xai/grok-5", &with("GROQ_API_KEY")).unwrap();
        assert!(said.contains("harbor key set xai"), "{said}");
        assert_eq!(no_key_for(&cmd, "xai/grok-5", &with("XAI_API_KEY")), None, "there is a key, so that is not why");
        assert_eq!(no_key_for(&cmd, "somebody/else", &Given::default()), None);
        assert_eq!(no_key_for(&known("claude").unwrap(), "xai/grok-5", &Given::default()), None);
    }

    #[test]
    fn every_provider_is_a_word_for_its_key() {
        for (whose, names) in PROVIDERS {
            assert!(names.contains(&named(whose).unwrap()), "{whose}");
        }
    }
}
