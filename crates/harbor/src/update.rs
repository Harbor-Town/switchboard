//! `harbor update`: what is Harbor's on this machine, brought to the newest release, or to one that is named. A
//! switchboard, a runner on a server and a person's own computer are all brought up to date this one way: by the
//! installer of the release they are to become, run again. An installer keeps every setting, sign-in and token, and
//! changes nothing where all is as it leaves it, so this holds no steps of its own but to choose and to start it.
//!
//! The switchboard goes before a runner on the same machine: a switchboard answers the runners of the releases before
//! it, and a runner is not promised an older switchboard.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use harbor_sdk::shown;
use serde_json::Value;

use crate::person::{take, take_flag};
use crate::{CONTAINER, RUNNER, SWITCHBOARD, folder, setup};

const USAGE: &str = "\
harbor update [--check] [--to <version>] [--image <image>]
  bring what is Harbor's on this machine to the newest release: a switchboard, a runner, or your own computer's.
  Settings, sign-ins and agents stay. The turns a runner is in the middle of are ended
  --check         say what is here and what is newest, and change nothing
  --to <version>  this release, or on Linux and Windows a candidate for one (0.4.3-rc.1), in place of the newest. Never
                  one older than what is here: an older Harbor is not promised to read what a newer one wrote
  --image <image> the switchboard's image, for one that runs from a registry of your own: put the release's there first";

/// The switchboard's image, unless its installer was given another.
const IMAGE: &str = "ghcr.io/harbor-town/switchboard";
const DOWNLOADS: &str = "https://dl.harbor.town/harbor";
/// Where a candidate's files are, until it is released.
const CANDIDATES: &str = "https://github.com/Harbor-Town/switchboard/releases/download";

/// What of Harbor's a machine can have, each with an installer of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Switchboard,
    Server,
    Computer,
}

impl Part {
    fn name(self) -> &'static str {
        match self {
            Part::Switchboard => "the switchboard",
            Part::Server => "the runner",
            Part::Computer => "harbor and the runner",
        }
    }

    /// Its installer among a release's files.
    fn installer(self, version: &str) -> String {
        match self {
            Part::Switchboard => format!("harbor-install-switchboard-{version}-linux.sh"),
            Part::Server if cfg!(windows) => format!("harbor-install-{version}-windows.ps1"),
            Part::Server => format!("harbor-install-{version}-linux.sh"),
            Part::Computer if cfg!(target_os = "macos") => format!("harbor-install-computer-{version}-macos.sh"),
            Part::Computer => format!("harbor-install-computer-{version}-linux.sh"),
        }
    }

    /// Its installer changes what only root may.
    fn as_root(self) -> bool {
        self != Part::Computer
    }

    /// What it has now, or nothing if it does not say.
    fn version(self) -> Option<String> {
        let mut command = match self {
            Part::Switchboard => {
                // Its image says, whether it runs or not. One named another way is asked itself.
                if let Some((_, tag)) = image()?.rsplit_once(':')
                    && number(tag).is_some()
                {
                    return Some(tag.to_owned());
                }
                let mut docker = root("docker");
                docker.args(["exec", CONTAINER, "switchboard", "--version"]);
                docker
            }
            Part::Server => {
                let mut runner = Command::new(server());
                runner.arg("--version");
                runner
            }
            // Written down by its installer. The runner's own is another on a Mac, where it comes with the app's release.
            Part::Computer => {
                let said = std::fs::read_to_string(place()?.join("version")).ok()?;
                return Some(said.trim().to_owned()).filter(|v| number(v).is_some());
            }
        };
        let out = command.stdin(Stdio::inherit()).stderr(Stdio::null()).output().ok().filter(|o| o.status.success())?;
        // "runner 0.4.2 (protocol 1)"
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        said.split_whitespace().nth(1).filter(|v| number(v).is_some()).map(str::to_owned)
    }
}

/// The runner a server's installer puts there.
fn server() -> PathBuf {
    folder("HARBOR_RUNNER_DIR", RUNNER).join(format!("runner{}", std::env::consts::EXE_SUFFIX))
}

/// The image the switchboard's container was made from, if there is one.
fn image() -> Option<String> {
    let mut docker = root("docker");
    docker.args(["inspect", "--type", "container", "--format", "{{.Config.Image}}", CONTAINER]);
    let out = docker.stdin(Stdio::inherit()).stderr(Stdio::null()).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned()).filter(|i| !i.is_empty())
}

/// Where the installer for a person's own computer puts what it installs.
fn place() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join(".local/share/harbor"))
}

fn am_root() -> bool {
    Command::new("id").arg("-u").output().is_ok_and(|o| o.stdout.trim_ascii() == b"0")
}

/// A command run as root: as it is by root, else with sudo, which asks for a password at the terminal.
fn root(program: &str) -> Command {
    if am_root() {
        return Command::new(program);
    }
    let mut sudo = Command::new("sudo");
    sudo.arg(program);
    sudo
}

/// What is here, in the order it is brought up to date.
fn parts() -> Vec<Part> {
    let mut parts = Vec::new();
    if folder("HARBOR_SWITCHBOARD_DIR", SWITCHBOARD).is_dir() {
        parts.push(Part::Switchboard);
    }
    if server().is_file() {
        parts.push(Part::Server);
    }
    if place().is_some_and(|p| p.join("bin/runner").is_file()) {
        parts.push(Part::Computer);
    }
    parts
}

/// A version's three numbers. A candidate counts as its version.
fn number(version: &str) -> Option<[u32; 3]> {
    let (bare, candidate) = version.split_once('-').unwrap_or((version, ""));
    let rc = candidate.strip_prefix("rc.").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if !candidate.is_empty() && !rc || version.ends_with('-') {
        return None;
    }
    let parts: Vec<u32> = bare
        .split('.')
        .map(|p| p.bytes().all(|b| b.is_ascii_digit()).then(|| p.parse().ok()).flatten())
        .collect::<Option<_>>()?;
    parts.try_into().ok()
}

/// Whether `to` comes before what a part has. A candidate comes before its release and after the candidates before it, as
/// far as a part says which it is: a switchboard's image does, and a runner says only the version it is a candidate for.
fn older(part: Part, to: &str, has: &str) -> bool {
    let candidate = |v: &str| v.rsplit_once("-rc.").map_or(u32::MAX, |(_, n)| n.parse().unwrap_or(u32::MAX));
    match part {
        Part::Switchboard => (number(to), candidate(to)) < (number(has), candidate(has)),
        _ => number(to) < number(has),
    }
}

/// The folder a version's files are in: a candidate's are with its code until it is released. A test names its own in
/// `HARBOR_DOWNLOADS`.
fn files(version: &str) -> String {
    match std::env::var("HARBOR_DOWNLOADS") {
        Ok(its) if !its.is_empty() => format!("{its}/{version}"),
        _ if version.contains('-') => format!("{CANDIDATES}/v{version}"),
        _ => format!("{DOWNLOADS}/{version}"),
    }
}

/// The newest release, as the site offers it: the app's on a Mac, whose programs are signed with it.
async fn newest() -> Result<String> {
    let site = std::env::var("HARBOR_SITE").unwrap_or_else(|_| crate::seat::SITE.into());
    let url = format!("{site}/install/latest");
    let said = async { harbor_sdk::tls::client().get(&url).send().await?.error_for_status()?.json::<Value>().await };
    let said = said.await.with_context(|| format!("could not ask {site} for the newest release"))?;
    let version = said[if cfg!(target_os = "macos") { "app" } else { "switchboard" }].as_str().unwrap_or_default();
    number(version).with_context(|| format!("{site} did not say what the newest release is"))?;
    Ok(version.to_owned())
}

pub async fn update(mut args: Vec<String>) -> Result<()> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    // The program the installer has just put here, asked by the one from before it: see `run`.
    if take_flag(&mut args, "--started") {
        return setup::start_again(crate::runner()).await;
    }
    let check = take_flag(&mut args, "--check");
    let named = args.iter().any(|a| a == "--to");
    let to = take(&mut args, "--to").map(|v| v.trim_start_matches('v').to_owned());
    let image_named = args.iter().any(|a| a == "--image");
    let to_image = take(&mut args, "--image");
    if image_named && to_image.as_deref().is_none_or(|i| i.is_empty() || i.starts_with('-')) {
        bail!("{USAGE}");
    }
    if !args.is_empty() || named && to.as_deref().and_then(number).is_none() {
        bail!("{USAGE}");
    }
    let parts = parts();
    if parts.is_empty() {
        bail!(
            "nothing here was put here by Harbor's installers, so there is nothing for this to update. What comes with the Harbor app is updated with it, and an image by its tag"
        );
    }
    if parts.contains(&Part::Computer) && am_root() {
        bail!("run this as yourself, not as root: it asks for root where it needs it");
    }
    if cfg!(target_os = "macos") && to.as_ref().is_some_and(|to| to.contains('-')) {
        bail!("a candidate's files for a Mac are not public, so --to takes a release here");
    }
    let to = match to {
        Some(to) => to,
        None => newest().await?,
    };
    let mut go = Vec::new();
    for part in parts {
        let has = part.version();
        println!("{:<22} {}", part.name(), has.as_deref().map_or("does not say its version".into(), shown));
        // One that does not say is broken, and its installer puts it right. But a switchboard could be a later one, whose
        // database this one cannot go back to.
        if has.is_none() && part == Part::Switchboard && !check {
            bail!(
                "the switchboard here does not say which version it is, so it is not known whether {to} is newer. Start it (docker compose -p harbor-switchboard up -d), or see why it does not start in its logs"
            );
        }
        if has.as_deref().is_none_or(|has| !older(part, &to, has)) {
            go.push(part);
        } else if named && !check {
            bail!(
                "{} is newer than {to} here, and an older one is not promised to read what it wrote. To go back, restore a backup from before",
                part.name()
            );
        }
    }
    println!("{:<22} {to}", if named { "asked for" } else { "newest" });
    if check {
        return Ok(());
    }
    if go.is_empty() {
        println!("What is here is newer, and is left as it is");
    }
    if go.contains(&Part::Switchboard)
        && to_image.is_none()
        && let Some(own) = image().filter(|i| i != IMAGE && !i.starts_with(&format!("{IMAGE}:")))
    {
        bail!(
            "this switchboard runs {}, an image of your own. Put the release's there ({IMAGE}:{to}), and say it with --image",
            shown(&own)
        );
    }
    for part in go {
        run(part, &to, to_image.as_deref()).await?;
    }
    Ok(())
}

/// Download a part's installer and run it, with nothing it was not told before.
async fn run(part: Part, to: &str, image: Option<&str>) -> Result<()> {
    let bare = to.split('-').next().unwrap_or(to);
    let from = files(to);
    let url = format!("{from}/{}", part.installer(bare));
    println!("\n== {}: {url}", part.name());
    let text = async { harbor_sdk::tls::client().get(&url).send().await?.error_for_status()?.bytes().await };
    let text = text.await.with_context(|| format!("could not download {url}"))?;
    let dir = tempfile::tempdir()?;
    let file = dir.path().join(if cfg!(windows) { "install.ps1" } else { "install.sh" });
    std::fs::write(&file, &text)?;
    let mut command = if cfg!(windows) {
        let mut powershell = Command::new("powershell");
        // This program is one of those it replaces, and is not to be ended for it.
        powershell.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]);
        powershell.env("HARBOR_UPDATING", std::process::id().to_string());
        powershell
    } else if part.as_root() {
        root("sh")
    } else {
        Command::new("sh")
    };
    command.args(arguments(part, &file, to, &from, image));
    let ended = command.status().with_context(|| format!("could not start the installer of {}", part.name()))?;
    if !ended.success() {
        bail!(
            "the installer of {} stopped before its end, and says why above. Run again, this goes on from there",
            part.name()
        );
    }
    let place = place().filter(|_| part == Part::Computer);
    // The installer leaves this where it put another program in the place of one that may be running. Where it did not,
    // the runner is left alone, with the turns it is in the middle of.
    if let Some(place) = place.filter(|p| p.join("restart").exists()) {
        // The new program starts its own runner: how that is kept running may be another way than this one's.
        let harbor = place.join("bin/harbor");
        let started = Command::new(&harbor).args(["update", "--started"]).status().context("could not start harbor")?;
        if !started.success() {
            bail!("the new version is in place, and its runner did not start: it says why above");
        }
    }
    Ok(())
}

/// What a part's installer is run with. A candidate's own files are not where a release's are, but for the
/// switchboard's image, which its installer finds by itself. A person's computer is set up already, so only its
/// programs are replaced.
fn arguments(part: Part, file: &Path, to: &str, from: &str, image: Option<&str>) -> Vec<String> {
    let mut args = vec![file.to_string_lossy().into_owned()];
    if part != Part::Switchboard && to.contains('-') {
        args.extend([if cfg!(windows) { "-From" } else { "--from" }.to_owned(), from.to_owned()]);
    }
    if let Some(image) = image.filter(|_| part == Part::Switchboard) {
        args.extend(["--image".to_owned(), image.to_owned()]);
    }
    if part == Part::Computer {
        args.push("--no-setup".to_owned());
    }
    args
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("0.4.2", Some([0, 4, 2]))]
    #[case("0.10.0-rc.12", Some([0, 10, 0]))]
    #[case("0.4", None)]
    #[case("0.4.2.1", None)]
    #[case("0.4.2-", None)]
    #[case("0.4.2-rc.", None)]
    #[case("0.4.2-rc.1/../..", None)]
    #[case("0.4.+2", None)]
    #[case("../0.4.2", None)]
    #[case("", None)]
    fn a_version_is_three_numbers_or_a_candidate_for_them(#[case] said: &str, #[case] is: Option<[u32; 3]>) {
        assert_eq!(number(said), is);
    }

    #[rstest]
    #[case(Part::Switchboard, "0.4.3-rc.1", "0.4.3-rc.2", true)]
    #[case(Part::Switchboard, "0.4.3-rc.2", "0.4.3-rc.2", false)]
    #[case(Part::Switchboard, "0.4.3-rc.10", "0.4.3-rc.9", false)]
    #[case(Part::Switchboard, "0.4.3-rc.2", "0.4.3", true)]
    #[case(Part::Switchboard, "0.4.3", "0.4.3-rc.2", false)]
    #[case(Part::Server, "0.4.3-rc.1", "0.4.3", false)]
    #[case(Part::Server, "0.4.2", "0.4.3", true)]
    #[case(Part::Computer, "0.10.0", "0.9.0", false)]
    fn a_candidate_comes_before_its_release(
        #[case] part: Part,
        #[case] to: &str,
        #[case] has: &str,
        #[case] is_older: bool,
    ) {
        assert_eq!(older(part, to, has), is_older);
    }

    #[test]
    #[cfg(unix)]
    fn an_installer_is_told_where_a_candidates_files_are_and_nothing_else() {
        let given = |part, to: &str| arguments(part, Path::new("/i"), to, &files(to), Some("own:1")).join(" ");
        let candidate = "https://github.com/Harbor-Town/switchboard/releases/download/v0.4.3-rc.1";
        assert_eq!(given(Part::Switchboard, "0.4.3"), "/i --image own:1");
        assert_eq!(given(Part::Switchboard, "0.4.3-rc.1"), "/i --image own:1");
        assert_eq!(given(Part::Server, "0.4.3"), "/i");
        assert_eq!(given(Part::Server, "0.4.3-rc.1"), format!("/i --from {candidate}"));
        assert_eq!(given(Part::Computer, "0.4.3"), "/i --no-setup");
        assert_eq!(given(Part::Computer, "0.4.3-rc.1"), format!("/i --from {candidate} --no-setup"));
    }
}
