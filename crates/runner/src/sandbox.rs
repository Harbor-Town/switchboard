//! The sandbox a harness runs in, unless the runner's settings turn it off. Inside it an agent can read most of the
//! machine, as the tools it runs need to, but it can write only in its own folder, in temporary folders and where
//! its harness keeps its own state, and it cannot read the places keys are kept: SSH private keys, cloud
//! credentials, browser profiles, and Harbor's own files. The network is left open: a harness talks to its model.
//! What would start a program outside the sandbox for it is closed: a Mac's `open` and Apple events, the person's
//! session bus on Linux (`systemd-run --user`), and the sockets of Docker, tmux and screen.
//!
//! Which sandbox depends on the machine:
//!
//!   macOS      `sandbox-exec`, the system's own (Seatbelt)
//!   Linux      `bwrap` (bubblewrap), if it is installed
//!   container  the runner's Docker image says `HARBOR_SANDBOX=container`: the container is the sandbox
//!
//! Anywhere else there is none, and a sandboxed runner refuses to start a harness rather than run it unconfined.
//!
//! A container keeps an agent from the machine, but not from the runner beside it. So in its image the runner is
//! root and every harness is started as another user, one that owns nothing but the agents' folders and its own
//! home (`Apart`): the runner's settings and its token are then not an agent's to read or to change. And on Linux
//! the runner's own memory and environment, where a token handed to it is, are closed to other processes of the
//! same user (`close_to_others`).

// Off Unix there are no other users to run a harness as, and no sandbox: what is about them goes unused there.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use harbor_sdk::secret::INSIDE;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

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

/// The user harnesses run as in the runner's image, where the runner itself is root.
#[derive(Debug, Clone, PartialEq)]
pub struct Apart {
    uid: u32,
    home: PathBuf,
}

/// Who harnesses run as, given the sandbox, the user the runner is (`euid`) and the user its image names for agents
/// (`HARBOR_AGENT_UID`). None is the runner's own user, as everywhere but in a container whose runner is root. There
/// an agent is never root, so with no other user named nothing is started.
fn apart_as(kind: Kind, euid: u32, named: Option<&str>, home: Option<&str>) -> Result<Option<Apart>> {
    if kind != Kind::Container || euid != 0 {
        return Ok(None);
    }
    match named.map(str::parse::<u32>) {
        Some(Ok(uid)) if uid != 0 => Ok(Some(Apart { uid, home: PathBuf::from(home.unwrap_or("/")) })),
        _ => bail!(
            "the runner is root in this container, and no agent is run as root: HARBOR_AGENT_UID names the user agents run as (10001 in the runner's image)"
        ),
    }
}

#[cfg(unix)]
pub fn apart() -> Result<Option<Apart>> {
    let var = |name| std::env::var(name).ok();
    let euid = unsafe { libc::geteuid() };
    apart_as(kind(), euid, var("HARBOR_AGENT_UID").as_deref(), var("HARBOR_AGENT_HOME").as_deref())
}

#[cfg(not(unix))]
pub fn apart() -> Result<Option<Apart>> {
    Ok(None)
}

impl Apart {
    /// Have `cmd` run as the agents' user, in that user's own group and no other, with its home.
    #[cfg(unix)]
    fn over(&self, cmd: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;
        cmd.uid(self.uid).gid(self.uid).env("HOME", &self.home).env_remove("USER").env_remove("LOGNAME");
    }
}

/// Have a harness run as the agents' user, where there is one.
pub fn run_apart(cmd: &mut tokio::process::Command) -> Result<()> {
    #[cfg(unix)]
    if let Some(agents) = apart()? {
        agents.over(cmd.as_std_mut());
    }
    #[cfg(not(unix))]
    let _ = cmd;
    Ok(())
}

/// Make an agent's folder. Where harnesses run as another user it is made as that user, so that it is theirs to
/// write, and so that root never follows a path an agent could have made a link.
pub fn make_folder(folder: &Path) -> Result<()> {
    #[cfg(unix)]
    if let Some(agents) = apart()? {
        let mut mkdir = std::process::Command::new("mkdir");
        mkdir.arg("-p").arg("--").arg(folder);
        agents.over(&mut mkdir);
        let made = mkdir.status().context("could not run mkdir")?;
        if !made.success() {
            bail!("the agents' user (HARBOR_AGENT_UID) cannot make a folder there");
        }
        return Ok(());
    }
    Ok(std::fs::create_dir_all(folder)?)
}

/// Close the runner to the agents it runs, as far as this machine lets it. Called once, before any harness starts.
///
/// On Linux the runner's memory and environment are closed to other processes of its user: `/proc/<pid>/environ`
/// would otherwise give an agent the token the runner was handed. A harness started later is not closed this way,
/// the setting does not pass to a new program.
///
/// In a container whose runner is root, Harbor's folder and what is in it are made root's alone. A volume from when
/// the runner and its agents were one user is taken over here. The agents' folder is made theirs (`give_to`).
pub fn close_to_others() -> Result<()> {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::prctl(
            libc::PR_SET_DUMPABLE,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        );
    }
    #[cfg(unix)]
    if kind() == Kind::Container {
        let dir = harbor_sdk::settings::dir();
        match apart()? {
            Some(agents) => {
                own_alone(&dir).with_context(|| format!("could not make {} root's alone", dir.display()))?;
                if let Some(work) = std::env::var_os("HARBOR_AGENTS").filter(|d| !d.is_empty()) {
                    let work = PathBuf::from(work);
                    // Only a warning: some volumes refuse root a change of owner (NFS that squashes root, some cloud
                    // file shares) and are writable by the agents' user anyway. Where it is not, each turn says so.
                    if let Err(e) = give_to(&work, agents.uid) {
                        say!(
                            "runner: could not give {} to the agents' user (HARBOR_AGENT_UID): {e}. If that user cannot write there, no agent can start",
                            work.display()
                        );
                    }
                }
            }
            None => say!(
                "runner: in this container the runner and its agents are one user, so an agent can read and change what is in {}. Start the container as root, as the image does unless told otherwise, and agents are run as a user of their own",
                dir.display()
            ),
        }
    }
    Ok(())
}

/// Make `dir` and each thing in it the runner's, and `dir` closed to everyone else. Links are not followed.
#[cfg(unix)]
fn own_alone(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{PermissionsExt, lchown};
    std::fs::create_dir_all(dir)?;
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    if std::fs::symlink_metadata(dir)?.file_type().is_symlink() {
        return Err(std::io::Error::other("it is a link"));
    }
    lchown(dir, Some(uid), Some(gid))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    for entry in std::fs::read_dir(dir)? {
        lchown(entry?.path(), Some(uid), Some(gid))?;
    }
    Ok(())
}

/// Make the folder agents' folders are made in (`HARBOR_AGENTS`, /work in the image) the agents' user's.
///
/// Why: under Docker a new named volume starts as a copy of the image's folder, which the image gives the agents'
/// user. A Kubernetes volume (a PVC) does not: it starts empty and root's, so the agents' user could make no folder
/// in it and every turn would fail. Rather than ask everyone to know about `fsGroup`, the runner, root here, hands
/// the folder over at start.
///
/// Only the folder itself, and never through a link: what is inside it is the agents', made by them, and root
/// follows no path an agent could have made a link.
#[cfg(unix)]
fn give_to(dir: &Path, uid: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, lchown};
    std::fs::create_dir_all(dir)?;
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() {
        return Err(std::io::Error::other("it is a link"));
    }
    if meta.uid() != uid || meta.gid() != uid {
        lchown(dir, Some(uid), Some(uid))?;
    }
    Ok(())
}

/// A path as the system knows it, with links followed: a sandbox's rules are matched against that.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

fn home() -> PathBuf {
    real(&std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/")))
}

/// Under the home folder: where the harnesses, and the package managers that start them, keep their own state
/// (sessions, settings, caches). A harness that cannot write these does not start.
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
];

/// Under the home folder: what a harness that runs on its owner's plan writes besides, to stay signed in. Only a
/// harness started that way may (`wrap`).
const PLAN_STATE: &str = "Library/Keychains";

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

/// The files of this runner's own an agent may not read wherever they are: its settings file and the file its token
/// is kept in. `runner --config` can put them anywhere, outside Harbor's folder, which `secrets` hides whole.
pub fn own_files(settings: Option<&Path>, token: &harbor_sdk::secret::Kept) -> Vec<PathBuf> {
    // And where a token kept loose beside the settings goes when it is renewed, which may be while an agent runs.
    let goes = crate::login::moved(token);
    let token = match token {
        harbor_sdk::secret::Kept::File { path } => Some(path.to_owned()),
        _ => None,
    };
    settings.map(Path::to_owned).into_iter().chain(token).chain(goes).map(|p| real_file(&p)).collect()
}

/// A file's real path, made from its folder's when the file is not there (yet).
fn real_file(file: &Path) -> PathBuf {
    match (file.parent().filter(|d| !d.as_os_str().is_empty()), file.file_name()) {
        (Some(dir), Some(name)) => real(dir).join(name),
        _ => real(file),
    }
}

/// What is kept beside `file` while it is used: the lock held while it is changed, and the copy written first and
/// renamed over it (`harbor_sdk::secret::write_private`), which holds the same secret for a moment.
fn beside(file: &Path) -> (PathBuf, String) {
    (file.with_extension("lock"), format!("{}\\.tmp[0-9]+$", pattern(&file.with_extension(""))))
}

/// The command that runs `cmd` in this machine's sandbox, writing only under `folder` and reading none of `hidden`
/// (from `own_files`). `plan` is `acp::Given::plan`: the harness runs on what it is signed in to on this computer,
/// and may keep that sign-in up to date.
pub fn wrap(cmd: &[String], folder: &Path, hidden: &[PathBuf], plan: bool) -> Result<Vec<String>> {
    let wrapped = match kind() {
        Kind::Container => return Ok(cmd.to_vec()),
        Kind::Seatbelt => {
            vec!["/usr/bin/sandbox-exec".to_owned(), "-p".to_owned(), seatbelt(folder, hidden, plan)]
        }
        Kind::Bubblewrap => bubblewrap(folder, hidden),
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
fn seatbelt(folder: &Path, hidden: &[PathBuf], plan: bool) -> String {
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
    // On a Mac a harness keeps its plan's sign-in in the login keychain, and renews it there.
    writable.extend(plan.then(|| home.join(PLAN_STATE)));
    let ssh = pattern(&home.join(".ssh"));
    let own = hidden.iter().map(|file| {
        let (lock, copies) = beside(file);
        format!(
            "(deny file-read* file-write* (literal {}) (literal {}) (regex #\"{copies}\"))",
            quoted(file),
            quoted(&lock)
        )
    });
    [
        "(version 1)".to_owned(),
        "(allow default)".to_owned(),
        "(deny file-write*)".to_owned(),
        format!("(allow file-write* {})", subpaths(&writable)),
        // Claude Code keeps its settings beside its folder, and replaces them through a copy next to it.
        format!("(allow file-write* (regex #\"{}\"))", pattern(&home.join(".claude.json"))),
        format!("(deny file-read* file-write* {})", subpaths(&secrets())),
        // How a runner started in here knows where it is, and reads no kept key (`inside`).
        format!("(deny file-read* (literal {}))", quoted(Path::new(INSIDE))),
        // SSH private keys, by their usual names. The config, the known hosts and the public halves stay readable,
        // and the agent holding the keys can still be asked to sign with them.
        format!("(deny file-read* file-write* (regex #\"{ssh}/id_[^/]*$\"))"),
        format!("(allow file-read* (regex #\"{ssh}/id_[^/]*\\.pub$\"))"),
        // What is asked to start a program starts it outside: `open` would run an app the agent wrote, and an Apple
        // event would have Terminal run a line. launchd refuses whoever is in a sandbox by itself.
        "(deny lsopen)".to_owned(),
        "(deny appleevent-send)".to_owned(),
        // So would Docker, which mounts any folder it is asked to, and a tmux or screen of the person's, by typing
        // into it. Not to be written either: one moved to another name would be reached by that.
        format!("(deny network-outbound file-write* {ENGINES} {TERMINALS})"),
    ]
    .into_iter()
    // Last, so that they are hidden even in a folder the agent may write.
    .chain(own)
    .collect::<Vec<_>>()
    .join("\n")
}

/// The sockets, on a Mac, of what runs containers, by their names: each program keeps its own somewhere else.
const ENGINES: &str = r##"(regex #"/(docker|podman|containerd)[^/]*\.sock$")"##;

/// And the folders there of tmux's and screen's.
const TERMINALS: &str = r##"(regex #"^/private/tmp/(tmux-[0-9]+|u?screens)(/|$)") (regex #"/\.screen(/|$)")"##;

/// What hides, on Linux, the sockets of whatever would start a program outside the sandbox when asked: all of the
/// sessions' own (`/run/user`, where the bus and systemd are), the system's bus, tmux's and screen's, and those of
/// Docker and the like. `run` is `/run`. tmux's usual place is in `/tmp`, which the sandbox has its own of.
///
/// Two things kept in `/run/user` are shown again: the SSH agent's socket, which an agent may ask to sign with, and
/// where fnm puts the node of a shell.
fn no_way_out(run: &Path, home: &Path, env: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let entries = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    let mut args = Vec::new();
    let users = run.join("user");
    let tmux = env("TMUX_TMPDIR").map(PathBuf::from).into_iter().flat_map(|dir| {
        entries(&dir).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("tmux-")))
    });
    for dir in [users.clone(), run.join("screen"), home.join(".screen")].into_iter().chain(tmux) {
        if dir.is_dir() {
            args.extend(["--tmpfs".to_owned(), text(&real(&dir))]);
        }
    }
    let nodes = entries(&users).map(|e| e.join("fnm_multishells")).filter(|n| n.is_dir());
    let ssh_agent = env("SSH_AUTH_SOCK").map(PathBuf::from).filter(|s| s.starts_with(&users));
    for shown in nodes.chain(ssh_agent) {
        args.extend(["--ro-bind-try".to_owned(), text(&shown), text(&shown)]);
    }
    let named = env("DOCKER_HOST").and_then(|h| h.strip_prefix("unix://").map(PathBuf::from));
    // Where each really is: nothing can be mounted over a link, and the link's end would be reached without it.
    let mut sockets: Vec<PathBuf> = [
        "docker.sock",
        "podman/podman.sock",
        "containerd/containerd.sock",
        "dbus/system_bus_socket",
        "systemd/private",
    ]
    .map(|s| run.join(s))
    .into_iter()
    .chain([".docker/desktop/docker.sock", ".docker/run/docker.sock"].map(|s| home.join(s)))
    .chain(entries(&home.join(".colima")).map(|e| e.join("docker.sock")))
    .chain(named)
    .filter_map(|s| s.canonicalize().ok())
    .filter(|s| !s.is_dir() && !s.starts_with(&users))
    .collect();
    sockets.sort();
    sockets.dedup();
    for socket in sockets {
        args.extend(["--ro-bind".to_owned(), "/dev/null".to_owned(), text(&socket)]);
    }
    args
}

/// The bubblewrap command line, up to the command it runs.
fn bubblewrap(folder: &Path, hidden: &[PathBuf]) -> Vec<String> {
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
    let secrets = secrets();
    // The runner's own files, where they are not in a folder hidden already. A file mounted over is shown again once
    // it is replaced, as the runner saves them (by a copy renamed over it), so a token's folder of its own
    // (`login::TOKENS`) is hidden whole. Any other folder is only mounted over file by file: `--config` may be in
    // /etc, /usr/local or ~/.config, and hiding those whole would take what a harness needs to run (certificates,
    // node, its own settings). The settings file holds no secret and is read-only here like everything outside the
    // agent's folder; a token loose beside it is moved into a folder of its own when it is next renewed.
    let mut own = Vec::new();
    for file in hidden.iter().filter(|f| !secrets.iter().any(|s| f.starts_with(s))) {
        match file.parent() {
            Some(dir)
                if dir.file_name() == Some(std::ffi::OsStr::new(crate::login::TOKENS))
                    && !home.starts_with(dir)
                    && !folder.starts_with(dir) =>
            {
                own.push(dir.to_owned())
            }
            _ => own.extend([file.clone(), beside(file).0]),
        }
    }
    for secret in secrets.iter().cloned().chain(keys).chain(own) {
        // What is not there needs no hiding, and cannot be mounted over.
        if secret.is_dir() {
            args.extend(["--tmpfs".to_owned(), text(&secret)]);
        } else if secret.exists() {
            args.extend(["--ro-bind".to_owned(), "/dev/null".to_owned(), text(&secret)]);
        }
    }
    args.extend(no_way_out(Path::new("/run"), &home, |name| std::env::var(name).ok().filter(|v| !v.is_empty())));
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
        let profile = seatbelt(Path::new("/work/fox \"quoted\""), &[], false);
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

    /// A program started in the sandbox can tell that it is, whatever its environment says.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_program_in_the_seatbelt_sandbox_is_refused_the_path_that_says_so() {
        assert!(!harbor_sdk::secret::inside());
        let profile = seatbelt(Path::new("/work"), &[], false);
        let out = std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", &profile, "/bin/ls", INSIDE])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(said.contains("Operation not permitted"), "{said}");
    }

    /// Run a program in the sandbox of an agent that works in `folder`.
    #[cfg(target_os = "macos")]
    fn boxed(folder: &Path, cmd: &[&str]) -> std::process::Output {
        let profile = seatbelt(folder, &[], false);
        std::process::Command::new("/usr/bin/sandbox-exec").arg("-p").arg(profile).args(cmd).output().unwrap()
    }

    /// `open` runs what an agent wrote outside its sandbox, so it is refused, and by the sandbox: -54 is its answer.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_app_an_agent_wrote_is_not_opened_outside_the_sandbox() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Way out.app/Contents");
        std::fs::create_dir_all(app.join("MacOS")).unwrap();
        let program = app.join("MacOS/out");
        std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let info = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>out</string><key>CFBundleIdentifier</key><string>town.harbor.test.out</string><key>LSBackgroundOnly</key><true/></dict></plist>";
        std::fs::write(app.join("Info.plist"), info).unwrap();
        let out = boxed(dir.path(), &["/usr/bin/open", "-g", &app.parent().unwrap().to_string_lossy()]);
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && said.contains("-54"), "{out:?}");
    }

    /// Docker's socket is refused by its name, wherever it is; another is not.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_seatbelt_sandbox_reaches_no_docker() {
        // Short: a socket's path has little room.
        let dir = tempfile::Builder::new().prefix("hb").tempdir_in("/private/tmp").unwrap();
        let reaches = |name: &str| {
            let socket = dir.path().join(name);
            let _listening = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            // Nothing answers, so a curl that got through gives up waiting (28), and one that did not says so (7).
            let curl = ["/usr/bin/curl", "-s", "-m", "1", "http://d/", "--unix-socket", &socket.to_string_lossy()];
            boxed(dir.path(), &curl).status.code()
        };
        let names = ["docker.sock", "docker.raw.sock", "podman-machine.sock", "containerd.sock", "other.sock"];
        assert_eq!(names.map(reaches), [Some(7), Some(7), Some(7), Some(7), Some(28)]);
    }

    /// Nor by another name: a socket that is refused can be neither moved nor linked, nor the folder tmux's are in.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_refused_socket_is_not_given_another_name() {
        let dir = tempfile::Builder::new().prefix("hb").tempdir_in("/private/tmp").unwrap();
        // No one's: a user's id is never this large.
        let tmux = PathBuf::from(format!("/private/tmp/tmux-99{}", std::process::id()));
        std::fs::create_dir_all(&tmux).unwrap();
        let docker = dir.path().join("docker.sock");
        let _one = std::os::unix::net::UnixListener::bind(&docker).unwrap();
        let _two = std::os::unix::net::UnixListener::bind(tmux.join("default")).unwrap();
        let (docker, folder) = (docker.to_string_lossy(), tmux.to_string_lossy());
        let inside = format!("{folder}/default");
        let to = dir.path().join("x");
        let to = to.to_string_lossy();
        let done: Vec<bool> = [
            ["/bin/mv", &docker],
            ["/bin/ln", &docker],
            ["/bin/mv", &folder],
            ["/bin/mv", &inside],
            ["/bin/ln", &inside],
        ]
        .map(|[how, from]| boxed(dir.path(), &[how, from, &to]).status.success())
        .into();
        let _ = std::fs::remove_dir_all(&tmux);
        assert_eq!(done, vec![false; 5]);
    }

    #[cfg(unix)]
    #[test]
    fn bubblewrap_hides_what_would_start_a_program_outside() {
        let root = tempfile::tempdir().unwrap();
        let root = real(root.path());
        let (run, home) = (root.join("run"), root.join("home"));
        let text = |p: &str| root.join(p).to_string_lossy().into_owned();
        assert_eq!(no_way_out(&run, &home, |_| None), Vec::<String>::new());
        for dir in
            ["run/user/1000/fnm_multishells", "run/screen", "run/podman", "home/.docker/desktop", "mux/tmux-1000"]
        {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for socket in ["run/podman/podman.sock", "home/.docker/desktop/docker.sock", "elsewhere.sock"] {
            std::fs::write(root.join(socket), "").unwrap();
        }
        // As Podman's stand-in for Docker has it: the two are one socket, hidden once and where it really is.
        std::os::unix::fs::symlink(root.join("run/podman/podman.sock"), root.join("run/docker.sock")).unwrap();
        let env = |name: &str| match name {
            "SSH_AUTH_SOCK" => Some(text("run/user/1000/keyring/ssh")),
            "TMUX_TMPDIR" => Some(text("mux")),
            "DOCKER_HOST" => Some(format!("unix://{}", text("elsewhere.sock"))),
            _ => None,
        };
        let line = no_way_out(&run, &home, env).join(" ").replace(&*root.to_string_lossy(), "");
        assert_eq!(
            line,
            "--tmpfs /run/user --tmpfs /run/screen --tmpfs /mux/tmux-1000 \
             --ro-bind-try /run/user/1000/fnm_multishells /run/user/1000/fnm_multishells \
             --ro-bind-try /run/user/1000/keyring/ssh /run/user/1000/keyring/ssh \
             --ro-bind /dev/null /elsewhere.sock --ro-bind /dev/null /home/.docker/desktop/docker.sock \
             --ro-bind /dev/null /run/podman/podman.sock"
        );
    }

    /// Only a harness that runs on its owner's plan may write the login keychain, where that sign-in is kept.
    #[test]
    fn the_seatbelt_profile_opens_the_keychain_only_to_a_harness_on_its_owners_plan() {
        let keychains = quoted(&home().join("Library/Keychains"));
        let writable = |plan| {
            let profile = seatbelt(Path::new("/work"), &[], plan);
            profile.lines().find(|l| l.starts_with("(allow file-write* (subpath")).unwrap().contains(&keychains)
        };
        assert_eq!((writable(false), writable(true)), (false, true));
    }

    #[test]
    fn the_seatbelt_profile_hides_the_runners_own_files_last() {
        let token = PathBuf::from("/conf/runner-r1.token");
        let profile = seatbelt(Path::new("/conf"), &[PathBuf::from("/conf/runner.toml"), token], false);
        let lines: Vec<&str> = profile.lines().collect();
        let n = lines.len();
        assert_eq!(
            lines[n - 2],
            "(deny file-read* file-write* (literal \"/conf/runner.toml\") (literal \"/conf/runner.lock\") (regex #\"^/conf/runner\\.tmp[0-9]+$\"))"
        );
        assert!(lines[n - 1].contains("(literal \"/conf/runner-r1.token\")"), "{profile}");
        assert!(lines[n - 1].contains("^/conf/runner-r1\\.tmp[0-9]+$"), "{profile}");
        assert!(seatbelt(Path::new("/work"), &[], false).lines().last().unwrap().contains("network-outbound"));
    }

    #[test]
    fn only_a_token_in_a_file_is_one_of_the_runners_own_files() {
        use harbor_sdk::secret::Kept;
        let file = Kept::File { path: PathBuf::from("/nowhere/runner-r1.token") };
        assert_eq!(
            own_files(Some(Path::new("/nowhere/runner.toml")), &file),
            [
                PathBuf::from("/nowhere/runner.toml"),
                PathBuf::from("/nowhere/runner-r1.token"),
                PathBuf::from("/nowhere/runner-tokens/runner-r1.token")
            ],
            "a token loose beside the settings, and where it goes when it is renewed"
        );
        let placed = Kept::File { path: PathBuf::from("/nowhere/runner-tokens/runner-r1.token") };
        assert_eq!(own_files(None, &placed), [PathBuf::from("/nowhere/runner-tokens/runner-r1.token")]);
        assert!(own_files(None, &Kept::Env).is_empty());
        assert!(own_files(None, &Kept::Keychain { item: "runner-r1".into() }).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bubblewrap_hides_a_tokens_folder_whole_and_any_other_file_by_file() {
        let dir = std::env::temp_dir().join(format!("harbor-own-{}", std::process::id()));
        let (work, tokens) = (dir.join("work"), dir.join(crate::login::TOKENS));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&tokens).unwrap();
        let (dir, tokens) = (real(&dir), real(&tokens));
        let conf = dir.join("runner.toml");
        let token = tokens.join("runner-r1");
        std::fs::write(&conf, "").unwrap();
        std::fs::write(&token, "secret").unwrap();
        let args = bubblewrap(Path::new("/elsewhere"), &[conf.clone(), token.clone()]).join(" ");
        assert!(args.contains(&format!("--tmpfs {} ", tokens.display())), "{args}");
        // Not the folder the settings are in, which may be /etc or ~/.config: only the file.
        assert!(args.contains(&format!("--ro-bind /dev/null {} ", conf.display())), "{args}");
        assert!(!args.contains(&format!("--tmpfs {} ", dir.display())), "{args}");
        let within = bubblewrap(&tokens.join("x"), std::slice::from_ref(&token)).join(" ");
        assert!(!within.contains(&format!("--tmpfs {} ", tokens.display())), "{within}");
        assert!(within.contains(&format!("--ro-bind /dev/null {} ", token.display())), "{within}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_path_in_a_pattern_matches_only_itself() {
        assert_eq!(pattern(Path::new("/Users/a.b/x+y")), "^/Users/a\\.b/x\\+y");
    }

    #[test]
    fn bubblewrap_binds_the_folder_for_writing_and_the_rest_for_reading() {
        let args = bubblewrap(Path::new("/work/fox"), &[]);
        let line = args.join(" ");
        assert!(
            line.starts_with("bwrap --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --bind /work/fox /work/fox "),
            "{line}"
        );
        assert!(line.ends_with("--unshare-pid --die-with-parent --chdir /work/fox --"), "{line}");
    }

    #[test]
    fn harnesses_are_another_user_only_where_the_runner_is_root_in_a_container() {
        let agents = |uid| Some(Apart { uid, home: PathBuf::from("/home/harbor") });
        assert_eq!(apart_as(Kind::Container, 0, Some("10001"), Some("/home/harbor")).unwrap(), agents(10001));
        assert_eq!(apart_as(Kind::Container, 10001, Some("10001"), None).unwrap(), None, "it cannot become another");
        for kind in [Kind::Seatbelt, Kind::Bubblewrap, Kind::None] {
            assert_eq!(apart_as(kind, 0, Some("10001"), None).unwrap(), None, "{kind:?}");
        }
        for named in [None, Some("0"), Some(""), Some("harbor")] {
            let e = apart_as(Kind::Container, 0, named, None).unwrap_err().to_string();
            assert!(e.contains("no agent is run as root"), "{named:?}: {e}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn harbors_folder_is_closed_to_everyone_but_the_runner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("harbor-alone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("runner.toml"), "").unwrap();
        std::os::unix::fs::symlink("/nowhere", dir.join("link")).unwrap();
        own_alone(&dir).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_container_is_its_own_sandbox() {
        // Only said by the runner's image; nothing here sets it, so this machine's own kind is one of the others.
        assert_ne!(kind(), Kind::Container);
        assert_eq!(Kind::Container.name(), "container");
    }
}
