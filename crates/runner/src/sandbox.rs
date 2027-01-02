//! The sandbox a harness runs in, unless the runner's settings turn it off. Inside it an agent reads and writes its own
//! folder, and nothing else that is a person's (`closed`): to read more it asks (`outside`). Of the rest it reads the
//! system, and under the home folder the programs it is started with (`TOOLS`) and where the harnesses keep their
//! state; and it writes there and in temporary folders. It never reads the places keys are kept: SSH private keys, cloud
//! credentials, browser profiles, and Harbor's own files. The network is left open: a harness talks to its model.
//!
//! Docker is left open too, on purpose for now (decided 2027-01-02), so that agents can use it. Where it runs, it is a way
//! round all of this: an agent can have it start a container that is given any folder of its person's.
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

pub fn home() -> PathBuf {
    real(&std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/")))
}

/// Under the home folder: where each harness keeps its own state (sessions, settings), by its name in
/// `acp::HARNESSES`. Any agent may write them all. A harness's own are made before it is started (`make_state`): inside
/// the sandbox it could not make them itself, and would end without saying why. One whose folders are not all here does
/// not start on a computer it was never used on.
const KEEPS: &[(&str, &[&str])] = &[
    ("claude", &[".claude"]),
    ("codex", &[".codex"]),
    ("gemini", &[".gemini"]),
    ("opencode", &[".config/opencode", ".local/share/opencode", ".local/state"]),
    ("mock", &[]),
];

/// What any harness is given: the caches of the package managers that start them.
const CACHES: &[&str] = &[".cache", ".npm"];

/// What a Mac's programs write besides. It is there already, and is not made.
const LIBRARY: &[&str] = &["Library/Caches", "Library/Logs"];

/// Every folder under `home` that an agent may write besides its own.
fn state(home: &Path) -> impl Iterator<Item = PathBuf> {
    KEEPS.iter().flat_map(|(_, its)| *its).chain(CACHES).chain(LIBRARY).map(move |folder| home.join(folder))
}

/// Under the home folder: where Claude Code keeps every conversation of its person's, and of every agent without a folder
/// of its own.
const CLAUDE: &str = ".claude";

/// What in `CLAUDE` is how its person set it up, and holds for their agents too. They read it and do not change it.
const CLAUDE_SET_UP: &[&str] =
    &["settings.json", "CLAUDE.md", "agents", "commands", "output-styles", "plugins", "rules", "skills"];

/// A folder of an agent's own for the program it runs on, so that it can open its own conversations and nobody else's.
#[derive(Debug, Default)]
pub struct Own {
    pub folder: PathBuf,
    /// What tells the program to keep them there.
    pub env: Vec<(String, String)>,
}

impl Own {
    /// For agent `id`, whose harness is started with `cmd`. None for a program that has none yet, and on Linux.
    pub fn of(id: &str, cmd: &[String]) -> Result<Option<Self>> {
        if kind() != Kind::Seatbelt || crate::keys::which(cmd) != Some("claude") {
            return Ok(None);
        }
        let folder = harbor_sdk::settings::programs_folder(id)?.join("claude");
        let set = |name: &str| std::env::var(name).ok();
        // Its sign-in is its person's, in the login keychain under a name made from this, or from the folder where this is
        // not set. Empty is the name that a person's own Claude Code goes by. It is in no documentation: whoever moves
        // `acp::HARNESSES` to a later version tries it (`harbor runner probe claude` does not).
        let signed_in = set("CLAUDE_SECURESTORAGE_CONFIG_DIR").or_else(|| set("CLAUDE_CONFIG_DIR")).unwrap_or_default();
        let own = Self {
            env: vec![
                ("CLAUDE_CONFIG_DIR".to_owned(), folder.to_string_lossy().into_owned()),
                ("CLAUDE_SECURESTORAGE_CONFIG_DIR".to_owned(), signed_in),
            ],
            folder,
        };
        own.make(&home()).with_context(|| format!("could not make {}", own.folder.display()))?;
        Ok(Some(own))
    }

    /// The agent may write in the folder, so nothing in it is read here, and nothing written through a link.
    #[cfg(unix)]
    fn make(&self, home: &Path) -> Result<()> {
        std::fs::create_dir_all(&self.folder)?;
        for name in CLAUDE_SET_UP {
            let (theirs, here) = (home.join(CLAUDE).join(name), self.folder.join(name));
            if theirs.exists() && std::fs::symlink_metadata(&here).is_err() {
                std::os::unix::fs::symlink(theirs, here)?;
            }
        }
        // The tool servers a person gave Claude Code everywhere are in a file with much else. They are taken from it once.
        let config = self.folder.join(".claude.json");
        if std::fs::symlink_metadata(&config).is_err() {
            let theirs = harbor_sdk::read_saved(&home.join(".claude.json"));
            let servers =
                serde_json::json!({"mcpServers": theirs["mcpServers"].as_object().cloned().unwrap_or_default()});
            harbor_sdk::secret::write_private(&config, &servers.to_string())?;
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn make(&self, _: &Path) -> Result<()> {
        Ok(())
    }
}

/// Make what the harness `cmd` starts keeps its state in, under `home`. Only that harness's: another's folder would be
/// a sign that it is used here, which is what `harbor setup` goes by. One that cannot be made is said and no more: a
/// harness set up to keep its state elsewhere starts without it.
fn make_state(cmd: &[String], home: &Path) {
    let its = crate::acp::HARNESSES
        .iter()
        .find(|(name, _)| crate::acp::known(name).as_deref() == Some(cmd))
        .and_then(|(name, _)| KEEPS.iter().find(|(n, _)| n == name))
        .map_or(&[][..], |(_, folders)| folders);
    for folder in CACHES.iter().chain(its) {
        let folder = home.join(folder);
        if let Err(e) = std::fs::create_dir_all(&folder) {
            say!("runner: could not make {}, which the harness may keep its state in: {e}", folder.display());
        }
    }
}

/// Under the home folder: what an agent may read and not change. The programs that harnesses and their tools are, where
/// people put them, and how git, ssh and npm are set up. Kept short: what is not here is asked for.
const TOOLS: &[&str] = &[
    ".local/bin",
    ".local/lib",
    ".local/share/claude",
    ".local/share/fnm",
    ".local/share/mise",
    ".local/share/pnpm",
    ".local/share/uv",
    ".asdf",
    ".tool-versions",
    ".bun",
    ".cargo/bin",
    ".cargo/registry",
    ".deno",
    ".nix-profile",
    ".nodenv",
    ".npm-global",
    ".nvm",
    ".pyenv",
    ".rbenv",
    ".rustup",
    ".volta",
    "go",
    "Library/pnpm",
    ".gitconfig",
    ".gitconfig.local",
    ".gitignore_global",
    ".config/git/attributes",
    ".config/git/config",
    ".config/git/ignore",
    ".config/mise",
    ".npmrc",
    ".ssh/config",
    ".ssh/config.d",
    ".ssh/known_hosts",
    // What those two programs add to the config of ssh, which does not start without it.
    ".colima/ssh_config",
    ".orbstack/ssh/config",
    "Library/Keychains",
];

/// Where people keep what is theirs: their homes, other disks, and where agents' folders are. Closed to an agent but for
/// what is opened to it. None is in another.
pub fn closed() -> Vec<PathBuf> {
    let others: &[&str] =
        if cfg!(target_os = "macos") { &["/Users", "/Volumes"] } else { &["/home", "/mnt", "/media", "/run/media"] };
    let all: Vec<PathBuf> = others
        .iter()
        .map(|dir| real(Path::new(dir)))
        .chain([home(), real(&harbor_sdk::settings::place())])
        // A service may have no home but `/`, and that is the system.
        .filter(|dir| dir.parent().is_some() && dir.is_dir())
        .collect();
    let mut all: Vec<_> =
        all.iter().filter(|dir| !all.iter().any(|d| d != *dir && dir.starts_with(d))).cloned().collect();
    all.dedup();
    all
}

/// What of `closed` an agent reads besides its own folder.
#[derive(Debug, Default)]
pub struct Opened {
    /// Its tools, its harness's state, and what its person let it read.
    pub reads: Vec<PathBuf>,
    /// The program it is started with, this one (`outside`), and the Node that is found first. They are opened after what
    /// is hidden, as Harbor's own Node may be in Harbor's folder.
    pub programs: Vec<PathBuf>,
    /// Where it writes besides: what its harness keeps.
    pub state: Vec<PathBuf>,
    /// It may read and change Claude Code's settings beside `CLAUDE`, which are its person's.
    pub claude_json: bool,
}

impl Opened {
    /// For a harness started with `cmd`, whose person lets it read the `copies`, and that has this folder of its `own`.
    pub fn of(cmd: &[String], copies: Option<&Path>, own: Option<&Own>) -> Self {
        let home = home();
        // Claude Code without a folder of its own needs its person's, and so may a command line of their own.
        let claude_json =
            own.is_none() && (kind() != Kind::Seatbelt || crate::keys::which(cmd).is_none_or(|name| name == "claude"));
        let claude = home.join(CLAUDE);
        let state: Vec<PathBuf> = state(&home)
            .filter(|folder| claude_json || *folder != claude)
            .chain(own.map(|own| own.folder.clone()))
            .collect();
        let set_up = own.into_iter().flat_map(|_| CLAUDE_SET_UP.iter().map(|name| claude.join(name)));
        // By the name it goes by and by where it is, as a person may have made it a link. Never one that leads to the whole
        // home folder.
        let there = |all: Vec<PathBuf>| {
            let both = all.into_iter().flat_map(|p| [real(&p), p]);
            both.filter(|p| p.exists() && !home.starts_with(p)).collect()
        };
        let mut reads: Vec<PathBuf> =
            TOOLS.iter().map(|t| home.join(t)).chain(state.iter().cloned()).chain(set_up).collect();
        // The public halves of SSH keys. Nothing says what a private one is called, so those are not opened at all.
        let ssh = std::fs::read_dir(home.join(".ssh")).into_iter().flatten().flatten().map(|e| e.path());
        reads.extend(ssh.filter(|p| p.extension().is_some_and(|e| e == "pub")));
        // Homebrew, and where Windows' own Linux keeps how names are looked up.
        reads.extend(["/home/linuxbrew/.linuxbrew", "/mnt/wsl"].map(PathBuf::from));
        reads.extend(copies.map(Path::to_owned));
        // Not from where an agent may write: it would say there what the next session is to open.
        let agents_own: Vec<PathBuf> = state.iter().cloned().flat_map(|p| [real(&p), p]).collect();
        let on_path = |program: &str| {
            let paths = std::env::var_os("PATH")?;
            let mut dirs = std::env::split_paths(&paths).filter(|d| !agents_own.iter().any(|own| d.starts_with(own)));
            dirs.find(|dir| dir.join(program).is_file()).map(|dir| dir.join(program))
        };
        let mut programs: Vec<PathBuf> = std::env::current_exe().into_iter().collect();
        if let Some(node) = on_path("node").and_then(|n| Some(real(&n).parent()?.parent()?.to_owned())) {
            programs.extend([node.join("bin"), node.join("lib")]);
        }
        for program in cmd.first().map(String::as_str).into_iter().chain(["node"]) {
            // One that is found is often a link, and lies with others that it starts.
            let found = on_path(program).filter(|_| !program.contains('/'));
            programs.extend(found.as_ref().and_then(|p| p.parent()).map(Path::to_owned));
            let file = real(&found.unwrap_or_else(|| PathBuf::from(program)));
            programs.extend(package(&file));
            programs.push(file);
        }
        // Opened after what is hidden, so never anything of that, but for the Node that Harbor brings.
        let harbors = real(&harbor_sdk::settings::dir());
        let hidden = secrets();
        programs.retain(|p| {
            let p = real(p);
            let brought = p.strip_prefix(&harbors).is_ok_and(|rest| rest.iter().any(|name| name == "node"));
            brought || !hidden.iter().any(|secret| p.starts_with(secret))
        });
        Self { reads: there(reads), programs: there(programs), state, claude_json }
    }
}

/// The npm package a file is in, which for `npx` is npm.
fn package(file: &Path) -> Option<PathBuf> {
    let packages = file.ancestors().find(|dir| dir.ends_with("node_modules"))?;
    let mut rest = file.strip_prefix(packages).ok()?.iter();
    let first = packages.join(rest.next()?);
    // One with a scope is a folder further in: `@openai/codex`.
    let scope = first.file_name().is_some_and(|name| name.to_string_lossy().starts_with('@'));
    if scope { Some(first.join(rest.next()?)) } else { Some(first) }
}

/// What no agent reads, whoever says so: where keys are kept, Harbor's own files, what other agents work on, and the
/// conversations of its person's own Claude Code, where those of agents from before they had a folder each are too.
pub fn never(hidden: &[PathBuf]) -> Vec<PathBuf> {
    let harbors = real(&harbor_sdk::settings::place());
    let chats = ["projects", "history.jsonl"].map(|name| home().join(CLAUDE).join(name));
    secrets().into_iter().chain([home().join(".ssh"), harbors]).chain(chats).chain(hidden.iter().cloned()).collect()
}

/// Under the home folder, where an agent may write but not here: fnm puts on a shell's path what it finds in these.
const SHELLS: &[&str] = &["Library/Caches/fnm_multishells", ".local/state/fnm_multishells", ".cache/fnm_multishells"];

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

/// Whether the sandbox here keeps an agent to its folder by closing the rest. A container has nothing else in it.
pub fn keeps_in() -> bool {
    matches!(kind(), Kind::Seatbelt | Kind::Bubblewrap)
}

/// The command that runs `cmd` in this machine's sandbox, writing only under `folder` and reading none of `hidden`
/// (from `own_files`). It reads the `copies` its person let it have besides. `plan` is `acp::Given::plan`: the harness runs on what it is signed in to on this computer,
/// and may keep that sign-in up to date. The folders the harness keeps its state in are made, if they are not there.
pub fn wrap(
    cmd: &[String],
    folder: &Path,
    copies: Option<&Path>,
    own: Option<&Own>,
    hidden: &[PathBuf],
    plan: bool,
) -> Result<Vec<String>> {
    if keeps_in() {
        make_state(cmd, &home());
    }
    let opened = &Opened::of(cmd, copies, own);
    let wrapped = match kind() {
        Kind::Container => return Ok(cmd.to_vec()),
        Kind::Seatbelt => {
            vec!["/usr/bin/sandbox-exec".to_owned(), "-p".to_owned(), seatbelt(folder, hidden, plan, opened)]
        }
        Kind::Bubblewrap => bubblewrap(folder, hidden, opened),
        Kind::None => bail!(
            "this machine has no sandbox the runner can use (on Linux, install bubblewrap or use the runner's Docker image). To let agents run without one, turn it off: `harbor runner config set sandbox off`, or start the runner with --unrestricted"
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

/// Reading what is in a file or a folder, and not what it is.
const LOOK: &str = "file-read-data file-read-xattr";

/// All of reading, with those two by name: Seatbelt holds a rule for one of them over a later one for `file-read*`.
const READ: &str = "file-read* file-read-data file-read-xattr";

/// The Seatbelt profile. A later rule wins over an earlier one.
fn seatbelt(folder: &Path, hidden: &[PathBuf], plan: bool, opened: &Opened) -> String {
    let home = home();
    let subpaths =
        |paths: &[PathBuf]| paths.iter().map(|p| format!("(subpath {})", quoted(p))).collect::<Vec<_>>().join(" ");
    let literals =
        |paths: &[PathBuf]| paths.iter().map(|p| format!("(literal {})", quoted(p))).collect::<Vec<_>>().join(" ");
    let mut writable = vec![
        real(folder),
        PathBuf::from("/private/tmp"),
        PathBuf::from("/private/var/folders"),
        real(&std::env::temp_dir()),
        PathBuf::from("/dev"),
    ];
    // Where each is, and by its name too, for when it is a link of the person's own.
    writable.extend(opened.state.iter().cloned().flat_map(|p| [real(&p), p]).filter(|p| !home.starts_with(p)));
    // On a Mac a harness keeps its plan's sign-in in the login keychain, and renews it there.
    writable.extend(plan.then(|| home.join(PLAN_STATE)));
    let ssh = pattern(&real(&home.join(".ssh")));
    let own = hidden.iter().map(|file| {
        let (lock, copies) = beside(file);
        format!(
            "(deny {READ} file-write* (literal {}) (literal {}) (regex #\"{copies}\"))",
            quoted(file),
            quoted(&lock)
        )
    });
    let claude_json = format!("(regex #\"{}\")", pattern(&home.join(".claude.json")));
    [
        "(version 1)".to_owned(),
        "(allow default)".to_owned(),
        // To look at what a path is stays open everywhere: programs follow a path from its top. So names can be guessed,
        // and nothing listed or read. What is `literal` is for a file, which `subpath` takes too.
        format!("(deny {LOOK} {})", subpaths(&closed())),
        format!("(allow {LOOK} {} {})", subpaths(&writable), subpaths(&opened.reads)),
        format!("({} {LOOK} {claude_json})", if opened.claude_json { "allow" } else { "deny" }),
        // No other program reads or opens for it what it cannot: the Finder and the rest, which run outside this.
        "(deny appleevent-send lsopen)".to_owned(),
        "(deny file-write*)".to_owned(),
        format!("(allow file-write* {})", subpaths(&writable)),
        format!("(deny file-write* {})", subpaths(&SHELLS.iter().map(|s| home.join(s)).collect::<Vec<_>>())),
        // Each of those itself stays where it is. What is there when the next session starts is opened to it, and a link put
        // in its place would open whatever that leads to.
        format!("(deny file-write-unlink file-write-create {})", literals(&writable)),
        // Nor is one marked as an application, or whoever opens the folder starts it, out of here. There are two ways to.
        format!("(deny file-write-finderinfo {})", literals(&writable)),
        format!(
            "(deny file-write-xattr (require-all (require-any {}) (xattr \"com.apple.FinderInfo\")))",
            literals(&writable)
        ),
        // Claude Code keeps its settings beside its folder, and replaces them through a copy next to it.
        format!("({} file-write* {claude_json})", if opened.claude_json { "allow" } else { "deny" }),
        format!("(deny {READ} file-write* {})", subpaths(&secrets())),
        // How a runner started in here knows where it is, and reads no kept key (`inside`).
        format!("(deny {READ} (literal {}))", quoted(Path::new(INSIDE))),
        // SSH private keys, by their usual names. The config, the known hosts and the public halves stay readable,
        // and the agent holding the keys can still be asked to sign with them.
        format!("(deny {READ} file-write* (regex #\"{ssh}/id_[^/]*$\"))"),
        format!("(allow {READ} (regex #\"{ssh}/id_[^/]*\\.pub$\"))"),
    ]
    .into_iter()
    // Last, so that they are hidden even in a folder the agent may write.
    .chain(own)
    // With nothing to name, the rule would be for everything.
    .chain((!opened.programs.is_empty()).then(|| format!("(allow {LOOK} {})", subpaths(&opened.programs))))
    .collect::<Vec<_>>()
    .join("\n")
}

/// The bubblewrap command line, up to the command it runs.
fn bubblewrap(folder: &Path, hidden: &[PathBuf], opened: &Opened) -> Vec<String> {
    let home = home();
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let mut args: Vec<String> = ["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
        .map(str::to_owned)
        .to_vec();
    let folder = real(folder);
    let closed = closed();
    for dir in &closed {
        args.extend(["--tmpfs".to_owned(), text(dir)]);
    }
    // What is in none of those is there already.
    let hidden_away = |p: &&PathBuf| closed.iter().any(|dir| p.starts_with(dir));
    for open in opened.reads.iter().filter(hidden_away) {
        args.extend(["--ro-bind-try".to_owned(), text(open), text(open)]);
    }
    args.extend(["--bind".to_owned(), text(&folder), text(&folder)]);
    for state in opened.state.iter().cloned().chain(opened.claude_json.then(|| home.join(".claude.json"))) {
        let at = real(&state);
        args.extend(["--bind-try".to_owned(), text(&state), text(&state)]);
        if at != state {
            args.extend(["--bind-try".to_owned(), text(&at), text(&at)]);
        }
    }
    for shells in SHELLS.iter().map(|s| home.join(s)) {
        args.extend(["--ro-bind-try".to_owned(), text(&shells), text(&shells)]);
    }
    let mut keys: Vec<PathBuf> =
        std::fs::read_dir(real(&home.join(".ssh"))).into_iter().flatten().flatten().map(|e| e.path()).collect();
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
    // After what is hidden, as Harbor's own Node may be in there.
    // What is in a folder that was opened is there with it, and its links are as they are.
    let seen: Vec<PathBuf> = opened.reads.iter().chain(&opened.state).cloned().collect();
    let away = |p: &&PathBuf| {
        closed.iter().chain(&secrets).any(|dir| p.starts_with(dir)) && !seen.iter().any(|dir| p.starts_with(dir))
    };
    for open in opened.programs.iter().filter(away) {
        args.extend(["--ro-bind".to_owned(), text(open), text(open)]);
    }
    // What is closed is empty and stays so: what an agent wrote there would be lost with it.
    for dir in closed {
        args.extend(["--remount-ro".to_owned(), text(&dir)]);
    }
    // Its own process ids, so that nothing inside can signal what is outside, and ended with the runner.
    args.extend(["--unshare-pid", "--die-with-parent", "--chdir"].map(str::to_owned));
    args.push(text(&folder));
    args.push("--".to_owned());
    args
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A harness is started on a computer it was never used on, so what it writes is made for it, and nothing of the
    /// others' is.
    #[test]
    fn each_harness_is_given_the_folders_it_keeps_its_state_in_and_no_others() {
        let own = vec!["npx".to_owned(), "one-of-my-own".to_owned()];
        let known = crate::acp::HARNESSES.iter().map(|(name, _)| {
            let (_, its) = KEEPS.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("{name} is not in KEEPS"));
            (*name, crate::acp::known(name).unwrap(), *its)
        });
        for (name, cmd, its) in known.chain([("own", own, &[][..])]) {
            let home = std::env::temp_dir().join(format!("harbor-state-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&home).unwrap();
            make_state(&cmd, &home);
            let made: Vec<_> = state(&home).filter(|folder| folder.is_dir()).collect();
            std::fs::remove_dir_all(&home).unwrap();
            let want: Vec<_> = its.iter().chain(CACHES).map(|folder| home.join(folder)).collect();
            assert_eq!(made, want, "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_seatbelt_profile_lets_an_agent_write_its_folder_and_hides_the_keys() {
        let profile = seatbelt(Path::new("/work/fox \"quoted\""), &[], false, &Opened::default());
        let home = home();
        let at = |rule: &str| profile.find(rule).unwrap_or_else(|| panic!("{rule} is not in {profile}"));
        for (closed, opened) in [
            ("(deny file-read-data file-read-xattr (subpath", "(allow file-read-data file-read-xattr (subpath"),
            ("(deny file-write*)", "(allow file-write* (subpath"),
        ] {
            assert!(at(closed) < at(&format!("{opened} \"/work/fox \\\"quoted\\\"\")")));
        }
        let deny = profile
            .lines()
            .find(|l| l.starts_with("(deny file-read* file-read-data file-read-xattr file-write* (subpath"))
            .unwrap();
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
        let profile = seatbelt(Path::new("/work"), &[], false, &Opened::default());
        let out = std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", &profile, "/bin/ls", INSIDE])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(said.contains("Operation not permitted"), "{said}");
    }

    /// An agent on Claude Code opens its own conversations, and neither another agent's nor its person's. It reads how its
    /// person set Claude Code up, and does not change it. So does an agent on another program, without the reading.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_agent_opens_its_own_conversations_alone() {
        let claude = crate::acp::known("claude").unwrap();
        let dir = real(&std::env::current_exe().unwrap().parent().unwrap().join(format!("own-{}", std::process::id())));
        let own = |id: &str| Own { folder: dir.join(id), env: Vec::new() };
        let home = dir.join("home");
        for folder in [dir.join("fox"), dir.join("owl"), home.join(CLAUDE).join("skills")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(home.join(CLAUDE).join("settings.json"), "{}").unwrap();
        std::fs::write(home.join(".claude.json"), json!({"mcpServers": {"a": {}}, "other": 1}).to_string()).unwrap();
        own("fox").make(&home).unwrap();
        own("owl").make(&home).unwrap();
        own("fox").make(&home).unwrap();
        let config = std::fs::read_to_string(dir.join("fox/.claude.json")).unwrap();
        assert_eq!(config, r#"{"mcpServers":{"a":{}}}"#);
        assert!(dir.join("fox/settings.json").is_symlink() && !dir.join("fox/CLAUDE.md").exists());

        // As if all of this were in a place that is closed, as it is under a person's home.
        let fox = own("fox");
        let closed = format!(
            "(deny {LOOK} {})",
            ["home", "owl"].map(|d| format!("(subpath {})", quoted(&dir.join(d)))).join(" ")
        );
        let profile = seatbelt(Path::new("/work"), &[], false, &Opened::of(&claude, None, Some(&fox)));
        let try_to = |program: &str, path: PathBuf| {
            let mut run = std::process::Command::new("/usr/bin/sandbox-exec");
            run.args(["-p", &format!("{profile}\n{closed}"), program]).arg(path).output().unwrap().status.success()
        };
        assert!(try_to("/usr/bin/touch", dir.join("fox/chat")) && try_to("/bin/cat", dir.join("fox/chat")));
        assert!(!try_to("/usr/bin/touch", dir.join("owl/chat")), "another agent's");
        std::fs::remove_dir_all(&dir).unwrap();

        let person = super::home();
        let with =
            |cmd: &[String], own: Option<&Own>| seatbelt(Path::new("/work"), &[], false, &Opened::of(cmd, None, own));
        let opens = |profile: &str| {
            profile
                .lines()
                .any(|l| l.starts_with("(allow file-write* (subpath") && l.contains(&quoted(&person.join(CLAUDE))))
        };
        assert!(!opens(&with(&claude, Some(&fox))) && !opens(&with(&crate::acp::known("codex").unwrap(), None)));
        assert!(opens(&with(&claude, None)), "one that is tried or signed in goes by its person's");
    }

    /// What is opened last is never what is hidden before it.
    #[cfg(unix)]
    #[test]
    fn a_program_that_is_a_link_to_a_secret_is_not_opened() {
        let dir = std::env::temp_dir().join(format!("harbor-program-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (secret, program) = (harbor_sdk::settings::dir(), dir.join("program"));
        let _ = std::fs::remove_file(&program);
        std::os::unix::fs::symlink(&secret, &program).unwrap();
        let opened = Opened::of(&[program.to_string_lossy().into_owned()], None, None);
        assert!(!opened.programs.iter().any(|p| real(p).starts_with(real(&secret))), "{opened:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Only a harness that runs on its owner's plan may write the login keychain, where that sign-in is kept.
    #[test]
    fn the_seatbelt_profile_opens_the_keychain_only_to_a_harness_on_its_owners_plan() {
        let keychains = quoted(&home().join("Library/Keychains"));
        let writable = |plan| {
            let profile = seatbelt(Path::new("/work"), &[], plan, &Opened::default());
            profile.lines().find(|l| l.starts_with("(allow file-write* (subpath")).unwrap().contains(&keychains)
        };
        assert_eq!((writable(false), writable(true)), (false, true));
    }

    #[test]
    fn the_seatbelt_profile_hides_the_runners_own_files_last() {
        let token = PathBuf::from("/conf/runner-r1.token");
        let profile =
            seatbelt(Path::new("/conf"), &[PathBuf::from("/conf/runner.toml"), token], false, &Opened::default());
        let lines: Vec<&str> = profile.lines().collect();
        let n = lines.len();
        assert_eq!(
            lines[n - 2],
            "(deny file-read* file-read-data file-read-xattr file-write* (literal \"/conf/runner.toml\") (literal \"/conf/runner.lock\") (regex #\"^/conf/runner\\.tmp[0-9]+$\"))"
        );
        assert!(lines[n - 1].contains("(literal \"/conf/runner-r1.token\")"), "{profile}");
        assert!(lines[n - 1].contains("^/conf/runner-r1\\.tmp[0-9]+$"), "{profile}");
        assert!(seatbelt(Path::new("/work"), &[], false, &Opened::default()).lines().last().unwrap().contains(".pub$"));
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
        let args = bubblewrap(Path::new("/elsewhere"), &[conf.clone(), token.clone()], &Opened::default()).join(" ");
        assert!(args.contains(&format!("--tmpfs {} ", tokens.display())), "{args}");
        // Not the folder the settings are in, which may be /etc or ~/.config: only the file.
        assert!(args.contains(&format!("--ro-bind /dev/null {} ", conf.display())), "{args}");
        assert!(!args.contains(&format!("--tmpfs {} ", dir.display())), "{args}");
        let within = bubblewrap(&tokens.join("x"), std::slice::from_ref(&token), &Opened::default()).join(" ");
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
        let args = bubblewrap(Path::new("/work/fox"), &[], &Opened::default());
        let line = args.join(" ");
        assert!(line.starts_with("bwrap --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp "), "{line}");
        let at = |arg: &str| line.find(arg).unwrap_or_else(|| panic!("{arg} is not in {line}"));
        for dir in closed() {
            let (empty, kept) = (format!("--tmpfs {} ", dir.display()), format!("--remount-ro {} ", dir.display()));
            assert!(at(&empty) < at("--bind /work/fox /work/fox ") && at("--bind /work/fox /work/fox ") < at(&kept));
        }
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
