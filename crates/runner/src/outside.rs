//! How an agent reads something outside its folder, which its sandbox keeps from it: it asks with a tool that Harbor gives
//! every harness, the computer's owner says yes or no, and on a yes it is given a copy. Nothing in the sandbox is opened
//! for that, so it holds for as long as it runs, and what a person has is never what the agent works on.
//!
//! The tool comes over MCP, which every harness takes. Its server is this runner: what the harness starts
//! (`runner outside <port>`) only passes lines on, as it runs in the sandbox too.

use crate::sandbox::Own;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;

/// Says on its environment what lets a harness's own server in, and no other program of this computer.
const WORD: &str = "HARBOR_OUTSIDE";

/// How long one call of the tool waits. Harnesses give up on one after a minute or so, and people take longer: the agent
/// is told to call again, and goes on waiting for the same answer.
const ONE_CALL: Duration = Duration::from_secs(45);

/// Something an agent wants to read, and where the answer goes.
pub struct Wanted {
    pub path: PathBuf,
    pub folder: bool,
    pub said: oneshot::Sender<bool>,
}

/// What one agent's harness is given. Closed when this is dropped.
pub struct Outside {
    /// The server, as ACP's `session/new` takes it.
    pub server: Value,
    pub wanted: mpsc::UnboundedReceiver<Wanted>,
    _open: JoinSet<()>,
    _copies: Copies,
}

/// What an agent may be given, and where.
pub struct Reach {
    /// Where the copies go: beside its folder and not in it, so that no link it makes there leads them elsewhere.
    pub to: PathBuf,
    /// What its sandbox lets it read already.
    reads: Vec<PathBuf>,
    /// What nobody can let it read (`sandbox::never`).
    never: Vec<PathBuf>,
}

/// What an agent is told of this when its session begins.
pub fn told(folder: &Path) -> String {
    format!(
        "You work in {}, and can read and change what is there. The person's other files are closed to you: to read one, or a folder, call the tool `read_outside` (from `harbor`) with its full path. The person is asked, and on a yes you are given a copy. Do not look for another way to it.\n\n",
        folder.display()
    )
}

impl Outside {
    pub async fn open(reach: Reach) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.context("no port for what an agent reads outside")?;
        let port = listener.local_addr()?.port();
        let word = uuid::Uuid::new_v4().to_string();
        let program = std::env::current_exe()?;
        let server = json!({
            "name": "harbor", "command": program, "args": ["outside", port.to_string()],
            "env": [{"name": WORD, "value": word}],
        });
        let (tx, wanted) = mpsc::unbounded_channel();
        let copies = Copies::of(reach.to.clone());
        let desk = Arc::new(Desk { reach, tx, asked: Mutex::default() });
        let mut open = JoinSet::new();
        open.spawn(async move {
            // Those it lets in end with it.
            let mut inside = JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                inside.spawn(serve(stream, word.clone(), desk.clone()));
            }
        });
        Ok(Self { server, wanted, _open: open, _copies: copies })
    }
}

/// `runner outside <port>`: pass lines on between the harness and the runner.
pub async fn pass_on(port: u16) -> Result<()> {
    let (mut from, mut to) = TcpStream::connect(("127.0.0.1", port)).await?.into_split();
    to.write_all(format!("{}\n", std::env::var(WORD)?).as_bytes()).await?;
    let (mut stdin, mut stdout) = (tokio::io::stdin(), tokio::io::stdout());
    tokio::select! {
        done = tokio::io::copy(&mut stdin, &mut to) => done?,
        done = tokio::io::copy(&mut from, &mut stdout) => done?,
    };
    // A read of stdin under way would keep this program here.
    std::process::exit(0)
}

struct Desk {
    reach: Reach,
    tx: mpsc::UnboundedSender<Wanted>,
    /// What was asked and not heard yet, which every call for the same path waits for.
    asked: Mutex<HashMap<PathBuf, watch::Receiver<Heard>>>,
}

/// Nothing yet, or what the agent is told, which is nothing where its turn ended before anyone answered.
type Heard = Option<Option<String>>;

async fn serve(stream: TcpStream, word: String, desk: Arc<Desk>) {
    let (from, mut to) = stream.into_split();
    let mut lines = BufReader::new(from).lines();
    if !matches!(lines.next_line().await, Ok(Some(said)) if said == word) {
        return;
    }
    let (tx, mut replies) = mpsc::unbounded_channel::<Value>();
    let mut calls = JoinSet::new();
    loop {
        let line = tokio::select! {
            line = lines.next_line() => line,
            Some(reply) = replies.recv() => {
                if to.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                    return;
                }
                continue;
            }
        };
        let Ok(Some(line)) = line else { return };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        // A notice wants no reply.
        let Some(id) = msg.get("id").cloned() else { continue };
        let (tx, desk) = (tx.clone(), desk.clone());
        // Each on its own: one that waits for a person holds up no other.
        calls.spawn(async move {
            let _ = tx.send(match reply(&desk, &msg).await {
                Some(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                None => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "not offered here"}}),
            });
        });
    }
}

async fn reply(desk: &Arc<Desk>, msg: &Value) -> Option<Value> {
    let params = &msg["params"];
    Some(match msg["method"].as_str()? {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"], "capabilities": {"tools": {}},
            "serverInfo": {"name": "harbor", "version": env!("CARGO_PKG_VERSION")},
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": [{
            "name": "read_outside",
            "description": "Read a file or a folder of the person's that is outside your own folder. The person is asked first. On a yes you are given a copy, and told where it is.",
            "inputSchema": {"type": "object", "required": ["path"], "properties": {
                "path": {"type": "string", "description": "Its full path"},
            }},
        }]}),
        "tools/call" if params["name"] == "read_outside" => {
            let path = params["arguments"]["path"].as_str().unwrap_or_default();
            json!({"content": [{"type": "text", "text": desk.call(path).await}]})
        }
        _ => return None,
    })
}

impl Desk {
    /// One call of the tool, and what the agent is told.
    async fn call(self: &Arc<Self>, path: &str) -> String {
        let path = match self.reach.take(path) {
            Ok(path) => path,
            Err(why) => return why,
        };
        let mut heard = {
            let mut asked = self.asked.lock().unwrap();
            // One whose turn ended before it was answered is asked again.
            let under_way = asked.get(&path).filter(|heard| *heard.borrow() != Some(None)).cloned();
            under_way.unwrap_or_else(|| {
                let (tx, heard) = watch::channel(None);
                let (desk, path) = (self.clone(), path.clone());
                asked.insert(path.clone(), heard.clone());
                tokio::spawn(async move { tx.send(Some(desk.ask(path).await)) });
                heard
            })
        };
        let said = match tokio::time::timeout(ONE_CALL, heard.wait_for(Option::is_some)).await {
            Ok(said) => said.ok().and_then(|said| said.clone()).flatten(),
            Err(_) => {
                return "The person has not answered yet. Call this again with the same path to go on waiting.".into();
            }
        };
        // Said once: to read it again is asked again.
        self.asked.lock().unwrap().remove(&path);
        said.unwrap_or_else(|| "Nobody was asked, as your turn had ended.".into())
    }

    /// Ask, and do what was said. None where the turn ended first.
    async fn ask(&self, path: PathBuf) -> Option<String> {
        let (said, answer) = oneshot::channel();
        let _ = self.tx.send(Wanted { folder: path.is_dir(), path: path.clone(), said });
        Some(if !answer.await.ok()? {
            "No: you may not read that, or nobody who can say so was there to ask. Go on without it, or say what you need it for.".into()
        } else {
            match self.reach.copy(&path).await {
                Ok(copy) => {
                    format!("Yes. A copy is at {}. To change it, copy it into your own folder.", copy.display())
                }
                Err(e) => format!("Yes, but it could not be copied: {e:#}"),
            }
        })
    }
}

/// Delete the copies of a session that is over. What was copied may be locked or not to be written, and is so still, which
/// stops a deletion. One that cannot be deleted stays, and no later session is given it.
fn put_away(copies: &Path) {
    // Neither follows a link.
    for (program, how) in [("/usr/bin/chflags", "nouchg"), ("/bin/chmod", "u+rwx")] {
        if Path::new(program).exists() {
            let _ = std::process::Command::new(program).args(["-R", how]).arg(copies).stderr(Stdio::null()).status();
        }
    }
    if let Err(e) = std::fs::remove_dir_all(copies)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        say!("runner: could not delete {}: {e}", copies.display());
    }
}

/// The copies there are now, of every session.
static KEPT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The copies of one session, deleted when it is over.
struct Copies(PathBuf);

impl Copies {
    fn of(copies: PathBuf) -> Self {
        KEPT.lock().unwrap().push(copies.clone());
        Self(copies)
    }
}

impl Drop for Copies {
    fn drop(&mut self) {
        let copies = self.0.clone();
        std::thread::spawn(move || {
            put_away(&copies);
            KEPT.lock().unwrap().retain(|kept| *kept != copies);
        });
    }
}

/// Delete every copy there is, before the runner ends: it does not wait for the threads above.
pub fn put_all_away() {
    let all = KEPT.lock().unwrap().clone();
    all.iter().for_each(|copies| put_away(copies));
}

/// Whether `path` is `folder` or in it, by what the disk says they are: on a Mac a path may be written in capitals or not.
fn within(path: &Path, folder: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let of = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
        let folder = of(folder);
        folder.is_some() && path.ancestors().any(|p| of(p) == folder)
    }
    #[cfg(not(unix))]
    path.starts_with(folder)
}

impl Reach {
    /// For an agent whose harness is started now with `cmd`, in `folder`. What it was allowed before is taken from it:
    /// a yes is for as long as a session lasts.
    pub fn of(agent: &str, cmd: &[String], folder: &Path, own: Option<&Own>, hidden: &[PathBuf]) -> Result<Self> {
        let all = harbor_sdk::settings::outside_folder(agent)?;
        for old in std::fs::read_dir(&all).into_iter().flatten().flatten() {
            put_away(&old.path());
        }
        let to = all.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&to)?;
        let mut reads = Vec::new();
        let opened = crate::sandbox::Opened::of(cmd, Some(&to), own);
        reads.extend(opened.reads.into_iter().chain(opened.programs).chain([folder.to_owned()]));
        Ok(Self { to, reads, never: crate::sandbox::never(hidden) })
    }

    /// The path asked for as the system knows it, or why it is not asked about.
    fn take(&self, path: &str) -> Result<PathBuf, String> {
        // It is shown to the person as it is.
        if path.chars().any(char::is_control) {
            return Err("That is not a path.".into());
        }
        let home = crate::sandbox::home();
        let path = path.strip_prefix("~/").map_or_else(|| PathBuf::from(path), |rest| home.join(rest));
        if !path.is_absolute() {
            return Err("Give its full path.".into());
        }
        let path = path.canonicalize().map_err(|e| format!("{} cannot be found: {e}", path.display()))?;
        let in_any = |folders: &[PathBuf]| folders.iter().any(|f| within(&path, f));
        let already = Err(format!("You can read {} already, as it is.", path.display()));
        if in_any(&self.reads) {
            return already;
        }
        // Neither one of them, nor a folder with one in it.
        if self.never.iter().any(|n| within(&path, n) || within(n, &path)) {
            return Err(
                "That cannot be read, whoever says so: keys or Harbor's own files are kept there, or in a folder in it. Ask for the one file or folder that you need.".into(),
            );
        }
        if !in_any(&crate::sandbox::closed()) {
            return already;
        }
        Ok(path)
    }

    /// Copy what was allowed to where the agent reads it.
    async fn copy(&self, path: &Path) -> Result<PathBuf> {
        // What it was called when the person was asked is still that, and no link to something else.
        anyhow::ensure!(path.canonicalize()? == path, "it has changed since it was asked for");
        // Each in a folder of its own, so that nothing that came with another one is written through.
        let at = self.to.join(uuid::Uuid::new_v4().to_string());
        tokio::fs::create_dir_all(&at).await?;
        let to = at.join(path.file_name().context("it has no name")?);
        // `cp` makes a copy that takes no room until one of the two changes, where the disk can. Links are copied as links.
        let quick = if cfg!(target_os = "macos") { "-c" } else { "--reflink=auto" };
        let mut cp = tokio::process::Command::new("/bin/cp");
        cp.args([quick, "-RP"]).arg(path).arg(&to);
        cp.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        // Stopped with the runner, which deletes what there is of the copy then.
        crate::procs::own_group(&mut cp);
        let cp = cp.spawn()?;
        let _group = crate::procs::Group::of(&cp);
        let out = cp.wait_with_output().await?;
        anyhow::ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim());
        Ok(to)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn reach(dir: &Path) -> Reach {
        let home = crate::sandbox::home();
        Reach { to: dir.join("outside"), reads: vec![home.join(".claude")], never: vec![home.join(".aws")] }
    }

    #[test]
    fn what_holds_keys_and_what_is_read_already_is_not_asked_about() {
        let (reach, home) = (reach(Path::new("/nowhere")), crate::sandbox::home());
        let why = |path: &Path| reach.take(path.to_str().unwrap()).unwrap_err();
        assert!(why(&home).contains("keys"), "a folder with one in it");
        assert!(why(Path::new("/etc/hosts")).contains("already"));
        assert!(why(Path::new("notes.txt")).contains("full path"));
        assert!(why(&home.join("no such\nfile")).contains("not a path"));
        assert!(why(&home.join("no-such-file-of-mine")).contains("cannot be found"));
    }

    #[tokio::test]
    async fn each_copy_is_its_own_and_follows_no_link_and_all_are_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("harbor-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("notes/shut")).unwrap();
        let notes = dir.join("notes").canonicalize().unwrap();
        std::fs::write(notes.join("a.txt"), "one").unwrap();
        std::fs::write(notes.join("shut/b.txt"), "shut").unwrap();
        std::fs::set_permissions(notes.join("shut"), std::fs::Permissions::from_mode(0o555)).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", notes.join("link")).unwrap();
        let reach = reach(&dir);
        let first = reach.copy(&notes).await.unwrap();
        std::fs::write(notes.join("a.txt"), "two").unwrap();
        let second = reach.copy(&notes).await.unwrap();
        let read = |copy: &Path| std::fs::read_to_string(copy.join("a.txt")).unwrap();
        assert_eq!((read(&first), read(&second)), ("one".into(), "two".into()));
        assert!(first.join("link").is_symlink());
        put_away(&reach.to);
        assert!(!reach.to.exists(), "also what was not to be written");
        // Something else is there by the time it is allowed.
        put_away(&notes);
        std::os::unix::fs::symlink("/etc", &notes).unwrap();
        assert!(reach.copy(&notes).await.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn calls_for_one_path_wait_for_one_question() {
        let dir = std::env::temp_dir().join(format!("harbor-once-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, mut wanted) = mpsc::unbounded_channel();
        // One of the person's own, which is closed: this program's source.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml").canonicalize().unwrap();
        let desk = Arc::new(Desk { reach: reach(&dir), tx, asked: Mutex::default() });
        let answer = async {
            let it = wanted.recv().await.unwrap();
            tokio::task::yield_now().await;
            assert!(wanted.try_recv().is_err() && !it.folder);
            it.said.send(false).unwrap();
        };
        let path = path.to_str().unwrap();
        let (one, two, ()) = tokio::join!(desk.call(path), desk.call(path), answer);
        assert!(one.starts_with("No: ") && one == two, "{one} {two}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
