//! What a person does with `harbor` themself, through the switchboard's API, as whoever `harbor login` signed in or with
//! the tokens in this folder's `.harbor.json` (`seat`). `ask`, `chat` and `agents` are in `talk`,
//! and groups, computers and the account in `org`.
//!
//!   harbor init [--org demo] [--person me] [--email E] [--url http://127.0.0.1:4600] [--days N] [--shared]
//!                                                                          make an org, a person and a runner; save .harbor.json.
//!                                                                          With an email, also say how that person signs in to the app.
//!                                                                          The runner is the person's, and takes asks from them alone
//!                                                                          unless --shared lets everyone in the org ask its agents
//!   harbor agent <handle> [--instructions TEXT] [--harness H] [--model M]  make an agent hosted on that runner
//!   harbor set <handle> [--instructions TEXT] [--harness H] [--model M]    change an agent; an empty harness or model clears it
//!   harbor rename <handle> <new handle>                                    give an agent a new handle; its id stays
//!   harbor send <handle> <text...>                                         message an agent and show its turn and reply; Ctrl-C asks it to stop
//!   harbor answer <task> <question> <option>                               answer what a turn asks, by ids; a person does it in the app
//!   harbor stop <task>                                                     ask a task's assignee to stop the turn
//!   harbor tail                                                            print the org's stream as it happens
//!   harbor get <path>                                                      GET any API path, as the person
//!   harbor tokens [--runner]                                               list the person's tokens, or the runner's
//!   harbor token new [--label L] [--days N]                                make another token for the person and print it, once
//!   harbor token revoke <id> [--runner]                                    stop one of the person's tokens working, or the runner's
//!   harbor rotate [--days N]                                               give the person and the runner new tokens in .harbor.json, then revoke the old ones
//!   harbor invite <email> [--admin] [--days N]                             invite someone to the org and print how they join (an org admin)
//!   harbor invites                                                         list the org's invites
//!   harbor invite revoke <id>                                              take an invite back
//!   harbor people                                                          list the org's people, their roles and, for an admin, their emails
//!   harbor role <handle> admin|member                                      change a person's role
//!   harbor remove <handle>                                                 remove a person from the org; their tokens stop working
//!
//! The tokens in .harbor.json are never printed.

use std::io::Write;

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use harbor_sdk::shown;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

pub fn take(args: &mut Vec<String>, name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    args.remove(i);
    (i < args.len()).then(|| args.remove(i))
}

pub fn take_flag(args: &mut Vec<String>, name: &str) -> bool {
    let had = args.iter().any(|a| a == name);
    args.retain(|a| a != name);
    had
}

/// A time from the switchboard, as the day it falls on.
fn day(at: &Value) -> &str {
    at.as_str().and_then(|s| s.get(..10)).unwrap_or("?")
}

/// Write .harbor.json whole or not at all, readable only by its owner: it holds tokens.
fn save(saved: &Value) -> Result<()> {
    let tmp = ".harbor.json.new";
    let mut f = std::fs::OpenOptions::new();
    f.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut f, 0o600);
    f.open(tmp)?.write_all(serde_json::to_string_pretty(saved)?.as_bytes())?;
    std::fs::rename(tmp, ".harbor.json")?;
    Ok(())
}

/// Send a request and read its answer. One the switchboard is too busy for (429) is sent again after the wait it asks for.
async fn call(r: reqwest::RequestBuilder) -> Result<Value> {
    Ok(harbor_sdk::send(r).await?)
}

/// Invite an email as whoever holds `token`, and say how the invited person gets in. On a server that trusts an
/// issuer they sign in with that email, and the code is printed for a service that mails invites. On one that trusts none the invite's code is the way in, as a link to paste
/// into the app: the code is after the `#`, which no browser or proxy sends anywhere.
async fn invite(
    http: &reqwest::Client,
    url: &str,
    token: &str,
    email: &str,
    role: &str,
    days: Option<i64>,
    site: Option<(&str, &str)>,
) -> Result<String> {
    let i = call(
        http.post(format!("{url}/v1/invites"))
            .bearer_auth(token)
            .json(&json!({"email": email, "role": role, "days": days})),
    )
    .await?;
    if let Some((site, org)) = site {
        let mailed = crate::org::mailed(site, org, i["code"].as_str().unwrap_or_default()).await?;
        return Ok(if mailed {
            "they are mailed how to join".into()
        } else {
            "they were mailed how to join a moment ago, and are not mailed again".into()
        });
    }
    let accepts = call(http.get(format!("{url}/v1/sign-in"))).await?;
    let until = day(&i["expires_at"]).to_owned();
    Ok(match accepts["oidc"]["issuer"].as_str() {
        // Nothing mails them from here. A service that mails invites takes the code, and checks it with this server.
        Some(issuer) => format!(
            "they sign in to the app at {url} with that email, through {issuer}, by {until}\na service that mails invites for this server is handed this code:\n{}",
            i["code"].as_str().unwrap_or_default()
        ),
        None => format!(
            "send them this link to paste into the app; it works once, until {until}:\n{url}/v1/sign-in#invite={}",
            i["code"].as_str().unwrap_or_default()
        ),
    })
}

/// Do what these arguments ask: the first is one of a person's words in `harbor_sdk::commands`.
#[tokio::main]
pub async fn run(mut args: Vec<String>) -> Result<()> {
    let http = harbor_sdk::tls::client();
    let cmd = if args.is_empty() { String::new() } else { args.remove(0) };

    // Straight after the word and nowhere else, so what is typed for an agent is never taken for it.
    let here = args.first().is_some_and(|a| a == "--here");
    if here {
        args.remove(0);
    }

    // What these are followed by is for an agent to read, whatever it looks like.
    if !matches!(cmd.as_str(), "ask" | "chat" | "send" | "say") && args.iter().any(|a| a == "--here") {
        bail!("--here goes straight after the command: harbor {cmd} --here ...");
    }

    if cmd == "init" {
        let url = take(&mut args, "--url").unwrap_or("http://127.0.0.1:4600".into());
        let org = take(&mut args, "--org").unwrap_or("demo".into());
        let person = take(&mut args, "--person").unwrap_or("me".into());
        let email = take(&mut args, "--email");
        let shared = take_flag(&mut args, "--shared");
        // Said, since a flag this does not know is passed over, and the runner made would be closed.
        if take_flag(&mut args, "--open-to-org") {
            bail!("--open-to-org is now --shared: a runner the whole space asks, which runs on API keys alone");
        }
        let days: Option<i64> =
            take(&mut args, "--days").map(|d| d.parse()).transpose().context("--days takes a number")?;
        let admin = std::env::var("SB_ADMIN_TOKEN").unwrap_or("dev-admin".into());
        let made = call(
            http.post(format!("{url}/v1/admin/orgs")).bearer_auth(&admin).json(&json!({"slug": org, "name": org})),
        )
        .await?;
        let id = made["id"].as_str().unwrap_or_default();
        let p = call(
            http.post(format!("{url}/v1/admin/orgs/{id}/people"))
                .bearer_auth(&admin)
                .json(&json!({"handle": person, "name": person, "email": email, "days": days})),
        )
        .await?;
        let r = call(
            http.post(format!("{url}/v1/admin/orgs/{id}/runners"))
                .bearer_auth(&admin)
                .json(&json!({"name": "local", "days": days, "owner": p["id"], "open_to_org": shared})),
        )
        .await?;
        let saved = json!({"url": url, "org": org, "person": person, "person_token": p["token"], "runner": "local", "runner_token": r["token"]});
        save(&saved)?;
        println!(
            "made org `{org}`, person @{person} and runner `local`; tokens saved to .harbor.json, good until {}",
            day(&p["expires_at"])
        );
        if let Some(email) = email {
            // The person exists already, so this invite makes no one: it signs them in to the app.
            println!(
                "@{person} is {email}: {}",
                invite(&http, &url, p["token"].as_str().unwrap_or_default(), &email, "admin", None, None).await?
            );
        }
        return Ok(());
    }

    if cmd == "setup" {
        return crate::setup::setup(args, crate::runner()).await;
    }
    if cmd == "update" {
        return crate::update::update(args).await;
    }
    if cmd == "try" {
        return crate::trial::try_it(args).await;
    }
    if cmd == "login" {
        return crate::seat::login(args).await;
    }
    if cmd == "logout" {
        return crate::seat::logout().await;
    }
    if cmd == "whoami" {
        return crate::seat::whoami(here).await;
    }
    if cmd == "acp" {
        return crate::acp::acp(args, here).await;
    }
    if cmd == "agents" {
        return crate::talk::agents(args, here).await;
    }
    if cmd == "ask" {
        return crate::talk::ask(args, here).await;
    }
    if cmd == "chat" {
        return crate::talk::chat(args, here).await;
    }

    if cmd == "say" {
        return crate::org::say(args, here).await;
    }
    if cmd == "log" {
        return crate::org::log(args, here).await;
    }
    if cmd == "groups" {
        return crate::org::groups(here).await;
    }
    if cmd == "group" {
        return crate::org::group(args, here).await;
    }
    if cmd == "identity" {
        return crate::org::identity(args, here).await;
    }
    if cmd == "answer" {
        return crate::org::answer(args, here).await;
    }
    if cmd == "stop" {
        return crate::org::stop(args, here).await;
    }
    if cmd == "computers" {
        return crate::org::computers(here).await;
    }
    if cmd == "connections" {
        return crate::connections::connections(here).await;
    }
    if cmd == "connection" {
        return crate::connections::connection(args, here).await;
    }
    if cmd == "computer" {
        return crate::org::computer(args, here).await;
    }
    if cmd == "key" {
        return crate::org::key(args, here).await;
    }
    if cmd == "account" {
        return crate::org::account(args).await;
    }

    let (saved, from_folder) = crate::seat::seat(here)?;
    if !from_folder && args.iter().any(|a| a == "--runner") && (cmd == "tokens" || cmd == "token") {
        bail!(
            "--runner is for the runner in a folder's .harbor.json. `harbor runner` looks after the one on this machine"
        );
    }
    let (url, token) = (saved["url"].as_str().unwrap_or_default(), saved["person_token"].as_str().unwrap_or_default());
    let runner_token = saved["runner_token"].as_str().unwrap_or_default();
    // The token goes in a header. In the address it would be written to the access logs on the way.
    let stream = || async {
        let mut req = format!("{}/v1/stream", url.replacen("http", "ws", 1)).into_client_request()?;
        req.headers_mut().insert("authorization", format!("Bearer {token}").parse()?);
        Ok::<_, anyhow::Error>(harbor_sdk::tls::connect(req).await?.0)
    };

    // A person types a handle or an id; the switchboard is sent the id.
    let id_of = async |handle: &str| {
        let dir = call(http.get(format!("{url}/v1/directory")).bearer_auth(token)).await?;
        let actors = dir["actors"].as_array().into_iter().flatten();
        let id = harbor_sdk::meant(actors, "handle", handle.trim_start_matches('@'))
            .with_context(|| format!("no one here is called {handle}"))?["id"]
            .clone();
        Ok::<_, anyhow::Error>(id.as_str().unwrap_or_default().to_owned())
    };

    match cmd.as_str() {
        "agent" => {
            let instructions = take(&mut args, "--instructions").unwrap_or_default();
            let (harness, model) = (take(&mut args, "--harness"), take(&mut args, "--model"));
            let named = take(&mut args, "--runner");
            let handle = args.first().context("harbor agent <handle> [--runner <name>]")?;
            // The switchboard takes the runner's id, which the runner's own token can ask for.
            let (runner, its_name) = if from_folder && named.is_none() {
                let id = call(http.get(format!("{url}/v1/me")).bearer_auth(runner_token)).await?["runner"].clone();
                (id, saved["runner"].as_str().unwrap_or_default().to_owned())
            } else {
                let me = call(http.get(format!("{url}/v1/me")).bearer_auth(token)).await?["person"]["id"].clone();
                let list = call(http.get(format!("{url}/v1/runners")).bearer_auth(token)).await?;
                let name = |r: &Value| r["name"].as_str().unwrap_or_default().to_owned();
                // Those they may put an agent on: their own, and one nobody owns, as older versions made.
                let mine: Vec<&Value> = list["runners"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| r["owner"] == me || r["owner"].is_null())
                    .collect();
                let all = || mine.iter().map(|r| name(r)).collect::<Vec<_>>().join(", ");
                let it = match (&named, mine.as_slice()) {
                    (_, []) => {
                        bail!("you have no runner to put an agent on. `harbor runner login` makes this machine one")
                    }
                    (Some(n), _) => harbor_sdk::meant(mine.to_vec(), "name", n).with_context(|| {
                        format!("there is no runner called {n} that you can put an agent on. There is {}", all())
                    })?,
                    (None, [one]) => one,
                    (None, _) => bail!("say which runner with --runner: {}", all()),
                };
                (it["id"].clone(), name(it))
            };
            call(http.post(format!("{url}/v1/agents")).bearer_auth(token).json(&json!({"handle": handle, "name": handle, "runner": runner, "instructions": instructions, "harness": harness, "model": model}))).await?;
            println!("made agent @{handle} on runner `{its_name}`");
        }
        "set" => {
            let change = json!({"instructions": take(&mut args, "--instructions"), "harness": take(&mut args, "--harness"), "model": take(&mut args, "--model")});
            let handle = args.first().context("harbor set <handle> [--instructions TEXT] [--harness H] [--model M]")?;
            let id = id_of(handle).await?;
            let a = call(http.post(format!("{url}/v1/agents/{id}")).bearer_auth(token).json(&change)).await?;
            println!(
                "@{handle} runs on harness {} and model {}; its next turn starts a new session",
                a["harness"].as_str().unwrap_or("(its runner's)"),
                a["model"].as_str().unwrap_or("(its runner's)")
            );
        }
        "rename" => {
            let [old, new] = args.as_slice() else { bail!("harbor rename <handle> <new handle>") };
            let id = id_of(old).await?;
            call(
                http.post(format!("{url}/v1/agents/{id}"))
                    .bearer_auth(token)
                    .json(&json!({"handle": new, "name": new})),
            )
            .await?;
            println!("@{old} is now @{new}");
        }
        "get" => println!(
            "{}",
            serde_json::to_string_pretty(
                &call(http.get(format!("{url}{}", args.first().context("harbor get <path>")?)).bearer_auth(token))
                    .await?
            )?
        ),
        "tail" => {
            let mut ws = stream().await?;
            while let Some(frame) = ws.next().await {
                println!("{}", frame?.to_text()?);
            }
        }
        "send" => {
            if args.len() < 2 {
                bail!("harbor send <handle> <text...>");
            }
            let handle = args.remove(0);
            let to = id_of(&handle).await?;
            // Open the stream before posting, so nothing about the turn can be missed.
            let mut ws = stream().await?;
            let sent = call(
                http.post(format!("{url}/v1/messages"))
                    .bearer_auth(token)
                    .json(&json!({"to": [to], "text": args.join(" ")})),
            )
            .await?;
            let task = sent["body"]["opens"][0]["task"]
                .as_str()
                .context("that handle is not an agent, so no reply is owed")?
                .to_owned();
            println!("sent as #{}; @{handle} owes a reply on task {task}", sent["seq"]);
            let mut typed = false;
            loop {
                let frame = tokio::select! {
                    frame = ws.next() => frame,
                    // Ctrl-C asks the agent to stop, and the wait goes on for its reply. A second one leaves.
                    _ = tokio::signal::ctrl_c() => {
                        call(http.post(format!("{url}/v1/tasks/{task}/stop")).bearer_auth(token).json(&json!({}))).await?;
                        continue;
                    }
                };
                let Some(frame) = frame else { break };
                let Ok(e) = serde_json::from_str::<Value>(frame?.to_text()?) else { continue };
                if e["task"] != task.as_str() {
                    continue;
                }
                match e["kind"].as_str() {
                    Some("task.started") => println!("#{} started", e["seq"]),
                    Some("task.stop") => {
                        println!("{}#{} asked to stop", if std::mem::take(&mut typed) { "\n" } else { "" }, e["seq"])
                    }
                    Some("step") => println!("#{} step {}", e["seq"], shown(&e["body"].to_string())),
                    Some("delta") => {
                        print!("{}", shown(e["body"]["text"].as_str().unwrap_or_default()));
                        std::io::stdout().flush()?;
                        typed = true;
                    }
                    Some("message") => {
                        if typed {
                            println!();
                        }
                        println!(
                            "#{} @{handle}{}: {}",
                            e["seq"],
                            if e["body"]["stopped"] == true { " (stopped)" } else { "" },
                            shown(e["body"]["text"].as_str().unwrap_or_default())
                        );
                        break;
                    }
                    _ => {}
                }
            }
        }
        "tokens" => {
            let holder = if take_flag(&mut args, "--runner") { runner_token } else { token };
            let list = call(http.get(format!("{url}/v1/tokens")).bearer_auth(holder)).await?;
            for t in list["tokens"].as_array().into_iter().flatten() {
                let state = t["state"].as_str().unwrap_or_default();
                let when = if state == "revoked" {
                    format!("revoked {}", day(&t["revoked_at"]))
                } else {
                    format!("{} {}", if state == "expired" { "expired" } else { "expires" }, day(&t["expires_at"]))
                };
                let label = t["label"].as_str().filter(|l| !l.is_empty()).map(|l| format!("  {l}")).unwrap_or_default();
                let ends = t["last_six"].as_str().map(|l| format!("  …{l}")).unwrap_or_default();
                println!(
                    "{}  {state:<7}  {when}{ends}{label}{}",
                    t["id"].as_str().unwrap_or_default(),
                    if t["current"] == true { "  (this one)" } else { "" }
                );
            }
        }
        "token" => match args.first().map(String::as_str) {
            Some("new") => {
                let label = take(&mut args, "--label").unwrap_or_default();
                let days: Option<i64> =
                    take(&mut args, "--days").map(|d| d.parse()).transpose().context("--days takes a number")?;
                let t = call(
                    http.post(format!("{url}/v1/tokens"))
                        .bearer_auth(token)
                        .json(&json!({"label": label, "days": days})),
                )
                .await?;
                // A token made here is for somewhere else, so it is shown once. Nothing keeps it.
                println!("{}", t["token"].as_str().unwrap_or_default());
                eprintln!(
                    "token {}, good until {}; it is not saved anywhere. A script uses it with HARBOR_TOKEN set to it and HARBOR_URL to {url}",
                    t["id"].as_str().unwrap_or_default(),
                    day(&t["expires_at"])
                );
            }
            Some("revoke") => {
                let holder = if take_flag(&mut args, "--runner") { runner_token } else { token };
                let id = args.get(1).context("harbor token revoke <id> [--runner]")?;
                let t = call(http.post(format!("{url}/v1/tokens/{id}/revoke")).bearer_auth(holder).json(&json!({})))
                    .await?;
                println!("token {id} revoked {}", day(&t["revoked_at"]));
            }
            _ => bail!("harbor token new [--label L] [--days N] | harbor token revoke <id> [--runner]"),
        },
        "rotate" => {
            if !from_folder {
                bail!(
                    "`harbor rotate` is for the tokens in a folder's .harbor.json. For a new one of your own, `harbor logout` and `harbor login`"
                );
            }
            let days: Option<i64> =
                take(&mut args, "--days").map(|d| d.parse()).transpose().context("--days takes a number")?;
            let revoke = async |with: &str, id: &str| {
                call(http.post(format!("{url}/v1/tokens/{id}/revoke")).bearer_auth(with).json(&json!({}))).await
            };
            // New tokens are saved before the old ones are revoked, so a failure on the way leaves a file that works.
            let mut next = saved.clone();
            // The new tokens: (key, secret, id, expires_at, the id of the one it replaces).
            let mut made: Vec<(&str, String, String, Value, String)> = Vec::new();
            let all_made: Result<()> = async {
                for key in ["person_token", "runner_token"] {
                    let current = saved[key].as_str().unwrap_or_default();
                    let me = call(http.get(format!("{url}/v1/me")).bearer_auth(current))
                        .await
                        .with_context(|| format!("the {key} in .harbor.json"))?;
                    let new = call(
                        http.post(format!("{url}/v1/tokens"))
                            .bearer_auth(current)
                            .json(&json!({"label": "harbor rotate", "days": days})),
                    )
                    .await?;
                    next[key] = new["token"].clone();
                    made.push((
                        key,
                        new["token"].as_str().unwrap_or_default().to_owned(),
                        new["id"].as_str().unwrap_or_default().to_owned(),
                        new["expires_at"].clone(),
                        me["token"]["id"].as_str().unwrap_or_default().to_owned(),
                    ));
                }
                save(&next)
            }
            .await;
            if let Err(e) = all_made {
                // Nothing was saved, so a token made on the way is held by no one. Each is revoked, with itself.
                let mut left = Vec::new();
                for (_, secret, id, ..) in &made {
                    if revoke(secret, id).await.is_err() {
                        left.push(id.as_str());
                    }
                }
                let kept = if left.is_empty() {
                    String::new()
                } else {
                    format!(
                        " A new token could not be taken back and is still active; revoke it by id: {}.",
                        left.join(", ")
                    )
                };
                return Err(e.context(format!(
                    "nothing was rotated: .harbor.json and the tokens in it are as they were.{kept}"
                )));
            }
            for (key, secret, _, until, old) in &made {
                revoke(secret, old).await.with_context(|| format!("the new tokens are saved in .harbor.json and work, but the old {key}, {old}, could not be revoked; do it with `harbor token revoke {old}{}`", if *key == "runner_token" { " --runner" } else { "" }))?;
                println!(
                    "{}: new token saved to .harbor.json, good until {}; the old one, {old}, is revoked",
                    key.trim_end_matches("_token"),
                    day(until)
                );
            }
            println!("a runner or an editor that is running signs in again with the new token");
        }
        "invite" if args.first().map(String::as_str) == Some("revoke") => {
            let id = args.get(1).context("harbor invite revoke <id>")?;
            let i =
                call(http.post(format!("{url}/v1/invites/{id}/revoke")).bearer_auth(token).json(&json!({}))).await?;
            println!("the invite for {} is revoked", i["email"].as_str().unwrap_or_default());
        }
        "invite" => {
            let role = if take_flag(&mut args, "--admin") { "admin" } else { "member" };
            let days: Option<i64> =
                take(&mut args, "--days").map(|d| d.parse()).transpose().context("--days takes a number")?;
            // Signed in through Harbor's site, which mails invites, as the app has it do.
            let me = match saved["site"].as_str() {
                Some(_) => call(http.get(format!("{url}/v1/me")).bearer_auth(token)).await?,
                None => Value::Null,
            };
            let site = saved["site"].as_str().map(|site| (site, me["org_slug"].as_str().unwrap_or_default()));
            let email = args.first().context("harbor invite <email> [--admin] [--days N]")?;
            println!(
                "invited {email} as {}: {}",
                if role == "admin" { "an admin" } else { "a member" },
                invite(&http, url, token, email, role, days, site).await?
            );
        }
        "invites" => {
            let list = call(http.get(format!("{url}/v1/invites")).bearer_auth(token)).await?;
            for i in list["invites"].as_array().into_iter().flatten() {
                let state = i["state"].as_str().unwrap_or_default();
                let when = if state == "open" { format!("until {}", day(&i["expires_at"])) } else { String::new() };
                println!(
                    "{}  {state:<8}  {:<6}  {}  {when}",
                    i["id"].as_str().unwrap_or_default(),
                    i["role"].as_str().unwrap_or_default(),
                    i["email"].as_str().unwrap_or_default()
                );
            }
        }
        "people" => {
            let list = call(http.get(format!("{url}/v1/people")).bearer_auth(token)).await?;
            for p in list["people"].as_array().into_iter().flatten() {
                let removed = if p["removed_at"].is_string() {
                    format!("  removed {}", day(&p["removed_at"]))
                } else {
                    String::new()
                };
                println!(
                    "@{:<32}  {:<6}  {}{removed}",
                    p["handle"].as_str().unwrap_or_default(),
                    p["role"].as_str().unwrap_or_default(),
                    p["email"].as_str().unwrap_or("")
                );
            }
        }
        "role" => {
            let [handle, role] = args.as_slice() else { bail!("harbor role <handle> admin|member") };
            let id = id_of(handle).await?;
            call(http.put(format!("{url}/v1/people/{id}/role")).bearer_auth(token).json(&json!({"role": role})))
                .await?;
            println!("@{handle} is now {}", if role == "admin" { "an admin" } else { "a member" });
        }
        "remove" => {
            let handle = args.first().context("harbor remove <handle>")?;
            let id = id_of(handle).await?;
            call(http.post(format!("{url}/v1/people/{id}/remove")).bearer_auth(token).json(&json!({}))).await?;
            println!("@{handle} is removed from the space; their tokens no longer work");
        }
        _ => bail!("there is no command `{cmd}`. `harbor help` lists them"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use harbor_sdk::commands::{Owner, of};

    /// The words matched on above and a person's words in the list are the same ones: a word in one alone would be
    /// listed and do nothing, or be written and never reached.
    #[test]
    fn every_word_of_a_persons_is_done_here_and_no_other() {
        let source = include_str!("person.rs").split("#[cfg(test)]").next().unwrap();
        let mut done: Vec<&str> = source
            .lines()
            .filter_map(|l| l.strip_prefix("        \"").or_else(|| l.strip_prefix("    if cmd == \"")))
            .filter(|l| l.contains("=>") || l.ends_with("\" {"))
            .filter_map(|l| l.split('"').next())
            .collect();
        done.sort_unstable();
        done.dedup();
        let mut listed: Vec<_> = of(Owner::Person).collect();
        listed.sort_unstable();
        assert_eq!(done, listed);
    }
}
