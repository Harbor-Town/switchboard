//! Talking to agents from a terminal or a script: `harbor ask`, `harbor chat` and `harbor agents`.
//!
//! What an agent answers goes to standard output and everything about it to standard error, so that `harbor ask` can
//! stand in a pipe: it prints the answer and nothing else, and ends with 0 only when there was one.

use std::io::{IsTerminal, Read, Write};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use harbor_sdk::{Client, Error, Stream, shown};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Error as WsError;

use crate::seat::{client, explained};
use crate::trial::{Note, Notices};

/// A stream says something at least this often, so one silent for longer is gone without having said so.
const SILENCE: Duration = Duration::from_secs(75);

const ASK: &str = "harbor ask [--json] [--no-wait] [--no-input] [--in <group>] <agent> <text...>\n       what is piped in goes with the text, or is the text when there is none";

/// How long what is piped in may keep a question waiting before that is said.
const PIPE: Duration = Duration::from_secs(3);

/// How long a lost stream is tried for before the wait for a reply is given up.
const GONE: Duration = Duration::from_secs(300);

struct Agent {
    id: String,
    handle: String,
    runner: String,
}

async fn agent(api: &Client, handle: &str) -> Result<Agent> {
    let handle = handle.trim_start_matches('@');
    let dir = api.get("/v1/directory").await.map_err(explained)?;
    let agents = || dir["actors"].as_array().into_iter().flatten().filter(|a| a["kind"] == "agent");
    let Some(found) = harbor_sdk::meant(agents(), "handle", handle) else {
        let all: Vec<_> = agents().filter_map(|a| a["handle"].as_str()).map(|h| format!("@{h}")).collect();
        if all.is_empty() {
            bail!("there is no agent @{handle}: your space has no agents yet");
        }
        bail!("there is no agent @{handle}. There is {}", all.join(", "));
    };
    let text = |key: &str| found[key].as_str().unwrap_or_default().to_owned();
    Ok(Agent { id: text("id"), handle: text("handle"), runner: text("runner") })
}

/// The runner an agent is on, as the listing has it.
async fn runner(api: &Client, id: &str) -> Option<Value> {
    let list = api.get("/v1/runners").await.ok()?;
    list["runners"].as_array()?.iter().find(|r| r["id"] == id).cloned()
}

enum Next {
    Event(Value),
    Lost,
}

/// The next event on a stream, or that it is gone. A stream closed over the token is an error.
async fn next(ws: &mut Stream) -> Result<Next> {
    loop {
        let Ok(Some(Ok(frame))) = tokio::time::timeout(SILENCE, ws.next()).await else { return Ok(Next::Lost) };
        if let Some(e) = harbor_sdk::refused(&frame) {
            return Err(explained(e));
        }
        if frame.is_close() {
            return Ok(Next::Lost);
        }
        if let Some(e) = frame.to_text().ok().and_then(|t| serde_json::from_str(t).ok()) {
            return Ok(Next::Event(e));
        }
    }
}

/// Open the stream again after losing it. A switchboard that is away may be back in a moment, so it is tried for a
/// while; one that answers no is not asked again.
async fn reopen(api: &Client, after: i64) -> Result<Stream> {
    let since = std::time::Instant::now();
    let mut wait = Duration::from_secs(1);
    loop {
        let e = match api.stream(Some(after)).await {
            Ok(ws) => return Ok(ws),
            Err(e @ (Error::Refused(_) | Error::Waiting(_))) => return Err(explained(e)),
            Err(e) => e,
        };
        let answered = match &e {
            Error::Stream(e) => matches!(&**e, WsError::Http(r) if r.status().is_client_error() && r.status() != 429),
            _ => false,
        };
        if answered || since.elapsed() > GONE {
            return Err(e).context("the connection was lost before the reply came. The agent may still be working");
        }
        if wait == Duration::from_secs(1) {
            eprintln!("(the connection was lost; trying again)");
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_secs(15));
    }
}

/// The first Ctrl-C of a turn asks the agent to stop. The next leaves.
async fn interrupted(api: &Client, to: &Agent, task: &str, stopping: &mut bool) {
    if std::mem::replace(stopping, true) {
        std::process::exit(130);
    }
    eprintln!("\nAsking @{} to stop. Ctrl-C again leaves without waiting.", to.handle);
    if let Err(e) = api.post(&format!("/v1/tasks/{task}/stop"), &json!({})).await {
        eprintln!("could not ask, so it may go on working: {}", shown(&e.to_string()));
    }
}

/// What of a turn is shown as it goes.
struct Show {
    /// The answer as it is typed, on standard output.
    typing: bool,
    /// What the agent is doing, on standard error.
    doing: bool,
}

/// Ctrl-C, listened for from when this is called and not only from when it is waited on.
#[cfg(unix)]
pub type Interrupts = tokio::signal::unix::Signal;
#[cfg(windows)]
pub type Interrupts = tokio::signal::windows::CtrlC;

/// What is typed, line by line.
pub type Lines = mpsc::UnboundedReceiver<String>;

fn interrupts() -> Result<Interrupts> {
    #[cfg(unix)]
    let it = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt());
    #[cfg(windows)]
    let it = tokio::signal::windows::ctrl_c();
    it.context("could not listen for Ctrl-C")
}

/// Ask an agent, and wait for its reply: the message event that closes the task. Ctrl-C asks the agent to stop, and a
/// second one leaves it to its work.
async fn turn(api: &Client, to: &Agent, said: &Said<'_>, show: &Show, ctrl_c: &mut Interrupts) -> Result<Value> {
    // Open before the message is sent, so nothing about the turn can be missed.
    let mut ws = api.stream(None).await.map_err(explained)?;
    let task = send(api, to, said).await?;
    let mut last = task.seq;
    if show.doing
        && let Some(r) = runner(api, &to.runner).await
        && r["here"] == false
    {
        eprintln!(
            "@{}'s computer, {}, is not connected. It answers when that is back; Ctrl-C twice leaves without waiting.",
            to.handle,
            shown(r["name"].as_str().unwrap_or("?"))
        );
    }
    let mut typed = String::new();
    let mut stopping = false;
    let mut mid_line = false;
    loop {
        let got = tokio::select! {
            got = next(&mut ws) => got?,
            _ = ctrl_c.recv() => {
                interrupted(api, to, &task.id, &mut stopping).await;
                continue;
            }
        };
        let e = match got {
            Next::Event(e) => e,
            Next::Lost => {
                let mut again = std::pin::pin!(reopen(api, last));
                ws = loop {
                    tokio::select! {
                        got = &mut again => break got?,
                        _ = ctrl_c.recv() => interrupted(api, to, &task.id, &mut stopping).await,
                    }
                };
                continue;
            }
        };
        if e["kind"] == "hello" {
            continue;
        }
        if let Some(seq) = e["seq"].as_i64() {
            last = last.max(seq);
        }
        if e["task"] != task.id.as_str() {
            continue;
        }
        match e["kind"].as_str() {
            Some("step") if show.doing && e["body"]["type"] == "tool_call" => {
                if std::mem::take(&mut mid_line) {
                    println!();
                }
                let title = shown(e["body"]["title"].as_str().unwrap_or("working"));
                eprintln!("  · {}", title.lines().next().unwrap_or_default());
            }
            // Said whatever else is shown: the turn waits for it.
            Some("step") if e["body"]["type"] == "permission" || e["body"]["type"] == "form" => {
                if std::mem::take(&mut mid_line) {
                    println!();
                }
                eprintln!("  · @{} asks something before it goes on. Answer in the Harbor app.", to.handle);
            }
            Some("delta") if show.typing => {
                let piece = shown(e["body"]["text"].as_str().unwrap_or_default());
                print!("{piece}");
                std::io::stdout().flush()?;
                mid_line = !piece.ends_with('\n') && (mid_line || !piece.is_empty());
                typed.push_str(&piece);
            }
            // A message the turn sends on its way to someone else is on the same task, and closes nothing.
            Some("message") if e["body"]["closes"] == task.id.as_str() => {
                if show.typing {
                    finish(&e, &typed, mid_line);
                }
                return Ok(e);
            }
            _ => {}
        }
    }
}

/// What of a reply was not already shown as it was typed.
fn finish(e: &Value, typed: &str, mid_line: bool) {
    let whole = shown(e["body"]["text"].as_str().unwrap_or_default());
    if e["body"]["failed"] == true {
        // What happened, which is not an answer: whoever asked says it as an error.
        if mid_line {
            println!();
        }
    } else if let Some(rest) = whole.trim_end().strip_prefix(typed.trim_end()) {
        // A piece can have ended a line that the whole does not go on after.
        if !rest.is_empty() || mid_line {
            println!("{rest}");
        }
    } else {
        // Pieces were missed, so it is shown whole.
        println!("{}{}", if mid_line { "\n" } else { "" }, whole.trim_end());
    }
}

struct Task {
    id: String,
    seq: i64,
}

/// What is asked, and in which group if not between the two.
struct Said<'a> {
    text: &'a str,
    group: Option<&'a Value>,
}

async fn send(api: &Client, to: &Agent, said: &Said<'_>) -> Result<Task> {
    let mut body = json!({"to": [to.id], "text": said.text});
    if let Some(group) = said.group {
        body["conversation"] = group["id"].clone();
    }
    let sent = api.post("/v1/messages", &body).await.map_err(explained)?;
    let id = sent["body"]["opens"][0]["task"].as_str().context("the switchboard opened no task for that")?;
    Ok(Task { id: id.to_owned(), seq: sent["seq"].as_i64().unwrap_or_default() })
}

/// All that is piped in, however long it takes: a question sent without it would be answered as if it were whole. What
/// keeps it waiting is said, since a script can leave a pipe open that nothing will ever close.
fn piped() -> Result<String> {
    let (tell, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut all = Vec::new();
        let _ = tell.send(std::io::stdin().read_to_end(&mut all).map(|_| all));
    });
    let read = heard.recv_timeout(PIPE).or_else(|_| {
        eprintln!("(waiting for the end of what is piped in; --no-input asks without it)");
        heard.recv()
    })?;
    String::from_utf8(read.context("could not read what was piped in")?).context("what was piped in is not text")
}

/// What a command is to send: its words, with what is piped in after them, or that alone. None if there is neither.
pub fn text_of(words: Vec<String>, no_input: bool) -> Result<Option<String>> {
    let no_input = no_input || std::io::stdin().is_terminal();
    if words.is_empty() && no_input {
        return Ok(None);
    }
    let input = if no_input { String::new() } else { piped()? };
    let text = match (words.is_empty(), input.trim().is_empty()) {
        (true, _) => input,
        (false, true) => words.join(" "),
        (false, false) => format!("{}\n\n{input}", words.join(" ")),
    };
    if text.trim().is_empty() {
        bail!("there is nothing to send: the text is empty");
    }
    Ok(Some(text))
}

/// `harbor ask`: ask an agent, wait, and print its answer.
pub async fn ask(args: Vec<String>, here: bool) -> Result<()> {
    let (mut as_json, mut no_wait, mut no_input, mut handle, mut group) = (false, false, false, None, None);
    let mut rest = args.into_iter().peekable();
    // Flags come before the text. All of that is the agent's to read, whatever it looks like.
    while let Some(arg) = rest.next_if(|a| handle.is_none() || a.starts_with("--")) {
        match arg.as_str() {
            "--json" => as_json = true,
            "--no-wait" => no_wait = true,
            "--no-input" => no_input = true,
            "--in" => group = Some(rest.next().context(ASK)?),
            "--" => break,
            flag if flag.starts_with('-') => bail!("harbor ask has no {flag}. It is\n       {ASK}"),
            _ => handle = Some(arg),
        }
    }
    let handle = handle.context(ASK)?;
    let words: Vec<String> = rest.collect();
    let api = client(here)?;
    let text = text_of(words, no_input)?.context(ASK)?;
    let group = match group {
        Some(title) => Some(crate::org::Org::read(here).await?.group(&title).await?),
        None => None,
    };
    let said = Said { text: &text, group: group.as_ref() };
    let to = agent(&api, &handle).await?;
    if no_wait {
        let task = send(&api, &to, &said).await?;
        println!("{}", task.id);
        return Ok(());
    }
    let terminal = std::io::stdout().is_terminal();
    let show = Show { typing: terminal && !as_json, doing: std::io::stderr().is_terminal() };
    let reply = turn(&api, &to, &said, &show, &mut interrupts()?).await?;
    let (body, failed) = (&reply["body"], reply["body"]["failed"] == true);
    let said = body["text"].as_str().unwrap_or_default();
    if as_json {
        let line = reply.to_string();
        println!("{}", if terminal { shown(&line) } else { line });
    } else if !terminal && !failed {
        println!("{}", said.trim_end());
    }
    std::io::stdout().flush()?;
    if failed {
        bail!("@{} could not answer: {}", to.handle, shown(said));
    }
    if body["stopped"] == true {
        bail!("@{} was stopped before it finished", to.handle);
    }
    Ok(())
}

/// `harbor chat`: ask an agent one thing after another. The agent has what was said before, here or in the app.
pub async fn chat(args: Vec<String>, here: bool) -> Result<()> {
    let [handle] = args.as_slice() else { bail!("harbor chat <agent>") };
    talk(&client(here)?, handle, None).await
}

/// Talk to an agent, by its handle or id, until they leave. What Harbor's site has to say
/// meanwhile comes from `notices`: on a switchboard of one's own, nothing.
pub async fn talk(api: &Client, handle: &str, mut notices: Option<&mut Notices>) -> Result<()> {
    let to = agent(api, handle).await?;
    let terminal = std::io::stdin().is_terminal();
    if terminal {
        println!("Talking to @{}. Ctrl-C stops it while it works; Ctrl-D leaves.", to.handle);
    }
    // Read on a thread of its own: a read of the keyboard cannot be given up.
    let (tell, mut lines) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if tell.send(line).is_err() {
                break;
            }
        }
    });
    let mut ctrl_c = interrupts()?;
    let show = Show { typing: true, doing: std::io::stderr().is_terminal() };
    // They are to be asked for a key, once all that they typed before is answered.
    let mut key_due: Option<Value> = None;
    loop {
        ask_for_key(api, &to.id, &mut key_due, &mut lines, &mut ctrl_c).await;
        if terminal {
            print!("\n> ");
            std::io::stdout().flush()?;
        }
        let first = loop {
            tokio::select! {
                // A notice is shown before what is typed is taken, also where all of that is there already.
                biased;
                _ = ctrl_c.recv() => break None,
                note = noted(&mut notices) => match note {
                    Note::Say(it) => {
                        // On a line of its own: what they were typing is still there, and still theirs to send.
                        println!("{}{it}", if terminal { "\n" } else { "" });
                        if terminal {
                            print!("\n> ");
                            std::io::stdout().flush()?;
                        }
                    }
                    Note::Over(it) => over(&it, 0, terminal, &mut lines, &mut ctrl_c).await,
                    Note::Key(trial) => {
                        key_due = terminal.then_some(trial);
                        if ask_for_key(api, &to.id, &mut key_due, &mut lines, &mut ctrl_c).await {
                            print!("\n> ");
                            std::io::stdout().flush()?;
                        }
                    }
                },
                line = lines.recv() => break line,
            }
        };
        let Some(mut text) = first else {
            if terminal {
                println!();
            }
            // Not a return: the thread may be in the middle of a read, and is left there.
            std::process::exit(0);
        };
        // Lines that come together were pasted together, and are one message.
        while terminal && let Ok(Some(more)) = tokio::time::timeout(Duration::from_millis(40), lines.recv()).await {
            text.push('\n');
            text.push_str(&more);
        }
        if text.trim().is_empty() {
            continue;
        }
        let said = Said { text: &text, group: None };
        let mut note_due = None;
        let done = {
            let mut turn = std::pin::pin!(turn(api, &to, &said, &show, &mut ctrl_c));
            loop {
                tokio::select! {
                    // An answer that is there is shown, whatever else is.
                    biased;
                    done = &mut turn => break Ok(done),
                    // Not in the middle of an answer.
                    note = noted(&mut notices) => match note {
                        Note::Say(it) => note_due = Some(it),
                        Note::Over(it) => break Err(it),
                        Note::Key(trial) => key_due = terminal.then_some(trial),
                    },
                }
            }
        };
        let done = match done {
            Ok(done) => done,
            // What was asked is not answered, which a script has to know.
            Err(it) => over(&it, 1, terminal, &mut lines, &mut ctrl_c).await,
        };
        if let Some(it) = note_due {
            println!("\n{it}");
        }
        match done {
            Ok(reply) if reply["body"]["failed"] == true => {
                eprintln!("It could not answer: {}", shown(reply["body"]["text"].as_str().unwrap_or_default()));
            }
            Ok(reply) if reply["body"]["stopped"] == true => eprintln!("(stopped)"),
            Ok(_) => {}
            // What was typed was not taken; the next thing may be.
            Err(e) if terminal => eprintln!("harbor: {}", shown(&format!("{e:#}"))),
            Err(e) => return Err(e),
        }
    }
}

/// Ask for the key their agent is to run on, if that is `due` and nothing they typed waits to be sent. Whether it was done.
/// What goes wrong with that does not end the talk: what they can ask is the same.
async fn ask_for_key(
    api: &Client,
    agent: &str,
    due: &mut Option<Value>,
    lines: &mut Lines,
    ctrl_c: &mut Interrupts,
) -> bool {
    if !lines.is_empty() {
        return false;
    }
    let Some(trial) = due.take() else { return false };
    match crate::trial::own_key(api, agent, &trial, lines, ctrl_c).await {
        Ok(true) => true,
        Ok(false) => {
            *due = Some(trial);
            false
        }
        Err(e) => {
            eprintln!("harbor: {}", shown(&format!("{e:#}")));
            true
        }
    }
}

/// The next notice. None, ever, where nobody gives any.
async fn noted(notices: &mut Option<&mut Notices>) -> Note {
    match notices {
        Some(notices) => notices.next().await,
        None => std::future::pending().await,
    }
}

/// It is over, so there is nobody to talk to. At a terminal it waits for Enter: what they were typing would
/// otherwise be the shell's next command. Not a return: the keyboard's thread may be in the middle of a read.
async fn over(said: &str, code: i32, terminal: bool, lines: &mut Lines, ctrl_c: &mut Interrupts) -> ! {
    println!("{said}");
    if terminal {
        println!("\nPress Enter to leave.");
        // What was sent before this is not that Enter.
        while lines.try_recv().is_ok() {}
        tokio::select! {
            _ = lines.recv() => {}
            _ = ctrl_c.recv() => {}
        }
        // The rest of a text that was pasted comes line by line after it, and then what has no end of a line yet.
        while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(40), lines.recv()).await {}
        #[cfg(unix)]
        unsafe {
            libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
        }
    }
    std::process::exit(code);
}

/// `harbor agents`: who can be asked, and what each is doing.
pub async fn agents(args: Vec<String>, here: bool) -> Result<()> {
    if !args.is_empty() {
        bail!("harbor agents takes nothing after it");
    }
    let api = client(here)?;
    let dir = api.get("/v1/directory").await.map_err(explained)?;
    let runners = api.get("/v1/runners").await.map_err(explained)?;
    let tasks = api.get("/v1/tasks").await.map_err(explained)?;
    let all = |v: &Value, key: &str| v[key].as_array().cloned().unwrap_or_default();
    let (runners, tasks) = (all(&runners, "runners"), all(&tasks, "tasks"));
    let mut rows = Vec::new();
    for a in all(&dir, "actors").iter().filter(|a| a["kind"] == "agent") {
        let runner = runners.iter().find(|r| r["id"] == a["runner"]);
        let its: Vec<_> = tasks.iter().filter(|t| t["assignee"] == a["id"]).collect();
        let doing = match runner {
            None => "no computer",
            Some(r) if r["here"] != true => "away",
            _ if its.iter().any(|t| t["state"] == "running") => "working",
            _ if !its.is_empty() => "asked",
            _ => "ready",
        };
        rows.push([
            format!("@{}", a["handle"].as_str().unwrap_or_default()),
            doing.to_owned(),
            shown(runner.and_then(|r| r["name"].as_str()).unwrap_or("-")),
            a["harness"].as_str().unwrap_or_default().to_owned(),
        ]);
    }
    if rows.is_empty() {
        eprintln!("Your space has no agents yet.");
    }
    let wide = |i: usize| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
    let (a, b, c) = (wide(0), wide(1), wide(2));
    for [handle, doing, on, harness] in &rows {
        println!("{}", format!("{handle:<a$}  {doing:<b$}  {on:<c$}  {harness}").trim_end());
    }
    Ok(())
}
