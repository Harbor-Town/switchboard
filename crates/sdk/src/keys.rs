//! The API keys there are: what each harness takes its own from, what a person calls them, and the name each is kept under.
//! The runner goes by it, `harbor key` before it asks for one, and the switchboard before it writes down which was sent.

/// What each harness takes its API key from: any one of these is enough. The last two of Claude's are switches
/// (`SWITCHES`), which say the key is a cloud provider's own. opencode has its own list (`OPENCODE`), and a harness
/// in neither is a command line of the runner's own, which is its owner's to set up.
pub const KEYS: [(&str, &[&str]); 3] = [
    ("claude", &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX"]),
    ("codex", &["OPENAI_API_KEY", "CODEX_API_KEY"]),
    // Not GOOGLE_API_KEY: gemini takes that one for Vertex alone, which the runner does not sign it in to.
    ("gemini", &["GEMINI_API_KEY"]),
];

/// The keys opencode reads, one for each provider whose models it can run: the names opencode itself takes them
/// from (models.dev's `env` of each provider). The first is opencode's own, for OpenCode Zen. None is needed: with
/// no key it runs its free models.
pub const OPENCODE: [&str; 10] = [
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
pub const TITLES: [(&str, &str, bool); 12] = [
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
pub fn harnesses() -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
    KEYS.iter().copied().chain([("opencode", &OPENCODE[..])])
}

/// The names in `KEYS` that turn something on, and hold no key. One set to `0` or `false` is off, which is how the
/// harness itself reads it, and so is not a key. They are read from the environment alone: there is nothing in one
/// to keep.
pub const SWITCHES: [&str; 2] = ["CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX"];

/// The providers whose models opencode names by these words before a `/`, and the keys it takes for each.
pub const PROVIDERS: [(&str, &[&str]); 9] = [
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

/// The name a key is kept under, from what a person wrote: a harness (`claude`, which is its first name) or the
/// name itself, in either case.
pub fn named(word: &str) -> Result<&'static str, String> {
    let upper = word.to_ascii_uppercase();
    harnesses()
        .find(|(harness, _)| *harness == word.to_ascii_lowercase())
        .map(|(_, keys)| keys[0])
        .or_else(|| TITLES.iter().map(|(name, _, _)| *name).find(|name| *name == upper))
        // And by whose it is, as in the name of a model.
        .or_else(|| PROVIDERS.iter().find(|(whose, _)| *whose == word.to_ascii_lowercase()).map(|(_, names)| names[0]))
        .ok_or_else(|| {
            format!(
                "there is no key `{word}`; there are {}, and by name {}",
                harnesses().map(|(harness, keys)| format!("{harness} ({})", keys[0])).collect::<Vec<_>>().join(", "),
                TITLES.iter().map(|(name, _, _)| *name).collect::<Vec<_>>().join(", ")
            )
        })
}

/// Whether `name` is that of a key that can be kept.
pub fn is_one(name: &str) -> bool {
    TITLES.iter().any(|(key, _, _)| *key == name)
}
