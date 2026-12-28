//! `harbor` as a machine has it: which program a line reaches, on a machine with a runner, a switchboard, both or
//! neither. The runner and Docker here are stand-ins that say what they were given.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use harbor_sdk::commands::{COMMANDS, Owner};
use pretty_assertions::assert_eq;
use rstest::rstest;

struct Machine(tempfile::TempDir);

impl Machine {
    fn with(runner: bool, switchboard: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path();
        std::fs::create_dir(at.join("bin")).unwrap();
        // As the installers leave it: a link on the path to the program, in a folder of its own.
        std::fs::create_dir(at.join("opt")).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_harbor"), at.join("opt/harbor")).unwrap();
        std::os::unix::fs::symlink(at.join("opt/harbor"), at.join("bin/harbor")).unwrap();
        if runner {
            std::fs::create_dir(at.join("runner")).unwrap();
            stand_in(&at.join("runner/runner"), "runner");
        }
        // Somebody else's program of that name, which is never the one meant.
        stand_in(&at.join("bin/runner"), "somebody else's");
        if switchboard {
            stand_in(&at.join("bin/docker"), "docker");
            std::fs::create_dir(at.join("switchboard")).unwrap();
        }
        Self(dir)
    }

    fn harbor(&self, args: &[&str]) -> Output {
        let at = self.0.path();
        Command::new(at.join("bin/harbor"))
            .args(args)
            .current_dir(at)
            .env("PATH", at.join("bin"))
            // Never the sign-in, or the keychain, of whoever runs the tests.
            .env("HARBOR_HOME", at.join("home"))
            .env("HARBOR_TOKEN_STORE", "file")
            .env_remove("HARBOR_TOKEN")
            .env("HARBOR_SWITCHBOARD_DIR", at.join("switchboard"))
            .env("HARBOR_RUNNER_DIR", at.join("runner"))
            .output()
            .unwrap()
    }
}

/// A program that prints its name and what it was given, one a line, and ends as no other would.
fn stand_in(at: &Path, name: &str) {
    std::fs::write(at, format!("#!/bin/sh\necho \"{name}\"\nfor a in \"$@\"; do echo \"$a\"; done\nexit 7\n")).unwrap();
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn said(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout).lines().map(str::to_owned).collect()
}

#[rstest]
fn each_word_reaches_its_owner_whatever_else_is_installed(
    #[values((true, true), (true, false), (false, true), (false, false))] installed: (bool, bool),
) {
    let (runner, switchboard) = installed;
    let machine = Machine::with(runner, switchboard);
    for (word, owner) in COMMANDS {
        let got = match *word {
            "init" => machine.harbor(&["init", "--url", "http://127.0.0.1:1"]),
            _ => machine.harbor(&[word, "two words", "--flag"]),
        };
        let whole = format!("{word} on {installed:?}: {got:?}");
        match owner {
            Owner::Runner if runner => {
                assert_eq!(
                    (said(&got), got.status.code()),
                    (vec!["runner".into(), "two words".into(), "--flag".into()], Some(7)),
                    "{whole}"
                );
            }
            Owner::Switchboard if switchboard => {
                let want =
                    ["docker", "exec", "harbor-switchboard-switchboard-1", "switchboard", word, "two words", "--flag"];
                assert_eq!((said(&got), got.status.code()), (want.map(str::to_owned).to_vec(), Some(7)), "{whole}");
            }
            // Not installed, or a person's in a folder with no sign-in: this program's own answer, from no other.
            // `init` alone needs no sign-in, and is asked of an address where nothing listens.
            _ => {
                assert_eq!(got.status.code(), Some(1), "{whole}");
                assert!(
                    !said(&got).iter().any(|l| ["runner", "docker", "somebody else's"].contains(&l.as_str())),
                    "{whole}"
                );
            }
        }
    }
}

#[test]
fn what_is_not_installed_is_said() {
    let machine = Machine::with(false, false);
    let why = |args: &[&str]| String::from_utf8_lossy(&machine.harbor(args).stderr).into_owned();
    assert!(why(&["runner", "run"]).contains("there is no runner on this machine"));
    assert!(why(&["admin", "add", "ann@example.com"]).contains("there is none on this machine"));
    assert!(why(&["dance"]).contains("there is no command `dance`"));
}

#[test]
fn help_names_every_command_but_the_hosted_trial() {
    let help = String::from_utf8(Machine::with(false, false).harbor(&[]).stdout).unwrap();
    let words: Vec<&str> = help.split(|c: char| !c.is_ascii_alphanumeric()).collect();
    for (word, _) in COMMANDS {
        // Most who read this have a switchboard of their own. Who can have a trial hears of it on Harbor's site.
        assert_eq!(words.contains(word), *word != "try", "{word}");
    }
}

#[test]
fn asking_a_switchboards_command_for_help_gives_the_switchboards_help() {
    let got = said(&Machine::with(false, true).harbor(&["admin", "add", "--help"]));
    assert_eq!(got.last().map(String::as_str), Some("--help"));
    assert!(!got.contains(&"admin".to_owned()), "{got:?}");
}
