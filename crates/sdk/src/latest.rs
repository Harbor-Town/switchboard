//! What Harbor's newest releases are: one small file, `latest.json`, beside the releases' own files, and its signature,
//! `latest.json.sig`. It is the one place that says so: the app, `harbor update` and harbor.town all read it.
//!
//!   {
//!     "published": "2026-12-27T06:00:00Z",
//!     "releases": {
//!       "app": {"latest": "0.4.2", "oldest_supported": "0.4.1"},
//!       "switchboard": {"latest": "0.4.3", "oldest_supported": "0.4.2"}
//!     }
//!   }
//!
//! There is one entry in `releases` for each thing that is released by itself. The Mac's programs come with the app, and
//! those for Linux and Windows with the switchboard. `app` is the app for computers; the one for phones comes out when
//! Apple has let it, so it has an entry of its own, `ios`, once it is in the App Store. An app older than `oldest_supported` goes no further until it is
//! updated. What is out there reads this file for good, so a field may be added, and none is ever taken away or given
//! another meaning; a reader passes over those it does not know.
//!
//! It is believed only if the signature was made with Harbor's release key, whose public half is `KEY`: whoever serves the
//! file, or stands between, can keep the news from arriving, or give an older one that we signed, but cannot name a release
//! that was never ours.

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;

/// Where the releases are, each in a folder of its version, and `latest.json` beside them.
pub const DOWNLOADS: &str = "https://dl.harbor.town/harbor";

/// The public half of the key it is signed with (Ed25519). The private half is the ship workflow's alone.
pub const KEY: &str = "pMlgNQYlekxTISASWR16C4JEei2LlwJ71pwsbE/Z2vk=";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Latest {
    pub releases: Releases,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Releases {
    pub app: Release,
    pub switchboard: Release,
    /// The app in the App Store, once it is there.
    pub ios: Option<Release>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Release {
    /// The newest version of it.
    pub latest: String,
    /// The oldest version that still works with the rest, and can be updated from.
    pub oldest_supported: String,
}

/// What a file says, if `signature` is `key`'s for it.
fn signed(body: &[u8], signature: &[u8], key: &str) -> Result<Latest> {
    let key = STANDARD.decode(key).context("not a key")?;
    let signature = STANDARD.decode(signature.trim_ascii()).unwrap_or_default();
    if aws_lc_rs::signature::UnparsedPublicKey::new(&aws_lc_rs::signature::ED25519, key)
        .verify(body, &signature)
        .is_err()
    {
        // The two files are replaced one after the other, so for a moment they do not go together.
        bail!(
            "its signature is not Harbor's for it, so it is not believed; if a release is just coming out, try again in a minute"
        );
    }
    Ok(serde_json::from_slice(body)?)
}

/// Read it from the folder the releases are in.
pub async fn read(downloads: &str, key: &str) -> Result<Latest> {
    let url = format!("{downloads}/latest.json");
    let http = crate::tls::http().timeout(std::time::Duration::from_secs(20)).build()?;
    let get = async |url: &str| http.get(url).send().await?.error_for_status()?.bytes().await;
    let said = async { signed(&get(&url).await?, &get(&format!("{url}.sig")).await?, key) };
    said.await.with_context(|| format!("could not learn the newest release from {url}"))
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn the_key_built_in_is_a_key() {
        assert_eq!(STANDARD.decode(KEY).unwrap().len(), 32);
    }

    #[test]
    fn only_what_harbors_key_signed_is_believed() {
        let pair = Ed25519KeyPair::generate().unwrap();
        let key = STANDARD.encode(pair.public_key().as_ref());
        let body = br#"{"published": "2026-12-27T06:00:00Z", "releases": {"later": {},
            "app": {"latest": "0.4.2", "oldest_supported": "0.4.1"},
            "switchboard": {"latest": "0.4.3", "oldest_supported": "0.4.2", "more": 1}}}"#;
        let signature = STANDARD.encode(pair.sign(body).as_ref()) + "\n";
        let said = signed(body, signature.as_bytes(), &key).unwrap();
        assert_eq!((&*said.releases.app.latest, &*said.releases.switchboard.latest), ("0.4.2", "0.4.3"));
        assert_eq!(said.releases.ios, None);

        let changed = String::from_utf8_lossy(body).replace("0.4.3", "0.4.9");
        assert!(signed(changed.as_bytes(), signature.as_bytes(), &key).is_err(), "another file under the signature");
        assert!(signed(body, signature.as_bytes(), KEY).is_err(), "another's key");
        assert!(signed(body, b"", &key).is_err(), "no signature");
    }
}
