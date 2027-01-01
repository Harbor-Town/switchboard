//! The variables of a person's login shell, for what was started without one: an app opened from the Dock, or a runner
//! that this computer starts by itself.

use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

/// How long the shell has. Some people's take seconds to start.
const PATIENCE: Duration = Duration::from_secs(8);

/// The variables a login shell would give a program, read by starting one. What the system starts has almost none of
/// them, and `PATH` least of all, so it would not find `claude`, `node` or `git`. None if there is no shell to ask, or
/// it did not answer in time.
pub async fn env() -> Option<Vec<(String, String)>> {
    if !cfg!(unix) {
        return None;
    }
    asked(&std::env::var("SHELL").ok().filter(|s| !s.is_empty())?).await
}

async fn asked(shell: &str) -> Option<Vec<(String, String)>> {
    // Between two marks, since a shell's start-up files may print whatever they like around it.
    let mark = "__HARBOR_ENV__";
    let script = format!("printf '%s' {mark}; env -0; printf '%s' {mark}");
    let mut ask = Command::new(shell);
    // Interactive as well as login: most people set their PATH where an interactive shell reads it.
    ask.args(["-l", "-i", "-c", &script])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(PATIENCE, ask.output()).await.ok()?.ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let inside = text.split(mark).nth(1)?;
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
    async fn what_a_shell_prints_as_it_starts_is_not_taken_for_its_variables() {
        let file = std::env::temp_dir().join(format!("harbor-shell-{}", std::process::id()));
        std::fs::write(&file, "#!/bin/sh\necho A=greeting\nexport OF_THE_SHELL='two\nlines'\nexec /bin/sh -c \"$4\"\n")
            .unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
        let env = asked(file.to_str().unwrap()).await.unwrap();
        std::fs::remove_file(&file).unwrap();
        let of = |name: &str| env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        assert_eq!((of("A"), of("OF_THE_SHELL")), (None, Some("two\nlines")));
        assert_eq!(asked("/no/such/shell").await, None);
    }
}
