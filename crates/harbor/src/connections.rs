//! What agents here are given from outside: extensions, which are lists of tools, and modules, which are services that
//! work along with an agent as far as an admin lets them. The names here are the Harbor app's.

use std::io::IsTerminal;

use anyhow::{Context, Result, bail};
use harbor_sdk::{Client, Error, shown};
use serde_json::{Value, json};

use crate::org::{Org, list, text};
use crate::person::{take, take_flag};
use crate::seat::{self, explained};

const CONNECTION: &str = "harbor connection add extension <name> <address> [--key]      --key: its key is asked for, or piped in\n       \
     harbor connection add module <name> <address> [--yes]         --yes: agree to what it asks to do\n       \
     harbor connection refresh|remove <name>\n       \
     harbor connection on|off <name> <agent>\n       \
     harbor connection show <name> <agent> [--at <screen>]         what a module shows about an agent\n       \
     harbor connection press <name> <agent> <list> <row> <action> [--at <screen>] [--yes]\n       \
     harbor connection set <name> <agent> <setting> <value> [--at <screen>]";

/// What a module asks to do, in words.
fn may(ask: &str) -> &str {
    match ask {
        "speak" => "add words to what an agent reads, before each of its turns",
        "read" => "read the conversations of the agents it is on for",
        "instructions" => "read the identity of the agents it is on for",
        "rest" => "go on working on what it has read while the agents rest",
        other => other,
    }
}

fn describe(it: &Value) {
    for ask in list(it, "asks") {
        println!("  may {}", shown(may(ask.as_str().unwrap_or_default())));
    }
    for tool in list(it, "tools") {
        // The first line of it: the rest is for the agent.
        let about = text(&tool, "description").lines().next().unwrap_or_default();
        println!("  {}  {}", shown(text(&tool, "name")), shown(about));
    }
}

/// Why it did not happen, for a switchboard that has no such routes too.
fn older(e: Error) -> anyhow::Error {
    match e {
        Error::Status(404, _) => anyhow::anyhow!("this switchboard is too old to have connections"),
        e => explained(e),
    }
}

async fn all(api: &Client) -> Result<Vec<Value>> {
    Ok(list(&api.get("/v1/connections").await.map_err(older)?, "connections"))
}

fn named<'a>(all: &'a [Value], name: &str) -> Result<&'a Value> {
    harbor_sdk::meant(all, "name", name)
        .with_context(|| format!("there is no connection called {name}. `harbor connections` lists them"))
}

/// `harbor connections`: the extensions and modules here, and who each is on for.
pub async fn connections(here: bool) -> Result<()> {
    let org = Org::read(here).await?;
    let all = all(&org.api).await?;
    if all.is_empty() {
        eprintln!("There are none here yet. An admin adds one:\n       {CONNECTION}");
    }
    for c in &all {
        let on: Vec<_> = list(c, "agents").iter().map(|a| org.handle(a)).collect();
        let on = if on.is_empty() { "on for no agent".into() } else { format!("on for {}", on.join(" ")) };
        println!("{}  {}  {}  {on}", text(c, "name"), text(c, "kind"), shown(text(c, "title")));
        describe(c);
    }
    Ok(())
}

/// Print a screen. What can be pressed or set is printed with the ids to do it by.
fn print(screen: &Value, at: Option<&str>) {
    let at = at.map(|at| format!(" --at '{}'", shown(at).replace('\'', r"'\''"))).unwrap_or_default();
    if let Some(title) = screen["title"].as_str() {
        println!("{}\n", shown(title));
    }
    let say = |v: &Value, key: &str| shown(text(v, key));
    for b in list(screen, "blocks") {
        match text(&b, "type") {
            "text" => println!("{}", say(&b, "text")),
            "pick" | "switch" | "field" => {
                let value = b["value"].as_str().map_or_else(|| b["value"].to_string(), shown);
                println!("{}: {value}", say(&b, "title"));
                let choices: Vec<_> = list(&b, "choices").iter().map(|c| say(c, "value")).collect();
                let choices = if choices.is_empty() { String::new() } else { format!(": {}", choices.join(", ")) };
                println!("  set {}{choices}", say(&b, "setting"));
            }
            "list" => {
                let rows = list(&b, "rows");
                println!("{}", say(&b, "title"));
                if rows.is_empty() {
                    println!("  {}", say(&b, "empty"));
                }
                for row in rows {
                    println!("  {} {}", say(&row, "date"), say(&row, "title"));
                    for a in list(&row, "actions") {
                        println!(
                            "    {}{}: press {} {} {}{at}",
                            say(&a, "title"),
                            if a["asks"] == true { " (cannot be taken back)" } else { "" },
                            say(&b, "id"),
                            say(&row, "id"),
                            say(&a, "id")
                        );
                    }
                }
            }
            "open" => println!("{}  {}: --at {}", say(&b, "title"), say(&b, "text"), say(&b, "at")),
            "link" => println!("{}: {}", say(&b, "title"), say(&b, "url")),
            _ => {}
        }
    }
}

/// `harbor connection`: add one, take one away, switch one on for an agent, and use a module's screen.
pub async fn connection(mut args: Vec<String>, here: bool) -> Result<()> {
    let (with_key, yes) = (take_flag(&mut args, "--key"), take_flag(&mut args, "--yes"));
    let at = take(&mut args, "--at");
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["add", kind @ ("extension" | "module"), name, url] => {
            let api = seat::client(here)?;
            let mut body = json!({"kind": kind, "url": url});
            if with_key {
                if *kind == "module" {
                    bail!("a module takes no key: it is given one of its own");
                }
                let key = harbor_sdk::secret::typed()?;
                if key.is_empty() {
                    bail!("no key was given: it is read from standard input");
                }
                body["key"] = json!(key);
            }
            let found = api.post_once("/v1/connections/look", &body).await.map_err(older)?;
            let title = found["title"].as_str().unwrap_or(name);
            println!("{}", shown(title));
            describe(&found);
            (body["name"], body["title"]) = (json!(name), json!(title));
            if *kind == "module" {
                println!("It reads only for agents it is switched on for, and what it reads leaves this switchboard.");
                if !yes {
                    agreed("Add it?", "nothing was added")?;
                }
                (body["asks"], body["server"]) = (found["asks"].clone(), json!(api.url()));
            }
            let made = api.post_once("/v1/connections", &body).await.map_err(explained)?;
            println!("added {name}. `harbor connection on {name} <agent>` switches it on for an agent of yours");
            if let (Some(token), Some(secret)) = (made["token"]["token"].as_str(), made["secret"].as_str()) {
                println!(
                    "\nIt did not take its token by itself, so give it these. They are shown this once.\n  token   {}\n  secret  {}",
                    shown(token),
                    shown(secret)
                );
            }
        }
        [what @ ("refresh" | "remove"), name] => {
            let api = seat::client(here)?;
            let all = all(&api).await?;
            let id = text(named(&all, name)?, "id");
            api.post(&format!("/v1/connections/{id}/{what}"), &json!({})).await.map_err(explained)?;
            println!("{name} {}", if *what == "remove" { "is removed" } else { "was asked for its tools again" });
        }
        [what @ ("on" | "off"), name, agent] => {
            let (org, path) = about(here, name, agent).await?;
            org.api.post(&path, &json!({"on": *what == "on"})).await.map_err(explained)?;
            println!("{name} is {what} for @{}, from its next turn", agent.trim_start_matches('@'));
        }
        ["show", name, agent] => {
            let (org, path) = about(here, name, agent).await?;
            print(&screen(&org, &path, at.as_deref()).await?, at.as_deref());
        }
        ["press", name, agent, block, row, action] => {
            let (org, path) = about(here, name, agent).await?;
            let now = screen(&org, &path, at.as_deref()).await?;
            let lists = list(&now, "blocks");
            let rows = lists.iter().filter(|b| b["id"] == *block).flat_map(|b| list(b, "rows"));
            let mut actions = rows.filter(|r| r["id"] == *row).flat_map(|r| list(&r, "actions"));
            let Some(it) = actions.find(|a| a["id"] == *action) else {
                bail!("there is nothing like that on this screen. `harbor connection show` prints what there is");
            };
            if it["asks"] == true && !yes {
                agreed(&format!("{} cannot be taken back. Go on?", shown(text(&it, "title"))), "nothing was done")?;
            }
            let body = json!({"at": at, "block": block, "row": row, "action": action});
            print(&org.api.post_once(&format!("{path}/screen"), &body).await.map_err(explained)?, at.as_deref());
        }
        ["set", name, agent, setting, value] => {
            let (org, path) = about(here, name, agent).await?;
            // The switchboard takes the settings whole, so the others go back as they are.
            let agents = path.rsplit_once('/').map_or(path.as_str(), |(before, _)| before);
            let switches = list(&org.api.get(agents).await.map_err(explained)?, "connections");
            let now = path.rsplit('/').next().and_then(|name| switches.iter().find(|s| s["connection"] == *name));
            let Some(now) = now.filter(|s| s["on"] == true) else { bail!("{name} is not on for that agent") };
            let mut settings = Some(now["settings"].clone()).filter(Value::is_object).unwrap_or(json!({}));
            // A switch is true or false; everything else a screen sets is text.
            let blocks = list(&screen(&org, &path, at.as_deref()).await?, "blocks");
            let Some(block) = blocks.iter().find(|b| b["setting"] == *setting) else {
                bail!("there is no setting {setting} on this screen. `harbor connection show` prints what there is");
            };
            settings[*setting] = match (text(block, "type"), *value) {
                ("switch", "true" | "on") => json!(true),
                ("switch", "false" | "off") => json!(false),
                ("switch", _) => bail!("{setting} is on or off"),
                (_, value) => json!(value),
            };
            org.api.post(&path, &json!({"on": true, "settings": settings})).await.map_err(explained)?;
            println!("{setting} is set");
        }
        _ => bail!("{CONNECTION}"),
    }
    Ok(())
}

/// Ask before something that waits for a yes. A script says it with `--yes`.
fn agreed(question: &str, otherwise: &str) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("{otherwise}. --yes agrees to this");
    }
    if !matches!(seat::ask(&format!("{question} (yes or no)"), "no")?.as_str(), "y" | "yes") {
        bail!("{otherwise}");
    }
    Ok(())
}

/// One of a module's screens about an agent: the first, or the one named, as the module named it, so every byte of
/// that is written out.
async fn screen(org: &Org, path: &str, at: Option<&str>) -> Result<Value> {
    let at = at.map(|at| at.bytes().map(|b| format!("%{b:02X}")).collect::<String>());
    let at = at.map(|at| format!("?at={at}")).unwrap_or_default();
    org.api.get(&format!("{path}/screen{at}")).await.map_err(explained)
}

/// The address of a connection as one agent has it.
async fn about(here: bool, name: &str, agent: &str) -> Result<(Org, String)> {
    let org = Org::read(here).await?;
    let all = all(&org.api).await?;
    let path =
        format!("/v1/agents/{}/connections/{}", text(org.present(agent)?, "id"), text(named(&all, name)?, "name"));
    Ok((org, path))
}
