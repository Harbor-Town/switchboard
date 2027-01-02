//! The processes around a runner. Each harness is started in a process group of its own, so that it and everything
//! it started (a shell, a build, a server left running) can be stopped together: when its session ends, and when the
//! runner does. The runner ends when it is signalled, and when whoever started it goes away. Only one copy runs for
//! a runner at a time, and the machine is kept awake while a task is being worked.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(unix)]
use std::time::Duration;

use anyhow::{Context, Result, bail};
use harbor_sdk::settings::StayAwake;

/// How long a group has to end after it is asked to, before it is killed.
#[cfg(unix)]
const GRACE: Duration = Duration::from_secs(2);

/// The groups of the harnesses running now.
static GROUPS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// The groups being stopped now, each by a thread of its own.
static STOPPING: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

/// The runner is ending: nothing more is begun.
static ENDING: AtomicBool = AtomicBool::new(false);

/// Say that the runner is ending, before what runs is stopped.
pub fn end() {
    ENDING.store(true, Ordering::SeqCst);
}

pub fn ending() -> bool {
    ENDING.load(Ordering::SeqCst)
}

/// Start this command in a process group of its own.
pub fn own_group(cmd: &mut tokio::process::Command) {
    #[cfg(unix)]
    cmd.process_group(0);
    // Without groups, the harness itself is at least killed when it is dropped.
    #[cfg(not(unix))]
    cmd.kill_on_drop(true);
}

/// A harness's process group. Dropped, the whole group is stopped.
pub struct Group(i32);

impl Group {
    /// The group of a child started with `own_group`: it leads the group, so its pid names it.
    pub fn of(child: &tokio::process::Child) -> Self {
        let id = child.id().map_or(0, |pid| pid as i32);
        if id > 0 {
            GROUPS.lock().unwrap().push(id);
        }
        let group = Self(id);
        // Begun as the runner was ending: `stop_all` may have been by already.
        #[cfg(unix)]
        if id > 0 && ending() {
            unsafe { libc::killpg(id, libc::SIGKILL) };
        }
        group
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        let id = self.0;
        let mut groups = GROUPS.lock().unwrap();
        // Not there: `stop_all` took it and is stopping it.
        let Some(at) = groups.iter().position(|g| *g == id) else { return };
        groups.remove(at);
        drop(groups);
        let mut stopping = STOPPING.lock().unwrap();
        stopping.retain(|s| !s.is_finished());
        stopping.push(std::thread::spawn(move || stop(&[id])));
    }
}

/// Stop every harness and what it started. Returns when they are gone, those that were already being stopped
/// too: the runner ends after this, and would take the threads stopping them with it.
pub fn stop_all() {
    let groups = std::mem::take(&mut *GROUPS.lock().unwrap());
    stop(&groups);
    let stopping = std::mem::take(&mut *STOPPING.lock().unwrap());
    for s in stopping {
        let _ = s.join();
    }
}

/// Ask these groups to end, wait for them up to `GRACE`, and kill what is left.
#[cfg(unix)]
fn stop(groups: &[i32]) {
    let signal = |sig| groups.iter().for_each(|g| _ = unsafe { libc::killpg(*g, sig) });
    // A group is gone when no process is left in it. Its leader is this process's child, and counts until it is
    // waited for, so it is waited for here as well as wherever else.
    let gone = |g: &i32| unsafe {
        libc::waitpid(*g, std::ptr::null_mut(), libc::WNOHANG);
        libc::killpg(*g, 0) != 0
    };
    signal(libc::SIGTERM);
    let until = std::time::Instant::now() + GRACE;
    while !groups.iter().all(gone) {
        if std::time::Instant::now() > until {
            signal(libc::SIGKILL);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(not(unix))]
fn stop(_: &[i32]) {}

/// Finishes when the runner should end, with why: it was signalled, or `parent_pipe` is set and whoever holds the
/// other end of its standard input closed it or went away.
pub async fn quit(parent_pipe: bool) -> &'static str {
    let (gone, parent) = tokio::sync::oneshot::channel();
    if parent_pipe {
        std::thread::spawn(move || {
            // Nothing is ever sent down the pipe. Reading it ends when the other end closes.
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            let _ = gone.send(());
        });
    } else {
        std::mem::forget(gone);
    }
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (mut term, mut int, mut hup) = (
            signal(SignalKind::terminate()).unwrap(),
            signal(SignalKind::interrupt()).unwrap(),
            signal(SignalKind::hangup()).unwrap(),
        );
        tokio::select! {
            _ = term.recv() => "it was asked to stop",
            _ = int.recv() => "it was interrupted",
            _ = hup.recv() => "its terminal closed",
            _ = parent => "the program that started it went away",
        }
    }
    #[cfg(not(unix))]
    tokio::select! {
        _ = tokio::signal::ctrl_c() => "it was interrupted",
        _ = parent => "the program that started it went away",
    }
}

/// Take the lock that says this machine's copy of runner `id` is running. It is held until the returned file is
/// dropped, which the end of the process does however it ends. A second copy would answer every task twice.
pub fn only_copy(id: &str) -> Result<std::fs::File> {
    let dir = harbor_sdk::settings::dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("could not make {}", dir.display()))?;
    let path = dir.join(format!("runner-{id}.lock"));
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("could not open {}", path.display()))?;
    if file.try_lock().is_err() {
        bail!("this runner is already running on this machine (it holds {}); stop that one first", path.display());
    }
    Ok(file)
}

/// What keeps a Mac from sleeping until it is killed or this runner has ended: on its battery too (`-i`), or only on
/// mains power (`-s`).
fn caffeinate(how: &str) -> Option<std::process::Child> {
    std::process::Command::new("/usr/bin/caffeinate")
        .args([how, "-w", &std::process::id().to_string()])
        .stdin(std::process::Stdio::null())
        .spawn()
        .ok()
}

/// Keeps the machine awake as the settings say, whether or not a turn is running. On a Mac; elsewhere nothing is done.
#[derive(Default)]
pub struct Stay {
    how: StayAwake,
    by: Option<std::process::Child>,
    /// That it could not be started was said.
    said: bool,
}

impl Stay {
    /// What the settings say now. Called again and again, as what keeps it awake can end, and is then started anew.
    pub fn now(&mut self, how: StayAwake) {
        if how != self.how {
            self.end();
            (self.how, self.said) = (how, false);
        }
        let option = match how {
            StayAwake::Off => return,
            StayAwake::Plugged => "-s",
            StayAwake::Always => "-i",
        };
        if !cfg!(target_os = "macos") || self.by.as_mut().is_some_and(|by| matches!(by.try_wait(), Ok(None))) {
            return;
        }
        self.by = caffeinate(option);
        if self.by.is_none() && !std::mem::replace(&mut self.said, true) {
            say!("runner: this Mac could not be kept awake; it is tried again");
        }
    }

    fn end(&mut self) {
        if let Some(mut child) = self.by.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Stay {
    fn drop(&mut self) {
        self.end();
    }
}

/// How many turns are running, and what keeps the machine awake for them.
static AWAKE: Mutex<(usize, Option<std::process::Child>)> = Mutex::new((0, None));

/// While one of these is held the machine does not go to sleep on its own. On a Mac this is `caffeinate`, which is
/// told to end with the runner; elsewhere nothing is done.
pub struct Awake;

pub fn awake() -> Awake {
    let mut awake = AWAKE.lock().unwrap();
    awake.0 += 1;
    if awake.0 == 1 && cfg!(target_os = "macos") {
        awake.1 = caffeinate("-i");
    }
    Awake
}

impl Drop for Awake {
    fn drop(&mut self) {
        let mut awake = AWAKE.lock().unwrap();
        awake.0 -= 1;
        if awake.0 == 0
            && let Some(mut child) = awake.1.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
