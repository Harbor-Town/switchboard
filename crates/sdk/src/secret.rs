//! Where a token is kept on this machine. On a Mac it is an item in the login Keychain, and on Windows one in the
//! Credential Manager: neither is a file another program can read off the disk. Anywhere else, and wherever
//! `HARBOR_TOKEN_STORE=file` says so, it is a file only its owner can read.
//!
//! A program can also be handed its token in a variable (`Kept::Env`), which is kept nowhere.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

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
    cfg!(any(target_os = "macos", target_os = "windows"))
        && std::env::var("HARBOR_TOKEN_STORE").as_deref() != Ok("file")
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

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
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

impl Kept {
    /// Keep `token` here, in place of any kept before.
    pub fn save(&self, token: &str) -> io::Result<()> {
        match self {
            Kept::Keychain { item } => keychain::save(item, token),
            Kept::File { path } => write_private(path, token),
            Kept::Env => Err(other("a token given in a variable is kept nowhere")),
        }
    }

    /// The token kept here, if there is one.
    pub fn load(&self) -> io::Result<Option<String>> {
        match self {
            Kept::Keychain { item } => keychain::load(item),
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
            Kept::Keychain { item } => keychain::forget(item),
            Kept::File { path } => match std::fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
            Kept::Env => Ok(()),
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
