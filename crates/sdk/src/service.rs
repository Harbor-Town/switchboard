//! What keeps a runner going on this computer with nobody looking after it: a launch agent on a Mac, a user's unit of
//! systemd on Linux. `harbor setup` keeps one, and the Harbor app one for each runner that is to go on when the app is
//! closed. Not on Windows.
//!
//! The file of `harbor setup`'s is what a release left on a machine: a later one starts it, edits it and removes it. So
//! its names stay as they are, and `keeps` goes on telling one written by any supported release.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::secret::write_private;

/// A service that keeps one runner going.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// The runner's id, for one of the app's. None is the one of `harbor setup`.
    runner: Option<String>,
}

/// How a service's runner stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Up,
    /// It is not running. The system starts it again in a while, if it was started at all.
    Down,
    /// It ended for good: the switchboard no longer takes its sign-in.
    Refused,
}

/// What a service starts.
pub struct Starts<'a> {
    pub runner: &'a Path,
    /// Its settings. They are always named, or a `.harbor.json` in the folder it is started in would make it a
    /// developer's runner.
    pub config: &'a Path,
    /// More options of `harbor runner run`.
    pub options: &'a [&'a str],
    /// All the variables it is given. Nothing secret: the file is the owner's alone to read, but it is a file.
    pub env: &'a [(String, String)],
}

fn run(command: &mut Command) -> Result<String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let out = command.stdin(Stdio::null()).output().with_context(|| format!("could not start {name}"))?;
    if !out.status.success() {
        bail!("{name}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from).context("HOME is not set")
}

const MAC: bool = cfg!(target_os = "macos");

/// What a runner has to say goodbye to the switchboard and stop its agents' programs, before macOS ends it itself. It gives
/// 5 seconds unasked, which is too few where the switchboard does not answer.
const STOPS_IN: Duration = Duration::from_secs(15);

/// What the path is between in the service's file.
const PATH_IS: (&str, &str) =
    if MAC { ("<key>PATH</key><string>", "</string>") } else { ("Environment=\"PATH=", "\"\n") };

impl Service {
    /// The one that `harbor setup` keeps.
    pub const fn of_this_computer() -> Self {
        Self { runner: None }
    }

    /// The one of the app's runner with this id.
    pub fn of_runner(id: &str) -> Self {
        Self { runner: Some(id.to_owned()) }
    }

    /// Its name to launchd.
    fn label(&self) -> String {
        self.runner.as_ref().map_or_else(|| "town.harbor.runner".into(), |id| format!("town.harbor.runner.{id}"))
    }

    /// Its name to systemd.
    fn unit(&self) -> String {
        self.runner.as_ref().map_or_else(|| "harbor-runner.service".into(), |id| format!("harbor-runner-{id}.service"))
    }

    /// The file that has this computer start the runner.
    fn file(&self) -> Result<PathBuf> {
        let home = home()?;
        if MAC {
            return Ok(home.join("Library/LaunchAgents").join(format!("{}.plist", self.label())));
        }
        // Where systemd looks, which it settled as they signed in: a variable this shell alone has does not move it.
        let its = run(Command::new("systemctl").args(["--user", "show-environment"])).unwrap_or_default();
        let config = its.lines().find_map(|l| l.strip_prefix("XDG_CONFIG_HOME=")).filter(|p| p.starts_with('/'));
        Ok(config.map_or_else(|| home.join(".config"), PathBuf::from).join("systemd/user").join(self.unit()))
    }

    /// Whether this computer can keep a runner going for a person: a Mac does, and Linux with a systemd of theirs.
    pub fn can_be() -> bool {
        MAC || (cfg!(target_os = "linux")
            && run(Command::new("systemctl").args(["--user", "show-environment"])).is_ok())
    }

    /// Whether this computer has it.
    pub fn is_there(&self) -> bool {
        self.file().is_ok_and(|f| f.is_file())
    }

    /// Whether the service there is starts this runner, and still finds what an agent needs. What else this shell has is
    /// not looked at: another terminal's path is another, and the one the service has is as good.
    pub fn keeps(&self, runner: &Path, config: &Path) -> bool {
        let Ok(text) = self.file().and_then(|f| Ok(std::fs::read_to_string(f)?)) else { return false };
        // Up to where more options would be.
        let starts = if MAC { program_line(runner, config, &[]) } else { exec_line(runner, config, &[]) };
        text.contains(&starts) && std::env::split_paths(&path_in(&text)).any(|dir| dir.join("npx").is_file())
    }

    /// The path it gives the runner.
    pub fn path(&self) -> Result<String> {
        Ok(path_in(&std::fs::read_to_string(self.file()?)?))
    }

    /// Have the runner look for programs in this folder first, and change nothing else of it: it may have been given
    /// variables of a shell that is gone.
    pub fn look_first_in(&self, folder: &Path) -> Result<()> {
        let file = self.file()?;
        match led_by(&std::fs::read_to_string(&file)?, folder) {
            Some(text) => write_private(&file, &text).with_context(|| format!("could not write {}", file.display())),
            None => Ok(()),
        }
    }

    /// Write what has this computer start the runner. It is not started by this, nor again if it is running.
    pub fn write(&self, starts: &Starts) -> Result<()> {
        let (file, text) = (self.file()?, self.text(starts)?);
        if MAC {
            let log = self.log_file()?;
            std::fs::create_dir_all(log.parent().context("the log's folder")?)?;
        } else if run(Command::new("systemctl").args(["--user", "show-environment"])).is_err() {
            bail!(
                "this computer has no systemd for you to start the runner with. Start it yourself with `harbor runner run`, and give --no-service here"
            );
        }
        std::fs::create_dir_all(file.parent().context("the service's folder")?)?;
        write_private(&file, &text).with_context(|| format!("could not write {}", file.display()))
    }

    /// Whether its file is what `write` would write.
    pub fn is(&self, starts: &Starts) -> bool {
        let there = self.file().and_then(|f| Ok(std::fs::read_to_string(f)?));
        matches!((there, self.text(starts)), (Ok(there), Ok(text)) if there == text)
    }

    fn text(&self, starts: &Starts) -> Result<String> {
        if starts.env.iter().any(|(_, v)| v.contains(['\n', '\r'])) {
            bail!("a variable of this shell has a line break in it, which a service cannot be given");
        }
        Ok(if MAC { plist(&self.label(), starts, &self.log_file()?) } else { unit(starts) })
    }

    /// Stop the runner, if this computer keeps it running. It starts again when the person next signs in.
    pub fn stop(&self) -> Result<()> {
        if MAC {
            let job = format!("{}/{}", domain()?, self.label());
            let is_there = || run(Command::new("launchctl").args(["print", &job])).is_ok();
            // It may say that it failed where the runner only takes a while to end, so what counts is that it goes.
            let since = Instant::now();
            while is_there() {
                let said = run(Command::new("launchctl").args(["bootout", &job]));
                if is_there() {
                    if since.elapsed() > STOPS_IN + Duration::from_secs(5) {
                        said?;
                        bail!("macOS would not stop the runner");
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        } else {
            run(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
            run(Command::new("systemctl").args(["--user", "stop", &self.unit()]))?;
        }
        Ok(())
    }

    /// Start it now, and whenever the person signs in to this computer.
    pub fn start(&self) -> Result<()> {
        if MAC {
            let (domain, file) = (domain()?, self.file()?);
            // One that was just taken out is still going for a moment, and is refused until it has gone.
            let since = Instant::now();
            while let Err(e) = run(Command::new("launchctl").arg("bootstrap").arg(&domain).arg(&file)) {
                if since.elapsed() > Duration::from_secs(15) {
                    return Err(e.context("macOS would not start the runner"));
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        } else {
            // Its file may have changed since it was last read.
            run(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
            run(Command::new("systemctl").args(["--user", "enable", "-q", "--now", &self.unit()]))?;
        }
        Ok(())
    }

    /// Have it go on when the person signs out of this computer, as on a server reached by ssh. A Mac has no such thing.
    pub fn linger() -> Result<()> {
        if !MAC {
            run(Command::new("loginctl").arg("enable-linger"))?;
        }
        Ok(())
    }

    /// Stop it, and have this computer start it no more.
    pub fn remove(&self) -> Result<()> {
        let file = self.file()?;
        self.stop()?;
        if !MAC {
            run(Command::new("systemctl").args(["--user", "disable", "-q", &self.unit()]))?;
        }
        std::fs::remove_file(&file).with_context(|| format!("could not remove {}", file.display()))
    }

    /// How the runner stands.
    pub fn standing(&self) -> Standing {
        let said = if MAC {
            domain().and_then(|own| run(Command::new("launchctl").args(["print", &format!("{own}/{}", self.label())])))
        } else {
            run(Command::new("systemctl").args(["--user", "show", "-p", "MainPID,ExecMainStatus", &self.unit()]))
        };
        said.map_or(Standing::Down, |said| standing_in(&said))
    }

    fn log_file(&self) -> Result<PathBuf> {
        let name = self.runner.as_ref().map_or_else(|| "runner.log".into(), |id| format!("runner-{id}.log"));
        Ok(home()?.join("Library/Logs/Harbor").join(name))
    }

    /// Where what it says is to be read, for a person.
    pub fn log_line(&self) -> Result<String> {
        Ok(if MAC { self.log_file()?.display().to_string() } else { format!("journalctl --user -u {}", self.unit()) })
    }

    /// The last of what it said, oldest first.
    pub fn last_lines(&self, most: usize) -> Vec<String> {
        let text = if MAC {
            self.log_file().ok().and_then(|f| tail(&f).ok())
        } else {
            let most = most.to_string();
            run(Command::new("journalctl").args(["--user", "-o", "cat", "-n", &most, "-u", &self.unit()])).ok()
        };
        let text = text.unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(most)..].iter().map(|l| l.chars().take(500).collect()).collect()
    }
}

/// The end of a file that may have grown long.
fn tail(file: &Path) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(file)?;
    let from = file.metadata()?.len().saturating_sub(16 * 1024);
    file.seek(SeekFrom::Start(from))?;
    let mut end = Vec::new();
    file.read_to_end(&mut end)?;
    Ok(String::from_utf8_lossy(&end).into_owned())
}

/// What launchd or systemd says of a service. The process of one that is down is missing or 0. One whose sign-in was
/// refused ended cleanly for launchd (`--refused-is-done`), which nothing else does unasked, and with 77 for systemd.
fn standing_in(said: &str) -> Standing {
    let of = |names: [&str; 2]| {
        let value = |line: &str| line.split_once('=').filter(|(n, _)| names.contains(&n.trim()))?.1.trim().parse().ok();
        said.lines().find_map(value)
    };
    let (process, ended): (Option<i64>, Option<i64>) =
        (of(["pid", "MainPID"]), of(["last exit code", "ExecMainStatus"]));
    let refused = if said.contains("MainPID") { 77 } else { 0 };
    match process {
        Some(1..) => Standing::Up,
        _ if ended == Some(refused) => Standing::Refused,
        _ => Standing::Down,
    }
}

/// The person's own part of launchd.
fn domain() -> Result<String> {
    Ok(format!("gui/{}", run(Command::new("id").arg("-u"))?.trim()))
}

/// The path in the service's file.
fn path_in(text: &str) -> String {
    let path = between(text, PATH_IS.0, PATH_IS.1);
    if MAC {
        return path.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    }
    let (mut plain, mut rest) = (String::new(), path.chars());
    while let Some(c) = rest.next() {
        // Of the two characters `quoted` writes for one, the second says which.
        plain.push(if matches!(c, '\\' | '%') { rest.next().unwrap_or(c) } else { c });
    }
    plain
}

/// The service's file with this folder first on its path, and nothing else of it changed. None where it is already.
fn led_by(text: &str, folder: &Path) -> Option<String> {
    let folder = folder.display().to_string();
    // As `plist` and `unit` write it.
    let folder = if MAC {
        xml(&folder)
    } else {
        let whole = quoted(&folder);
        whole[1..whole.len() - 1].to_owned()
    };
    let led = format!("{}{folder}:", PATH_IS.0);
    (!text.contains(&led)).then(|| text.replacen(PATH_IS.0, &led, 1))
}

fn between<'a>(text: &'a str, before: &str, after: &str) -> &'a str {
    text.split_once(before).and_then(|(_, rest)| rest.split_once(after)).map_or("", |(it, _)| it)
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Inside double quotes systemd reads a backslash, a quote and a percent sign as its own.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%"))
}

/// What launchd starts. It can tell a clean end from another and no more, so the runner is to end cleanly when its
/// sign-in is refused: starting it again changes nothing until it is signed in anew. The options come last, and the
/// list is not closed here.
fn program_line(runner: &Path, config: &Path, options: &[&str]) -> String {
    let [runner, config] = [runner, config].map(|p| xml(&p.to_string_lossy()));
    let options: String = options.iter().map(|o| format!("<string>{}</string>", xml(o))).collect();
    format!(
        "<key>ProgramArguments</key><array><string>{runner}</string><string>run</string><string>--config</string><string>{config}</string><string>--refused-is-done</string>{options}"
    )
}

/// What systemd starts, without the end of the line. In a command a dollar sign is its own too.
fn exec_line(runner: &Path, config: &Path, options: &[&str]) -> String {
    let word = |word: &str| quoted(word).replace('$', "$$");
    let [runner, config] = [runner, config].map(|p| word(&p.to_string_lossy()));
    let options: String = options.iter().map(|o| format!(" {}", word(o))).collect();
    format!("ExecStart={runner} run --config {config}{options}")
}

fn plist(label: &str, it: &Starts, log: &Path) -> String {
    let vars: String =
        it.env.iter().map(|(k, v)| format!("    <key>{}</key><string>{}</string>\n", xml(k), xml(v))).collect();
    let (starts, log) = (program_line(it.runner, it.config, it.options), xml(&log.to_string_lossy()));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  {starts}</array>
  <key>EnvironmentVariables</key><dict>
{vars}  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>30</integer>
  <key>ExitTimeOut</key><integer>{}</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        STOPS_IN.as_secs()
    )
}

fn unit(it: &Starts) -> String {
    let vars: String = it.env.iter().map(|(k, v)| format!("Environment={}\n", quoted(&format!("{k}={v}")))).collect();
    let starts = exec_line(it.runner, it.config, it.options);
    format!(
        "[Unit]\nDescription=Harbor runner\n\n[Service]\n{vars}{starts}\nRestart=always\nRestartSec=5\n# Its sign-in was refused: starting it again changes nothing until it is signed in anew.\nRestartPreventExitStatus=77\n# Without this, one harness out of memory takes the runner and every other agent's turn with it.\nOOMPolicy=continue\n\n[Install]\nWantedBy=default.target\n"
    )
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn env(path: &str) -> Vec<(String, String)> {
        vec![("HTTPS_PROXY".into(), "http://p".into()), ("PATH".into(), path.into())]
    }

    #[test]
    fn a_unit_says_what_it_is_given_whatever_is_in_it() {
        let (runner, config) = (Path::new("/opt/a $b/runner"), Path::new("/c/runner.toml"));
        let env = env(r#"/a b:/c"d:/100%:/e\f"#);
        let text = unit(&Starts { runner, config, options: &[], env: &env });
        assert!(text.contains(r#"Environment="PATH=/a b:/c\"d:/100%%:/e\\f""#), "{text}");
        assert!(text.contains("ExecStart=\"/opt/a $$b/runner\" run --config \"/c/runner.toml\"\n"), "{text}");
        let text = unit(&Starts { runner, config, options: &["--in", "/a b/100%"], env: &env });
        assert!(text.contains("run --config \"/c/runner.toml\" \"--in\" \"/a b/100%%\"\n"), "{text}");
    }

    #[test]
    fn a_launch_agent_is_xml_whatever_is_in_it() {
        let it = Starts {
            runner: Path::new("/x&y/runner"),
            config: Path::new("/c"),
            options: &["--shell-env"],
            env: &env("/a&b:/<c>"),
        };
        let text = plist("town.harbor.runner.r1", &it, Path::new("/log"));
        assert!(text.contains("<key>PATH</key><string>/a&amp;b:/&lt;c&gt;</string>"), "{text}");
        assert!(text.contains("<string>/x&amp;y/runner</string><string>run</string>"), "{text}");
        assert!(text.contains("<string>--refused-is-done</string><string>--shell-env</string></array>"), "{text}");
        assert!(text.contains("<key>Label</key><string>town.harbor.runner.r1</string>"), "{text}");
    }

    #[test]
    fn a_folder_put_first_changes_nothing_else_of_the_service_there_is() {
        let text = |path: &str| {
            let (runner, config) = (Path::new("/h/bin/runner"), Path::new("/c/runner.toml"));
            let (env, options) = (env(path), &[] as &[&str]);
            let it = Starts { runner, config, options, env: &env };
            if MAC { plist("l", &it, Path::new("/log")) } else { unit(&it) }
        };
        let folder = Path::new("/a&b 100%/node/bin");
        let now = led_by(&text("/old/node:/bin"), folder).unwrap();
        assert_eq!(now, text("/a&b 100%/node/bin:/old/node:/bin"));
        assert_eq!(led_by(&now, folder), None);
        assert_eq!(path_in(&now), "/a&b 100%/node/bin:/old/node:/bin");
        let all = "/a \"b\":/c\\d:/<e>&lt;:/100%%";
        assert_eq!(path_in(&text(all)), all);
    }

    /// A release finds again what the ones before it left on a computer.
    #[test]
    fn harbor_setups_service_has_the_names_it_always_had() {
        let ours = Service::of_this_computer();
        assert_eq!((ours.label(), ours.unit()), ("town.harbor.runner".into(), "harbor-runner.service".into()));
        let app = Service::of_runner("r1");
        assert_eq!((app.label(), app.unit()), ("town.harbor.runner.r1".into(), "harbor-runner-r1.service".into()));
    }

    #[test]
    fn a_service_is_up_or_down_or_refused() {
        use Standing::{Down, Refused, Up};
        let mac = |rest: &str| standing_in(&format!("gui/501/town.harbor.runner = {{\n\tstate = x\n{rest}\n}}\n"));
        assert_eq!(mac("\tlast exit code = (never exited)\n\tpid = 4711"), Up);
        assert_eq!([mac("\tlast exit code = 1"), mac("\tlast exit code = 0")], [Down, Refused]);
        let linux = |pid, status| standing_in(&format!("MainPID={pid}\nExecMainStatus={status}\n"));
        assert_eq!([linux(12, 0), linux(0, 0), linux(0, 77)], [Up, Down, Refused]);
    }
}
