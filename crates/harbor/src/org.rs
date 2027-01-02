//! What a person does in their organization besides asking an agent: groups, what was said, computers, and their own
//! account. The names here are the Harbor app's: a computer is a runner.

use std::io::IsTerminal;

use anyhow::{Context, Result, bail};
use harbor_sdk::{Client, Error, shown};
use serde_json::{Value, json};

use crate::person::{take, take_flag};
use crate::seat::{self, SITE, client, explained};
use crate::talk::text_of;

/// How many events are read at a time.
const PAGE: usize = 200;

pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

pub fn list(v: &Value, key: &str) -> Vec<Value> {
    v[key].as_array().cloned().unwrap_or_default()
}

/// The organization as someone in it sees it: who is there, and which of them is asking.
pub struct Org {
    pub api: Client,
    actors: Vec<Value>,
    me: String,
}

impl Org {
    pub async fn read(here: bool) -> Result<Self> {
        let api = client(here)?;
        let me = api.get("/v1/me").await.map_err(explained)?;
        let me = me["person"]["id"].as_str().context("this is not a person's token")?.to_owned();
        let actors = list(&api.get("/v1/directory").await.map_err(explained)?, "actors");
        Ok(Self { api, actors, me })
    }

    fn named(&self, handle: &str) -> Option<&Value> {
        let handle = handle.trim_start_matches('@');
        harbor_sdk::meant(&self.actors, "handle", handle)
    }

    fn actor(&self, handle: &str) -> Result<&Value> {
        self.named(handle).with_context(|| format!("no one here is called @{}", handle.trim_start_matches('@')))
    }

    /// The same, for something they are to take part in: someone removed is still listed, so that what they said keeps
    /// its name.
    pub fn present(&self, handle: &str) -> Result<&Value> {
        let actor = self.actor(handle)?;
        if actor["removed_at"].is_string() {
            bail!("@{} was removed from this space", text(actor, "handle"));
        }
        Ok(actor)
    }

    /// An actor's handle, as it is written.
    pub fn handle(&self, id: &Value) -> String {
        self.actors.iter().find(|a| a["id"] == *id).map_or("@?".into(), |a| format!("@{}", text(a, "handle")))
    }

    async fn conversations(&self) -> Result<Vec<Value>> {
        Ok(list(&self.api.get("/v1/conversations").await.map_err(explained)?, "conversations"))
    }

    pub async fn group(&self, title: &str) -> Result<Value> {
        let title = title.strip_prefix("group:").unwrap_or(title);
        let groups = self.conversations().await?;
        harbor_sdk::meant(groups.iter().filter(|c| c["kind"] == "group"), "title", title)
            .cloned()
            .with_context(|| format!("you are in no group called {title}. `harbor groups` lists yours"))
    }

    /// Who or what a name is: an agent or a person, or a group. A name that is both has to say which.
    async fn place(&self, name: &str) -> Result<Place> {
        let (actor, group) = (self.named(name), self.group(name).await);
        if name.starts_with('@') {
            return Ok(Place::Actor(self.actor(name)?.clone()));
        }
        match (actor, group) {
            _ if name.starts_with("group:") => Ok(Place::Group(self.group(name).await?)),
            (Some(_), Ok(_)) => bail!("{name} is someone here and a group too: write @{name} or group:{name}"),
            (Some(actor), Err(_)) => Ok(Place::Actor(actor.clone())),
            (None, Ok(group)) => Ok(Place::Group(group)),
            (None, Err(_)) => bail!("no one here, and no group of yours, is called {name}"),
        }
    }
}

enum Place {
    Actor(Value),
    Group(Value),
}

/// Those of a group's members a message names with an `@`, who are the ones it asks: the app's rule.
fn asked<'a>(said: &str, members: &[&'a Value]) -> Vec<&'a str> {
    let mut to = Vec::new();
    for word in said.split_whitespace() {
        let Some(handle) = word.strip_prefix('@') else { continue };
        let handle = handle.trim_end_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        if let Some(a) = harbor_sdk::meant(members.iter().copied(), "handle", handle)
            && !to.contains(&text(a, "id"))
        {
            to.push(text(a, "id"));
        }
    }
    to
}

/// `harbor say`: a message to a person or a group, with nothing waited for.
pub async fn say(args: Vec<String>, here: bool) -> Result<()> {
    const SAY: &str =
        "harbor say [--no-input] <person or group> <text...>\n       in a group, those named with an @ are asked";
    let mut args = args.into_iter().peekable();
    let no_input = args.next_if(|a| a == "--no-input").is_some();
    let name = args.next().filter(|a| !a.starts_with('-')).context(SAY)?;
    let no_input = args.next_if(|a| a == "--no-input").is_some() || no_input;
    let said = text_of(args.collect(), no_input)?.context(SAY)?;
    let org = Org::read(here).await?;
    let body = match org.place(&name).await? {
        Place::Actor(a) if a["removed_at"].is_string() => {
            bail!("{} was removed from this space", org.handle(&a["id"]))
        }
        Place::Actor(a) => json!({"to": [a["id"]], "text": said}),
        Place::Group(g) => {
            let ids = list(&g, "members");
            let members: Vec<&Value> = org.actors.iter().filter(|a| ids.contains(&a["id"])).collect();
            json!({"conversation": g["id"], "to": asked(&said, &members), "text": said})
        }
    };
    let sent = org.api.post("/v1/messages", &body).await.map_err(explained)?;
    for opened in list(&sent["body"], "opens") {
        eprintln!("{} is asked; `harbor log {name}` has the answer when it comes", org.handle(&opened["assignee"]));
    }
    Ok(())
}

/// `harbor log`: what was said with someone or in a group, the oldest first.
pub async fn log(mut args: Vec<String>, here: bool) -> Result<()> {
    let last = take(&mut args, "--last").map(|n| n.parse::<usize>()).transpose().context("--last takes a number")?;
    let as_json = take_flag(&mut args, "--json");
    let [name] = args.as_slice() else { bail!("harbor log <agent, person or group> [--last N] [--json]") };
    let org = Org::read(here).await?;
    let conversation = match org.place(name).await? {
        Place::Group(g) => g,
        Place::Actor(a) => org
            .conversations()
            .await?
            .into_iter()
            .find(|c| {
                let mut others = list(c, "members");
                others.retain(|m| *m != org.me.as_str());
                // What someone says to themself is between them alone.
                c["kind"] == "dm"
                    && if a["id"] == org.me.as_str() { others.is_empty() } else { others == [a["id"].clone()] }
            })
            .with_context(|| format!("nothing was said with @{} yet", text(&a, "handle")))?,
    };
    let id = text(&conversation, "id");
    // Without a number, all that is new to them is shown, however much that is.
    let unread = conversation["unread"].as_u64().unwrap_or(0) as usize;
    let theirs = |m: &[Value]| m.iter().filter(|e| e["actor"] != org.me.as_str()).count();
    let enough = |m: &[Value]| m.len() >= last.unwrap_or(20) && (last.is_some() || theirs(m) >= unread);
    // A turn has many steps between its messages, so pages are read until there are enough messages.
    let (mut messages, mut before, mut newest) = (Vec::new(), i64::MAX, None);
    while !enough(&messages) {
        let path = format!("/v1/events?conversation={id}&before={before}&limit={PAGE}");
        let page = list(&org.api.get(&path).await.map_err(explained)?, "events");
        newest = newest.or_else(|| page.last().and_then(|e| e["seq"].as_i64()));
        for e in page.iter().rev().filter(|e| e["kind"] == "message") {
            if !enough(&messages) {
                messages.push(e.clone());
            }
        }
        match page.first().and_then(|e| e["seq"].as_i64()) {
            Some(first) if page.len() == PAGE => before = first,
            _ => break,
        }
    }
    let terminal = std::io::stdout().is_terminal();
    for e in messages.iter().rev() {
        if as_json {
            let line = e.to_string();
            println!("{}", if terminal { shown(&line) } else { line });
            continue;
        }
        let how = match () {
            () if e["body"]["failed"] == true => " (failed)",
            () if e["body"]["stopped"] == true => " (stopped)",
            () => "",
        };
        let at = text(e, "at").get(..16).unwrap_or_default().replace('T', " ");
        println!("{} · {at} UTC{how}\n{}\n", org.handle(&e["actor"]), shown(text(&e["body"], "text")).trim_end());
    }
    // Read by a person, as in the app: a script that reads has read it for nobody, and what was left out is unread.
    if let Some(seq) = newest
        && !as_json
        && terminal
        && theirs(&messages) >= unread
        && conversation["left"] != true
    {
        let _ = org.api.put(&format!("/v1/conversations/{id}/read"), &json!({"seq": seq})).await;
    }
    Ok(())
}

/// `harbor groups`: those the caller is in.
pub async fn groups(here: bool) -> Result<()> {
    let org = Org::read(here).await?;
    let mut any = false;
    for g in org.conversations().await?.iter().filter(|c| c["kind"] == "group" && c["left"] != true) {
        any = true;
        let members: Vec<_> = list(g, "members").iter().map(|m| org.handle(m)).collect();
        let unread = match g["unread"].as_i64() {
            Some(n) if n > 0 => format!("  {n} new"),
            _ => String::new(),
        };
        println!("{}  {}{unread}", text(g, "title"), members.join(" "));
    }
    if !any {
        eprintln!("You are in no groups. `harbor group new <name> <who...>` makes one.");
    }
    Ok(())
}

/// `harbor group`: make one, and change who is in it.
pub async fn group(args: Vec<String>, here: bool) -> Result<()> {
    const GROUP: &str = "harbor group new <name> <who...>\n       harbor group add|remove <name> <who...>\n       harbor group leave <name>";
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["new", title, who @ ..] => {
            let org = Org::read(here).await?;
            let members = who.iter().map(|h| Ok(org.present(h)?["id"].clone())).collect::<Result<Vec<_>>>()?;
            org.api.post("/v1/conversations", &json!({"title": title, "members": members})).await.map_err(explained)?;
            println!("made group {title}");
        }
        [what @ ("add" | "remove"), title, first, rest @ ..] => {
            let org = Org::read(here).await?;
            let group = org.group(title).await?;
            let members = format!("/v1/conversations/{}/members", text(&group, "id"));
            // All are looked up before any is changed, so a slip in one name leaves the group as it was.
            let who = std::iter::once(first)
                .chain(rest)
                .map(|h| Ok(text(if *what == "add" { org.present(h)? } else { org.actor(h)? }, "id")))
                .collect::<Result<Vec<_>>>()?;
            for id in who {
                let done = if *what == "add" {
                    org.api.post(&members, &json!({"actor": id})).await
                } else {
                    org.api.delete(&format!("{members}/{id}")).await
                };
                done.map_err(explained).with_context(|| org.handle(&json!(id)))?;
                let how = if *what == "add" { "is in" } else { "is out of" };
                println!("{} {how} {title}", org.handle(&json!(id)));
            }
        }
        ["leave", title] => {
            let org = Org::read(here).await?;
            let group = org.group(title).await?;
            let path = format!("/v1/conversations/{}/members/{}", text(&group, "id"), org.me);
            org.api.delete(&path).await.map_err(explained)?;
            println!("you left {title}");
        }
        _ => bail!("{GROUP}"),
    }
    Ok(())
}

/// `harbor stop`: a task by its id, or what the caller asked an agent for. With `--all`, what others asked it too.
pub async fn stop(mut args: Vec<String>, here: bool) -> Result<()> {
    let all = take_flag(&mut args, "--all");
    let [what] = args.as_slice() else { bail!("harbor stop <agent, or a task's id> [--all]") };
    let org = Org::read(here).await?;
    if harbor_sdk::reads_as_id(what) && org.named(what).is_none() {
        let e = org.api.post(&format!("/v1/tasks/{what}/stop"), &json!({})).await.map_err(explained)?;
        println!("asked as #{}; the task closes when its agent has stopped", e["seq"]);
        return Ok(());
    }
    let agent = org.actor(what)?;
    let handle = text(agent, "handle");
    let path = format!("/v1/tasks?assignee={}", text(agent, "id"));
    let tasks = list(&org.api.get(&path).await.map_err(explained)?, "tasks");
    let (mine, others): (Vec<_>, Vec<_>) = tasks.iter().partition(|t| all || t["waiter"] == org.me.as_str());
    let (mut asked, mut stopping, mut failed) = (0, 0, None);
    for task in mine {
        if !task["stop_seq"].is_null() {
            stopping += 1;
            continue;
        }
        match org.api.post(&format!("/v1/tasks/{}/stop", text(task, "id")), &json!({})).await {
            Ok(_) => asked += 1,
            // It closed, or someone else asked, since the list was read.
            Err(Error::Status(409, _)) => stopping += 1,
            // The rest are asked all the same.
            Err(e) => failed = Some(e),
        }
    }
    match (asked, stopping) {
        (0, 0) if failed.is_none() => println!("@{handle} is doing nothing of yours"),
        (0, 0) => {}
        (0, _) => println!("@{handle} was asked to stop already"),
        (1, _) => println!("asked @{handle} to stop"),
        (n, _) => println!("asked @{handle} to stop {n} things"),
    }
    if !others.is_empty() {
        println!("It goes on with {} that others asked for; --all stops those too", others.len());
    }
    failed.map_or(Ok(()), |e| Err(explained(e)))
}

/// `harbor identity <agent>`: who an agent of yours is and what it is for, as it reads it at the start of a session.
/// With a text, or `-` and a text piped in, it is that from its next turn on.
pub async fn identity(args: Vec<String>, here: bool) -> Result<()> {
    const HOW: &str = "harbor identity <agent> [<text> or -]";
    let (handle, new) = args.split_first().context(HOW)?;
    // A slip such as `--help` is not who it is, and what was there would be gone.
    let new = match new {
        [dashes, text @ ..] if dashes == "--" => text,
        [first, ..] if first.starts_with('-') && first != "-" => {
            bail!("there is no {first} here: {HOW}. A text that starts with a dash goes after --")
        }
        new => new,
    };
    let org = Org::read(here).await?;
    let agent = org.present(handle)?;
    if agent["kind"] != "agent" {
        bail!("{handle} is a person, and has no identity to give");
    }
    let path = format!("/v1/agents/{}", text(agent, "id"));
    if new.is_empty() {
        let now = org.api.get(&format!("{path}/instructions")).await.map_err(|e| match e {
            Error::Status(404, _) => anyhow::anyhow!("this switchboard is too old to show it"),
            e => explained(e),
        })?;
        match text(&now, "instructions") {
            "" => eprintln!("it has none yet. `harbor identity {handle} <text>` gives it one"),
            it => println!("{}", shown(it)),
        }
        return Ok(());
    }
    let new = if new == ["-"] {
        let piped = std::io::read_to_string(std::io::stdin())?;
        if piped.trim().is_empty() {
            bail!("nothing was piped in, so it is as it was. `harbor identity {handle} ''` takes it away");
        }
        piped
    } else {
        new.join(" ")
    };
    org.api.post(&path, &json!({"instructions": new.trim_end()})).await.map_err(explained)?;
    println!("changed. Its next turn starts a new session with it");
    Ok(())
}

/// `harbor answer`: pass on an answer to what a turn asks, by the ids its `permission` step gave. For a script: a person
/// answers in the app.
pub async fn answer(args: Vec<String>, here: bool) -> Result<()> {
    let [task, ask, option] = args.as_slice() else { bail!("harbor answer <task> <question> <option>, by their ids") };
    let body = json!({"ask": ask, "option": option});
    client(here)?.post(&format!("/v1/tasks/{task}/answer"), &body).await.map_err(explained)?;
    println!("answered");
    Ok(())
}

/// `harbor computers`: the runners here, and those that were asked for and have not come yet.
pub async fn computers(here: bool) -> Result<()> {
    let org = Org::read(here).await?;
    let runners = list(&org.api.get("/v1/runners").await.map_err(explained)?, "runners");
    let coming = list(&org.api.get("/v1/enrolments").await.map_err(explained)?, "enrolments");
    if runners.is_empty() && coming.is_empty() {
        eprintln!("There are no computers here yet. `harbor computer add <name>` adds one.");
    }
    for r in &runners {
        let state = if r["here"] == true { "connected" } else { "away" };
        let whose = if r["owner"].is_null() { "nobody's".into() } else { org.handle(&r["owner"]) };
        let shared = if r["open_to_org"] == true { ", shared with everyone here" } else { "" };
        let on: Vec<_> =
            org.actors.iter().filter(|a| a["runner"] == r["id"]).map(|a| format!("@{}", text(a, "handle"))).collect();
        let on = if on.is_empty() { "no agents".into() } else { on.join(" ") };
        println!("{}  {state}  {whose}{shared}  {on}", shown(text(r, "name")));
    }
    for e in &coming {
        let until = text(e, "expires_at").get(11..16).unwrap_or_default();
        println!("{}  waiting for its line to be run, until {until} UTC", shown(text(e, "name")));
    }
    Ok(())
}

/// Whether an address can stand in a line to run as it is.
fn plain(address: &str) -> bool {
    !address.is_empty() && address.chars().all(|c| c.is_ascii_alphanumeric() || ":/._~%@+-".contains(c))
}

/// `harbor computer`: add one, by a line to run on it, and remove one.
pub async fn computer(mut args: Vec<String>, here: bool) -> Result<()> {
    const COMPUTER: &str = "harbor computer add <name> [--shared] [--json]\n       harbor computer remove <name>";
    let (shared, as_json) = (take_flag(&mut args, "--shared"), take_flag(&mut args, "--json"));
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["add", name] => {
            let api = client(here)?;
            if !plain(api.url()) {
                bail!("this switchboard's address has characters in it that cannot go in a line to run");
            }
            let asked = if shared { json!({"name": name, "open_to_org": true}) } else { json!({"name": name}) };
            let made = api.post_once("/v1/enrolments", &asked).await.map_err(explained)?;
            let code = text(&made, "code");
            // It goes in a line that is run as it stands, so only what has the shape of a code is put there.
            let shaped = code
                .strip_prefix("harbor_e_")
                .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric()));
            if !shaped {
                let _ = api.post(&format!("/v1/enrolments/{}/withdraw", text(&made, "id")), &json!({})).await;
                bail!("the switchboard's answer had no code in it");
            }
            if as_json {
                println!("{made}");
                return Ok(());
            }
            let url = api.url();
            let site = harbor_sdk::signin::site_of(url).unwrap_or_else(|| SITE.to_owned());
            let until = text(&made, "expires_at").get(11..16).unwrap_or_default();
            println!(
                "Run one of these on that computer, before {until} UTC. It works once, and makes it a computer of yours.\n\n\
                 Linux:\n  curl -fsSL {site}/install/runner | sh -s -- --url {url} --code {code}\n\n\
                 Windows, in PowerShell as an administrator:\n  & ([scriptblock]::Create((irm {site}/install/runner.ps1))) -Url {url} -Code {code}\n\n\
                 Where Harbor's runner is already:\n  echo {code} | harbor runner login --url {url} --code-stdin"
            );
        }
        ["remove", name] => {
            let org = Org::read(here).await?;
            let runners = list(&org.api.get("/v1/runners").await.map_err(explained)?, "runners");
            let coming = list(&org.api.get("/v1/enrolments").await.map_err(explained)?, "enrolments");
            let path = if let Some(r) = harbor_sdk::meant(&runners, "name", name) {
                format!("/v1/runners/{}/remove", text(r, "id"))
            } else if let Some(e) = harbor_sdk::meant(&coming, "name", name) {
                format!("/v1/enrolments/{}/withdraw", text(e, "id"))
            } else {
                bail!("there is no computer called {name}. `harbor computers` lists them");
            };
            org.api.post(&path, &json!({})).await.map_err(explained)?;
            println!("{name} is removed. Agents that were on it stay, and answer again once put on another");
        }
        _ => bail!("{COMPUTER}"),
    }
    Ok(())
}

/// `harbor key`: give a computer of one's own an API key from here, or have it forget one. The key is sealed here to that
/// computer, and the switchboard passes it on unread.
pub async fn key(mut args: Vec<String>, here: bool) -> Result<()> {
    const KEY: &str = "harbor key set <claude, openai, gemini, openrouter...> [--computer <name>]\n       harbor key remove <the same> [--computer <name>]\n       (for the runner on this very machine: harbor runner key)";
    let named = take(&mut args, "--computer");
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (set, what) = match words.as_slice() {
        ["set", what] => (true, *what),
        ["remove", what] => (false, *what),
        _ => bail!("{KEY}"),
    };
    // Before anything is sent or asked for. What they wrote is not said back: it may be the key itself.
    let Ok(called) = harbor_sdk::keys::named(what) else {
        bail!(
            "that is not the name of a key. There are claude, codex, gemini, openrouter and others: {}",
            harbor_sdk::keys::TITLES.iter().map(|(name, _, _)| *name).collect::<Vec<_>>().join(", ")
        );
    };
    let org = Org::read(here).await?;
    let all = list(&org.api.get("/v1/runners").await.map_err(explained)?, "runners");
    let mine: Vec<&Value> = all.iter().filter(|r| r["owner"] == org.me.as_str()).collect();
    let names = || mine.iter().map(|r| shown(text(r, "name"))).collect::<Vec<_>>().join(", ");
    let it = match (&named, mine.as_slice()) {
        (_, []) => bail!("you have no computer here to give a key. `harbor computers` lists them"),
        (Some(name), _) => harbor_sdk::meant(mine.to_vec(), "name", name)
            .with_context(|| format!("you have no computer called {name}. You have {}", names()))?,
        (None, [one]) => one,
        (None, _) => bail!("say which computer with --computer: {}", names()),
    };
    let name = shown(text(it, "name"));
    // Said before they are asked for a key.
    takes_keys(it, called)?;
    let key = if set {
        let key = harbor_sdk::secret::typed()?;
        if key.is_empty() {
            bail!("no key was given: it is read from standard input, as in `harbor key set {what} < key.txt`");
        }
        Some(key)
    } else {
        None
    };
    let done = send_key(&org.api, it, called, key.as_deref()).await?;
    let kept = shown(text(&done, "name"));
    let there: Vec<String> = list(&done, "set_there").iter().filter_map(|h| h.as_str()).map(shown).collect();
    match (set, there.is_empty()) {
        (true, true) => println!("{name} has your {kept}. Its agents take it up at their next task."),
        (false, true) => println!("{name} no longer keeps {kept}. Its agents go without it from their next task."),
        (_, false) => println!(
            "{name} {} {kept}. But it was started with a key for {}, and goes on using that until it is started without it.",
            if set { "has your" } else { "no longer keeps" },
            there.join(" and ")
        ),
    }
    // codex saves the key it is given, and the runner does not sign it out.
    if !set && harbor_sdk::keys::KEYS.iter().any(|(harness, keys)| *harness == "codex" && keys.contains(&called)) {
        println!("If codex ran on it there, codex keeps a copy of its own: `codex logout` on {name} removes that.");
    }
    Ok(())
}

/// What a key for this computer, as the switchboard lists it, is sealed to. An error says why it takes none just now.
pub fn takes_keys<'a>(computer: &'a Value, called: &str) -> Result<&'a str> {
    let name = shown(text(computer, "name"));
    // A switchboard from before this does not list what to seal one to.
    let Some(lock) = computer.get("lock") else {
        bail!("this switchboard is too old to pass a key on. On {name} itself: harbor runner key set {called}");
    };
    if computer["here"] != true {
        bail!("{name} is not connected. Try again once it is");
    }
    lock.as_str().with_context(|| {
        format!(
            "Harbor on {name} is too old to be sent a key. There, run `harbor update`, or: harbor runner key set {called}"
        )
    })
}

/// Have a computer of theirs keep `key` under the name `called`, or with none, keep it no longer. Its answer.
pub async fn send_key(api: &Client, computer: &Value, called: &str, key: Option<&str>) -> Result<Value> {
    let (lock, id) = (takes_keys(computer, called)?, text(computer, "id"));
    let sealed =
        key.map(|key| harbor_sdk::sealed::seal(lock, key, &harbor_sdk::sealed::for_key(id, called))).transpose()?;
    let sent = json!({"name": called, "sealed": sealed});
    api.post_once(&format!("/v1/runners/{id}/key"), &sent).await.map_err(explained)
}

/// Have the site mail an invite the switchboard made. False if that email was mailed one a moment ago.
pub async fn mailed(site: &str, org: &str, code: &str) -> Result<bool> {
    let asked =
        harbor_sdk::tls::client().post(format!("{site}/api/invites")).json(&json!({"organization": org, "code": code}));
    let said = harbor_sdk::send(asked).await.context(
        "they are invited, but the mail did not go. `harbor invites` has the invite: revoke it and try again",
    )?;
    Ok(said["mailed"] != false)
}

/// `harbor account delete`: the caller's own account in this organization, for good.
pub async fn account(args: Vec<String>) -> Result<()> {
    if args != ["delete"] {
        bail!("harbor account delete");
    }
    // Only as whoever signed in here: a token in a variable or a folder may be anyone's.
    let me = seat::signed_in()?.context("you are not signed in. Run `harbor login`")?;
    let api = Client::new(text(&me, "url"), text(&me, "person_token"), None);
    // What it is called now: it may have been renamed since they signed in.
    let now = api.get("/v1/me").await.map_err(explained)?;
    let (org, handle) = (text(&now, "org_slug"), text(&now["person"], "handle"));
    println!(
        "This deletes @{handle} in {org} for good: you are signed out everywhere and your computers stop working for you. What you said stays."
    );
    if seat::ask(&format!("Type {handle} to delete it"), "")?.trim_start_matches('@') != handle {
        bail!("nothing was deleted");
    }
    if let Some(site) = me["site"].as_str() {
        // The site forgets the sign-in too, once no organization has the email. Sent once: a second asking would find
        // the token gone. It asks others in turn, so it is given longer than all of them.
        let request = harbor_sdk::tls::client()
            .post(format!("{site}/api/account/delete"))
            .bearer_auth(api.token())
            .json(&json!({"organization": org}))
            .timeout(std::time::Duration::from_secs(90));
        let failed = match harbor_sdk::signin::answer(request, "Harbor").await {
            Ok((200..=299, _)) => None,
            Ok((status, said)) => {
                let why = harbor_sdk::signin::said(&said).unwrap_or_default();
                Some(anyhow::anyhow!("{status} {why}"))
            }
            Err(e) => Some(e),
        };
        // The answer can be lost after it was done. A token that no longer works says that it was, or that this sign-in
        // had ended before: either way there is nothing left here to keep.
        if let Some(why) = failed {
            match api.get("/v1/me").await {
                Err(Error::Refused(_)) => {
                    seat::forget()?;
                    bail!(
                        "this sign-in no longer works, which is so once an account is deleted, or if it had ended before: {why:#}. If it is deleted, `harbor login` starts you anew"
                    );
                }
                _ => return Err(why.context("it was not deleted")),
            }
        }
    } else {
        api.post_once("/v1/me/delete", &json!({})).await.map_err(|e| match e {
            Error::Status(409, why) => anyhow::anyhow!("it was not deleted: {why}"),
            e => explained(e),
        })?;
    }
    seat::forget()?;
    println!("Deleted.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;
    use serde_json::json;

    use super::{asked, plain};

    #[rstest]
    #[case("@fox can you look, @owl?", &["f", "o"])]
    #[case("@fox and @fox again", &["f"])]
    #[case("mail fox@example.test or @nobody", &[])]
    fn who_a_message_in_a_group_asks(#[case] said: &str, #[case] want: &[&str]) {
        let (fox, owl) = (json!({"id": "f", "handle": "fox"}), json!({"id": "o", "handle": "owl"}));
        assert_eq!(asked(said, &[&fox, &owl]), want);
    }

    #[rstest]
    #[case("https://sb.example:8443", true)]
    #[case("https://sb.example/$(id)", false)]
    #[case("https://sb.example;id", false)]
    fn an_address_that_can_stand_in_a_line_to_run(#[case] address: &str, #[case] want: bool) {
        assert_eq!(plain(address), want);
    }
}
