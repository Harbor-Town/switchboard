//! Where a token is kept on this machine. On a Mac it is an item in the login Keychain, on an iPhone or iPad one in the
//! app's own keychain, and on Windows one in the Credential Manager: none is a file another program can read off the
//! disk, or that a backup carries unencrypted. Anywhere else, and wherever `HARBOR_TOKEN_STORE=file` says so, it is a
//! file only its owner can read.
//!
//! A program can also be handed its token in a variable (`Kept::Env`), which is kept nowhere.
//!
//! A runner's token is kept together with the switchboard it is for (`save_for`, `load_for`), and is given back only
//! for that switchboard. The settings file that says where the token is kept also says which switchboard to call,
//! and anything on the machine that can start the runner can hand it a settings file of its own: an agent in the
//! sandbox can, and the runner is let into the keychain where the agent is not. Without this, such a file naming
//! the runner's keychain item and another address would have the runner carry its token there.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 256 random bits, in hex: a word that whoever is not told it cannot guess.
pub fn word() -> String {
    let mut bits = [0u8; 32];
    aws_lc_rs::rand::fill(&mut bits).expect("the system gives random numbers");
    bits.iter().map(|b| format!("{b:02x}")).collect()
}

/// What every Harbor item in a keychain is filed under.
pub const SERVICE: &str = "town.harbor.Harbor";

/// Where one token is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "in", rename_all = "lowercase")]
pub enum Kept {
    /// An item in the operating system's keychain, by its account name.
    Keychain { item: String },
    /// A file only its owner can read.
    File { path: PathBuf },
    /// Nowhere: whoever starts the program gives it the token in a variable.
    Env,
}

/// Whether this machine has a keychain this build can use, and nothing has asked for files instead.
pub fn has_keychain() -> bool {
    cfg!(any(target_os = "macos", target_os = "ios", target_os = "windows"))
        && std::env::var("HARBOR_TOKEN_STORE").as_deref() != Ok("file")
}

/// An empty folder every Mac has and no harness needs, which the runner's Seatbelt profile refuses to read: how
/// a program tells that it was started inside the sandbox, by an agent (`inside`). Not from the environment, which an
/// agent sets as it likes, and not a path where nothing is, which is answered "not found" before the sandbox is asked.
pub const INSIDE: &str = "/private/var/empty";

/// Whether this program runs inside the sandbox agents are kept in. On a Mac the keychain answers the
/// program that kept an item wherever it runs, so a `runner` or a `harbor` started by an agent must not read one for it.
/// Elsewhere what is kept is in files, which the sandbox hides.
pub fn inside() -> bool {
    // On a Mac alone: an iPhone's own sandbox may refuse that folder to every app.
    cfg!(target_os = "macos")
        && std::fs::metadata(INSIDE).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
}

/// Refuse the keychain to a program an agent started: it would be given its person's token by running the program that
/// kept it, or could put another in its place.
fn outside() -> io::Result<()> {
    if inside() {
        return Err(other("this was started inside the agents' sandbox, where the keychain is not used"));
    }
    Ok(())
}

/// The place for a token called `name` on this machine: the keychain where there is one, else a file in `dir`.
pub fn place(name: &str, dir: &Path) -> Kept {
    if has_keychain() {
        Kept::Keychain { item: name.to_owned() }
    } else {
        Kept::File { path: dir.join(format!("{name}.token")) }
    }
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// The key on standard input: its first line that is not empty. A key is never an argument, which everyone on the
/// machine can see.
pub fn typed() -> io::Result<String> {
    use std::io::{IsTerminal, Read};
    if std::io::stdin().is_terminal() {
        eprintln!("Paste the key and press Enter{}:", if cfg!(unix) { " (it is not shown)" } else { "" });
        let mut line = String::new();
        let unseen = Unseen::from_now();
        let read = std::io::stdin().read_line(&mut line);
        drop(unseen);
        eprintln!();
        read?;
        return Ok(line.trim().to_owned());
    }
    let mut all = String::new();
    std::io::stdin().take(64 * 1024).read_to_string(&mut all)?;
    Ok(all.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_owned())
}

/// For as long as there is one, the terminal does not show what is typed, so a pasted key stays out of its scrollback.
pub struct Unseen {
    #[cfg(unix)]
    was: Option<libc::termios>,
}

impl Unseen {
    #[cfg(unix)]
    pub fn from_now() -> Self {
        // SAFETY: termios is plain data, and both calls are given a valid file descriptor and a pointer to it.
        unsafe {
            let mut was: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut was) != 0 {
                return Self { was: None };
            }
            let mut quiet = was;
            quiet.c_lflag &= !libc::ECHO;
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &quiet);
            Self { was: Some(was) }
        }
    }

    #[cfg(not(unix))]
    pub fn from_now() -> Self {
        Self {}
    }
}

// On every system, so that whoever holds one can end it: elsewhere there is nothing to undo.
impl Drop for Unseen {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(was) = &self.was {
            // SAFETY: as above.
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, was);
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod keychain {
    use super::*;

    fn entry(item: &str) -> io::Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, item).map_err(other)
    }

    pub fn save(item: &str, token: &str) -> io::Result<()> {
        entry(item)?.set_password(token).map_err(other)
    }

    pub fn load(item: &str) -> io::Result<Option<String>> {
        match entry(item)?.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(other(e)),
        }
    }

    pub fn forget(item: &str) -> io::Result<()> {
        match entry(item)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(other(e)),
        }
    }
}

/// The `keyring` crate keeps nothing on iOS, so there the app's keychain is asked directly: a generic password per
/// item, under `SERVICE`, readable while the device is unlocked.
#[cfg(target_os = "ios")]
mod keychain {
    use super::*;
    use security_framework::passwords;

    /// `errSecItemNotFound`: there is no such item.
    const NOT_FOUND: i32 = -25300;

    pub fn save(item: &str, token: &str) -> io::Result<()> {
        passwords::set_generic_password(SERVICE, item, token.as_bytes()).map_err(other)
    }

    pub fn load(item: &str) -> io::Result<Option<String>> {
        match passwords::get_generic_password(SERVICE, item) {
            Ok(token) => String::from_utf8(token).map(Some).map_err(other),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(other(e)),
        }
    }

    pub fn forget(item: &str) -> io::Result<()> {
        match passwords::delete_generic_password(SERVICE, item) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == NOT_FOUND => Ok(()),
            Err(e) => Err(other(e)),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows")))]
mod keychain {
    use super::*;

    fn none<T>() -> io::Result<T> {
        Err(other("this build has no keychain to keep a token in; keep it in a file"))
    }
    pub fn save(_: &str, _: &str) -> io::Result<()> {
        none()
    }
    pub fn load(_: &str) -> io::Result<Option<String>> {
        none()
    }
    pub fn forget(_: &str) -> io::Result<()> {
        none()
    }
}

/// Write `text` to `path` so that it is whole or absent, and readable by its owner alone from the moment it exists.
pub fn write_private(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// Whether two addresses are the same switchboard: the same scheme, host and port. One that is no address is the
/// same only as itself.
fn same_place(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a), reqwest::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin().is_tuple() && a.origin() == b.origin(),
        _ => a == b,
    }
}

impl Kept {
    /// Keep `token` here, in place of any kept before.
    pub fn save(&self, token: &str) -> io::Result<()> {
        match self {
            Kept::Keychain { item } => {
                outside()?;
                keychain::save(item, token)
            }
            Kept::File { path } => write_private(path, token),
            Kept::Env => Err(other("a token given in a variable is kept nowhere")),
        }
    }

    /// The token kept here, if there is one.
    pub fn load(&self) -> io::Result<Option<String>> {
        match self {
            Kept::Keychain { item } => {
                outside()?;
                keychain::load(item)
            }
            Kept::File { path } => match std::fs::read_to_string(path) {
                Ok(token) => Ok(Some(token.trim().to_owned()).filter(|t| !t.is_empty())),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            },
            Kept::Env => Ok(None),
        }
    }

    /// Throw away the token kept here. Nothing kept is not an error.
    pub fn forget(&self) -> io::Result<()> {
        match self {
            Kept::Keychain { item } => {
                outside()?;
                keychain::forget(item)
            }
            Kept::File { path } => match std::fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
            Kept::Env => Ok(()),
        }
    }

    /// Keep `token` here as the one for the switchboard at `url`, in place of any kept before.
    pub fn save_for(&self, token: &str, url: &str) -> io::Result<()> {
        self.save(&format!("{token} {url}"))
    }

    /// The token kept here, if there is one, to call the switchboard at `url` with. Refused if it was kept for
    /// another switchboard.
    ///
    /// One kept before tokens were kept with their switchboard is taken for `url` and kept so from now on, if it is
    /// a runner's own (`runner-...`). By then the runner has been started by whoever set it up, or no agent would be
    /// running to try anything. Anything else kept bare, such as the app's token for its person, is never given out
    /// here.
    pub fn load_for(&self, url: &str) -> io::Result<Option<String>> {
        let Some(kept) = self.load()? else { return Ok(None) };
        match kept.split_once(' ') {
            Some((token, its)) if same_place(its, url) => Ok(Some(token.to_owned())),
            Some((_, its)) => Err(other(format!(
                "the token in {self} is for the switchboard at {its}, and is not sent to {url}. To move this runner to another switchboard, sign it out and in again"
            ))),
            None if self.is_a_runners() => {
                self.save_for(&kept, url)?;
                Ok(Some(kept))
            }
            None => Err(other(format!("what is kept in {self} is not a runner's token"))),
        }
    }

    /// Whether this is a place `place` gives a runner's token: `runner-<id>`, in the keychain or as a file.
    fn is_a_runners(&self) -> bool {
        match self {
            Kept::Keychain { item } => item.starts_with("runner-"),
            Kept::File { path } => path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("runner-")),
            Kept::Env => false,
        }
    }

    /// Whether a new token can be kept here, so that one close to expiring can be replaced.
    pub fn keeps(&self) -> bool {
        !matches!(self, Kept::Env)
    }
}

impl std::fmt::Display for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Kept::Keychain { item } => write!(f, "the keychain item `{item}` of {SERVICE}"),
            Kept::File { path } => write!(f, "{}", path.display()),
            Kept::Env => write!(f, "the variable it is started with"),
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harbor-secret-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_token_in_a_file_is_kept_read_replaced_and_forgotten() {
        let kept = Kept::File { path: dir("file").join("deep").join("r1.token") };
        assert_eq!(kept.load().unwrap(), None);
        kept.save("harbor_r_one").unwrap();
        kept.save("harbor_r_two").unwrap();
        assert_eq!(kept.load().unwrap().as_deref(), Some("harbor_r_two"));
        kept.forget().unwrap();
        kept.forget().unwrap();
        assert_eq!(kept.load().unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_token_file_is_readable_by_its_owner_alone() {
        use std::os::unix::fs::PermissionsExt;
        let path = dir("mode").join("r1.token");
        Kept::File { path: path.clone() }.save("harbor_r_one").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1,
            "no half-written copy is left beside it"
        );
    }

    #[test]
    fn a_token_kept_for_a_switchboard_is_given_back_only_for_it() {
        let kept = Kept::File { path: dir("for").join("runner-r1.token") };
        kept.save_for("harbor_r_one", "https://sb.example").unwrap();
        for same in ["https://sb.example", "https://sb.example/", "https://SB.example:443/v1"] {
            assert_eq!(kept.load_for(same).unwrap().as_deref(), Some("harbor_r_one"), "{same}");
        }
        for other in
            ["https://evil.example", "http://sb.example", "https://sb.example:8443", "https://sb.example.evil.test"]
        {
            let e = kept.load_for(other).unwrap_err().to_string();
            assert!(e.contains("is for the switchboard at https://sb.example, and is not sent to"), "{e}");
        }
        assert_eq!(
            Kept::File { path: dir("for-none").join("runner-r1.token") }.load_for("https://sb.example").unwrap(),
            None
        );
    }

    /// A runner signed in before tokens were kept with their switchboard: its token is taken for the switchboard it
    /// is first started with, and for no other after that.
    #[test]
    fn a_runners_token_kept_bare_is_kept_for_the_first_switchboard_it_is_asked_for() {
        let kept = Kept::File { path: dir("bare").join("runner-r1.token") };
        kept.save("harbor_r_one").unwrap();
        assert_eq!(kept.load_for("https://sb.example").unwrap().as_deref(), Some("harbor_r_one"));
        assert!(kept.load_for("https://evil.example").is_err());
        assert_eq!(kept.load_for("https://sb.example").unwrap().as_deref(), Some("harbor_r_one"));
    }

    /// The app keeps its person's token bare, in the same keychain. A settings file that names it gets nothing.
    #[test]
    fn a_token_kept_bare_that_is_not_a_runners_is_never_given_out() {
        let kept = Kept::File { path: dir("person").join("person.token") };
        kept.save("harbor_p_one").unwrap();
        let e = kept.load_for("https://evil.example").unwrap_err().to_string();
        assert!(e.ends_with("is not a runner's token"), "{e}");
        assert_eq!(kept.load().unwrap().as_deref(), Some("harbor_p_one"), "and it is left as it was");
    }

    #[test]
    fn a_token_given_in_a_variable_is_kept_nowhere() {
        assert!(Kept::Env.save("t").is_err());
        assert_eq!((Kept::Env.load().unwrap(), Kept::Env.keeps()), (None, false));
    }

    #[test]
    fn where_a_token_is_kept_is_written_as_plain_json() {
        let kept: Kept = serde_json::from_str(r#"{"in": "keychain", "item": "runner-1"}"#).unwrap();
        assert_eq!(kept, Kept::Keychain { item: "runner-1".into() });
        assert_eq!(serde_json::to_string(&Kept::Env).unwrap(), r#"{"in":"env"}"#);
    }
}
