//! The sandbox a harness runs in, unless the runner's settings turn it off. Inside it an agent can read most of the
//! machine, as the tools it runs need to, but it can write only in its own folder, in temporary folders and where
//! its harness keeps its own state, and it cannot read the places keys are kept: SSH private keys, cloud
//! credentials, browser profiles, and Harbor's own files. The network is left open: a harness talks to its model.
//!
//! Which sandbox depends on the machine:
//!
//!   macOS      `sandbox-exec`, the system's own (Seatbelt)
//!   Linux      `bwrap` (bubblewrap), if it is installed
//!   container  the runner's Docker image says `HARBOR_SANDBOX=container`: the container is the sandbox
//!
//! Anywhere else there is none, and a sandboxed runner refuses to start a harness rather than run it unconfined.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Seatbelt,
    Bubblewrap,
    Container,
    None,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Seatbelt => "seatbelt",
            Kind::Bubblewrap => "bubblewrap",
            Kind::Container => "container",
            Kind::None => "none",
        }
    }
}

fn on_path(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")
        .and_then(|paths| std::env::split_paths(&paths).map(|dir| dir.join(program)).find(|p| p.is_file()))
}

/// The sandbox this machine offers.
pub fn kind() -> Kind {
    if std::env::var("HARBOR_SANDBOX").as_deref() == Ok("container") {
        Kind::Container
    } else if cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").exists() {
        Kind::Seatbelt
    } else if cfg!(target_os = "linux") && on_path("bwrap").is_some() {
        Kind::Bubblewrap
    } else {
        Kind::None
    }
}

/// A path as the system knows it, with links followed: a sandbox's rules are matched against that.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

fn home() -> PathBuf {
    real(&std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/")))
}

/// Under the home folder: where the harnesses, and the package managers that start them, keep their own state. A
/// harness that cannot write these cannot stay signed in.
const STATE: &[&str] = &[
    ".claude",
    ".codex",
    ".gemini",
    ".config/opencode",
    ".local/share/opencode",
    ".local/state",
    ".cache",
    ".npm",
    "Library/Caches",
    "Library/Logs",
    "Library/Keychains",
];

/// Under the home folder: where keys are kept. An agent can neither read nor write these.
const SECRETS: &[&str] = &[
    ".aws",
    ".gnupg",
    ".kube",
    ".azure",
    ".config/gcloud",
    ".docker/config.json",
    ".netrc",
    "Library/Cookies",
    "Library/Safari",
    "Library/Mail",
    "Library/Messages",
    "Library/Application Support/Google",
    "Library/Application Support/Firefox",
    "Library/Application Support/BraveSoftware",
    "Library/Application Support/Microsoft Edge",
    "Library/Application Support/Arc",
    ".mozilla",
    ".config/google-chrome",
    ".config/chromium",
];

/// The folders an agent may not read whatever else it may: the list above, and Harbor's own files, where a runner's
/// token may be.
fn secrets() -> Vec<PathBuf> {
    let home = home();
    SECRETS.iter().map(|s| home.join(s)).chain([real(&harbor_sdk::settings::dir())]).collect()
}

/// The command that runs `cmd` in this machine's sandbox, writing only under `folder`.
pub fn wrap(cmd: &[String], folder: &Path) -> Result<Vec<String>> {
    let wrapped = match kind() {
        Kind::Container => return Ok(cmd.to_vec()),
        Kind::Seatbelt => vec!["/usr/bin/sandbox-exec".to_owned(), "-p".to_owned(), seatbelt(folder)],
        Kind::Bubblewrap => bubblewrap(folder),
        Kind::None => bail!(
            "this machine has no sandbox the runner can use (on Linux, install bubblewrap or use the runner's Docker image). To let agents run without one, turn it off: `runner config set sandbox off`, or start the runner with --unrestricted"
        ),
    };
    Ok(wrapped.into_iter().chain(cmd.iter().cloned()).collect())
}

/// A path as a string in a Seatbelt profile.
fn quoted(path: &Path) -> String {
    format!("\"{}\"", path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\""))
}

/// A path as the start of a regular expression in a Seatbelt profile.
fn pattern(path: &Path) -> String {
    let mut out = String::from("^");
    for c in path.to_string_lossy().chars() {
        if !c.is_ascii_alphanumeric() && c != '/' && c != '_' && c != '-' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The Seatbelt profile. A later rule wins over an earlier one.
fn seatbelt(folder: &Path) -> String {
    let home = home();
    let subpaths =
        |paths: &[PathBuf]| paths.iter().map(|p| format!("(subpath {})", quoted(p))).collect::<Vec<_>>().join(" ");
    let mut writable = vec![
        real(folder),
        PathBuf::from("/private/tmp"),
        PathBuf::from("/private/var/folders"),
        real(&std::env::temp_dir()),
        PathBuf::from("/dev"),
    ];
    writable.extend(STATE.iter().map(|s| home.join(s)));
    let ssh = pattern(&home.join(".ssh"));
    [
        "(version 1)".to_owned(),
        "(allow default)".to_owned(),
        "(deny file-write*)".to_owned(),
        format!("(allow file-write* {})", subpaths(&writable)),
        // Claude Code keeps its sign-in beside its folder, and replaces it through a copy next to it.
        format!("(allow file-write* (regex #\"{}\"))", pattern(&home.join(".claude.json"))),
        format!("(deny file-read* file-write* {})", subpaths(&secrets())),
        // SSH private keys, by their usual names. The config, the known hosts and the public halves stay readable,
        // and the agent holding the keys can still be asked to sign with them.
        format!("(deny file-read* file-write* (regex #\"{ssh}/id_[^/]*$\"))"),
        format!("(allow file-read* (regex #\"{ssh}/id_[^/]*\\.pub$\"))"),
    ]
    .join("\n")
}

/// The bubblewrap command line, up to the command it runs.
fn bubblewrap(folder: &Path) -> Vec<String> {
    let home = home();
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let mut args: Vec<String> = ["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
        .map(str::to_owned)
        .to_vec();
    let folder = real(folder);
    args.extend(["--bind".to_owned(), text(&folder), text(&folder)]);
    for state in STATE.iter().map(|s| home.join(s)).chain([home.join(".claude.json")]) {
        args.extend(["--bind-try".to_owned(), text(&state), text(&state)]);
    }
    let mut keys: Vec<PathBuf> =
        std::fs::read_dir(home.join(".ssh")).into_iter().flatten().flatten().map(|e| e.path()).collect();
    keys.retain(|p| {
        p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("id_") && !n.ends_with(".pub"))
    });
    for secret in secrets().into_iter().chain(keys) {
        // What is not there needs no hiding, and cannot be mounted over.
        if secret.is_dir() {
            args.extend(["--tmpfs".to_owned(), text(&secret)]);
        } else if secret.exists() {
            args.extend(["--ro-bind".to_owned(), "/dev/null".to_owned(), text(&secret)]);
        }
    }
    // Its own process ids, so that nothing inside can signal what is outside, and ended with the runner.
    args.extend(["--unshare-pid", "--die-with-parent", "--chdir"].map(str::to_owned));
    args.push(text(&folder));
    args.push("--".to_owned());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seatbelt_profile_lets_an_agent_write_its_folder_and_hides_the_keys() {
        let profile = seatbelt(Path::new("/work/fox \"quoted\""));
        let home = home();
        assert!(profile.starts_with("(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write* (subpath \"/work/fox \\\"quoted\\\"\")"), "{profile}");
        let deny = profile.lines().find(|l| l.starts_with("(deny file-read* file-write* (subpath")).unwrap();
        for hidden in [home.join(".aws"), home.join(".gnupg"), real(&harbor_sdk::settings::dir())] {
            assert!(deny.contains(&quoted(&hidden)), "{deny}");
        }
        assert!(!deny.contains("/work/fox"));
        let (denied, allowed) = (profile.find("/id_[^/]*$").unwrap(), profile.find("\\.pub$").unwrap());
        assert!(denied < allowed, "a public key is let through after the private ones are refused");
    }

    #[test]
    fn a_path_in_a_pattern_matches_only_itself() {
        assert_eq!(pattern(Path::new("/Users/a.b/x+y")), "^/Users/a\\.b/x\\+y");
    }

    #[test]
    fn bubblewrap_binds_the_folder_for_writing_and_the_rest_for_reading() {
        let args = bubblewrap(Path::new("/work/fox"));
        let line = args.join(" ");
        assert!(
            line.starts_with("bwrap --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --bind /work/fox /work/fox "),
            "{line}"
        );
        assert!(line.ends_with("--unshare-pid --die-with-parent --chdir /work/fox --"), "{line}");
    }

    #[test]
    fn a_container_is_its_own_sandbox() {
        // Only said by the runner's image; nothing here sets it, so this machine's own kind is one of the others.
        assert_ne!(kind(), Kind::Container);
        assert_eq!(Kind::Container.name(), "container");
    }
}
