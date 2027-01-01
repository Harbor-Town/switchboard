//! The variables of a person's login shell, for what was started without one: an app opened from the Dock, or a runner
//! that this computer starts by itself.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// Harbor's own secrets, which a shell and all it starts are not given.
const SECRETS: [&str; 3] = ["HARBOR_TOKEN", "HARBOR_RUNNER_TOKEN", "SB_ADMIN_TOKEN"];
/// Printed before the variables and after them, since a shell's start-up files may print whatever they like.
const MARK: &str = "__HARBOR_ENV__";

/// The variables a login shell would give a program, read by starting one. What the system starts has almost none of
/// them, and `PATH` least of all, so it would not find `claude`, `node` or `git`. None if there is no shell to ask, or
/// it did not answer within `patience`: some people's take seconds to start.
pub async fn env(patience: Duration) -> Option<Vec<(String, String)>> {
    if !cfg!(unix) {
        return None;
    }
    asked(&std::env::var("SHELL").ok().filter(|s| !s.is_empty())?, patience).await
}

async fn asked(shell: &str, patience: Duration) -> Option<Vec<(String, String)>> {
    let script = format!("printf '%s' {MARK}; env -0; printf '%s' {MARK}");
    let mut ask = Command::new(shell);
    // Interactive as well as login: most people set their PATH where an interactive shell reads it.
    ask.args(["-l", "-i", "-c", &script])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    for secret in SECRETS {
        ask.env_remove(secret);
    }
    // In a session of its own: an interactive one takes the terminal where there is one, and would end still having it.
    #[cfg(unix)]
    unsafe {
        ask.pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut shell = ask.spawn().ok()?;
    let mut said = shell.stdout.take()?;
    let text = tokio::time::timeout(patience, async {
        // To the second mark and not to the end, which does not come while something the start-up files left running
        // in the background holds the pipe.
        let mut all = Vec::new();
        loop {
            let text = String::from_utf8_lossy(&all);
            if text.matches(MARK).count() >= 2 {
                return Some(text.into_owned());
            }
            if said.read_buf(&mut all).await.ok()? == 0 {
                return None;
            }
        }
    });
    let text = text.await.ok()??;
    let inside = text.split(MARK).nth(1)?;
    let env: Vec<(String, String)> = inside
        .split('\0')
        .filter_map(|pair| pair.split_once('='))
        .filter(|(k, _)| !k.is_empty() && !matches!(*k, "_" | "SHLVL" | "PWD" | "OLDPWD"))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    env.iter().any(|(k, _)| k == "PATH").then_some(env)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[tokio::test]
    async fn what_a_shell_prints_and_leaves_running_as_it_starts_is_not_in_the_way() {
        let patience = Duration::from_secs(5);
        let file = std::env::temp_dir().join(format!("harbor-shell-{}", std::process::id()));
        std::fs::write(
            &file,
            "#!/bin/sh\necho A=greeting\nsleep 9 &\nexport OF_THE_SHELL='two\nlines'\nexec /bin/sh -c \"$4\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
        let env = asked(file.to_str().unwrap(), patience).await.unwrap();
        std::fs::remove_file(&file).unwrap();
        let of = |name: &str| env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        assert_eq!((of("A"), of("OF_THE_SHELL")), (None, Some("two\nlines")));
        assert_eq!(asked("/no/such/shell", patience).await, None);
    }
}
