//! A secret on its way to one runner, through a switchboard that cannot read it: an API key a person gives a computer
//! of theirs that they do not sit at.
//!
//! A runner makes a `Lock` when it starts and tells the switchboard the half of it that only closes. Whoever sends a
//! secret agrees on a key with that half and one made for this secret alone (X25519, HKDF-SHA256), and seals it with
//! AES-256-GCM. What the secret is for goes in as well, so a sealed one put to another use does not open. The switchboard
//! is trusted to say whose lock is whose: one that was taken over could give its own.

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::agreement::{PrivateKey, UnparsedPublicKey, X25519, agree};
use aws_lc_rs::hkdf::{HKDF_SHA256, Salt};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;

/// How long a public half is, in bytes.
const HALF: usize = 32;
/// The longest thing sealed, in bytes. An API key is far shorter.
pub const LONGEST: usize = 2048;

pub struct Lock {
    private: PrivateKey,
    public: String,
}

impl Lock {
    pub fn new() -> Result<Self> {
        let private = PrivateKey::generate(&X25519).map_err(|_| anyhow!("could not make a lock"))?;
        let public = half(&private)?;
        Ok(Self { private, public: B64.encode(public) })
    }

    /// The half that closes it, for the switchboard to tell. It is safe in an address.
    pub fn public(&self) -> &str {
        &self.public
    }

    /// What `seal` was given, if it was for this lock and for `purpose`.
    pub fn open(&self, sealed: &str, purpose: &str) -> Result<String> {
        let mut all = B64.decode(sealed).context("it is not sealed as it should be")?;
        if all.len() <= HALF {
            bail!("it is not sealed as it should be");
        }
        let mut closed = all.split_off(HALF);
        let mine = B64.decode(&self.public).expect("it was written here");
        let key = key(&self.private, &all, &all, &mine)?;
        let text = key
            .open_in_place(once(), Aad::from(purpose), &mut closed)
            .map_err(|_| anyhow!("it was sealed to another lock"))?;
        Ok(std::str::from_utf8(text).context("it is not text")?.to_owned())
    }
}

/// What an API key is sealed for: this runner, under this name.
pub fn for_key(runner: &str, name: &str) -> String {
    format!("key {runner} {name}")
}

/// Seal `text` so that only the runner with this lock reads it, and only for `purpose`.
pub fn seal(lock: &str, text: &str, purpose: &str) -> Result<String> {
    if text.len() > LONGEST {
        bail!("that is too long to send");
    }
    let theirs = B64.decode(lock).ok().filter(|l| l.len() == HALF).context("that is no lock")?;
    let private = PrivateKey::generate(&X25519).map_err(|_| anyhow!("could not make a key"))?;
    let mut out = half(&private)?;
    let mut closed = text.as_bytes().to_vec();
    key(&private, &theirs, &out, &theirs)?
        .seal_in_place_append_tag(once(), Aad::from(purpose), &mut closed)
        .map_err(|_| anyhow!("could not seal it"))?;
    out.extend(closed);
    Ok(B64.encode(out))
}

fn half(private: &PrivateKey) -> Result<Vec<u8>> {
    Ok(private.compute_public_key().map_err(|_| anyhow!("could not make a key"))?.as_ref().to_vec())
}

/// Each key seals one thing and no second, so there is nothing for a nonce to tell apart.
fn once() -> Nonce {
    Nonce::assume_unique_for_key([0; 12])
}

fn key(mine: &PrivateKey, theirs: &[u8], sender: &[u8], lock: &[u8]) -> Result<LessSafeKey> {
    agree(mine, UnparsedPublicKey::new(&X25519, theirs), anyhow!("that is no lock"), |shared| {
        let of = [b"harbor sealed 1", sender, lock];
        let made = Salt::new(HKDF_SHA256, &[]).extract(shared);
        let okm = made.expand(&of, &AES_256_GCM).map_err(|_| anyhow!("could not make a key"))?;
        Ok(LessSafeKey::new(UnboundKey::from(okm)))
    })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn only_its_own_lock_opens_it_and_only_for_what_it_was_sealed_for() {
        let (lock, other) = (Lock::new().unwrap(), Lock::new().unwrap());
        let sealed = seal(lock.public(), "sk-test", "runner 1 claude").unwrap();
        assert_eq!(lock.open(&sealed, "runner 1 claude").unwrap(), "sk-test");
        assert!(lock.open(&sealed, "runner 2 claude").is_err());
        assert!(other.open(&sealed, "runner 1 claude").is_err());
        let again = seal(lock.public(), "sk-test", "runner 1 claude").unwrap();
        assert_ne!(sealed, again, "nobody can tell that it is the same key");
    }

    #[test]
    fn what_was_changed_on_the_way_does_not_open() {
        let lock = Lock::new().unwrap();
        let mut bytes = B64.decode(seal(lock.public(), "sk-test", "x").unwrap()).unwrap();
        for i in 0..bytes.len() {
            bytes[i] ^= 1;
            assert!(lock.open(&B64.encode(&bytes), "x").is_err(), "byte {i}");
            bytes[i] ^= 1;
        }
        assert!(lock.open("", "x").is_err());
        assert!(seal("not a lock", "sk-test", "x").is_err());
    }
}
