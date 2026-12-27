//! What a release left on a machine is read by every one after it. `released/<version>/` is the folder of settings as
//! that release wrote it, for each release from 0.4.2 on that wrote something in another way than the one before; the
//! tokens in it are made up. A folder there is never edited: a machine has what it has.

use std::path::{Path, PathBuf};

use harbor_sdk::secret::Kept;
use harbor_sdk::settings::{Settings, VERSION};
use pretty_assertions::assert_eq;

fn releases() -> Vec<PathBuf> {
    let all = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/released");
    let all: Vec<_> = std::fs::read_dir(all).unwrap().map(|e| e.unwrap().path()).collect();
    assert!(all.iter().any(|d| d.ends_with("0.4.2")), "the oldest supported release is among them");
    all
}

/// Its own token's place is said from the folder here, where a machine's file says the whole path.
fn token(release: &Path, kept: &Kept) -> String {
    let Kept::File { path } = kept else { panic!("{kept:?}") };
    Kept::File { path: release.join(path) }.load_for("https://switchboard.example").unwrap().unwrap()
}

#[test]
fn a_runners_settings_from_every_release_are_read_and_kept_through_a_change() {
    for release in releases() {
        let copy = std::env::temp_dir().join(format!(
            "harbor-released-{}-{}",
            std::process::id(),
            release.file_name().unwrap().to_string_lossy()
        ));
        std::fs::create_dir_all(&copy).unwrap();
        let file = copy.join("runner.toml");
        std::fs::copy(release.join("runner.toml"), &file).unwrap();
        // As a runner does the first time it runs after an update: it reads the file and writes it anew.
        Settings::change(&file, false, |s| s.set("keep_awake", "off")).unwrap();
        let s = Settings::load(&file).unwrap_or_else(|e| panic!("{}: {e}", release.display()));
        std::fs::remove_dir_all(&copy).unwrap();

        assert_eq!((s.version, s.url.as_str()), (VERSION, "https://switchboard.example"));
        assert_eq!(s.runner.as_deref(), Some("0199f0aa-0000-7000-8000-000000000001"));
        assert_eq!((s.name.as_deref(), s.org.as_deref()), (Some("laptop"), Some("acme")));
        assert_eq!((s.harness.as_str(), s.model.as_deref()), ("opencode", Some("opencode/big-pickle")));
        assert_eq!((s.sandbox, s.tools, s.keep_awake, s.stopped), (true, false, false, true));
        assert_eq!(s.folder.as_deref(), Some(Path::new("/home/ann/Harbor/acme")));
        assert_eq!(s.harness_key.as_deref(), Some("OPENAI_API_KEY"));
        let fox = &s.agents["0199f0aa-0000-7000-8000-0000000000a1"];
        assert_eq!((fox.handle.as_deref(), &*fox.folder), (Some("fox"), Path::new("/home/ann/Harbor/acme/fox")));
        assert_eq!(token(&release, &s.token), "harbor_r_made_up");
    }
}

#[test]
fn who_harbor_login_signed_in_is_read_from_every_release() {
    for release in releases() {
        let who = harbor_sdk::read_saved(&release.join("person.json"));
        let said = ["url", "org", "person", "token_id"].map(|key| who[key].as_str().unwrap_or_default());
        assert_eq!(
            said,
            ["https://switchboard.example", "acme", "ann", "0199f0aa-0000-7000-8000-0000000000b1"],
            "{}",
            release.display()
        );
        assert_eq!(token(&release, &serde_json::from_value(who["token"].clone()).unwrap()), "harbor_p_made_up");
    }
}
