//! `harbor try`: an agent on a computer of Harbor's, for someone new to it. They confirm their email in the browser,
//! Harbor's site lends them the computer, and they talk to the agent here.
//!
//! What a trial is, and every word about it, is the site's. It answers with what to do `next` (`wait`, `talk` or `over`),
//! what to `say`, and in how many seconds to ask `again`. A switchboard has no part in it.
//!
//! Once they have paid, the site has `keys` in its answer: the providers whose key the agent can run on from then on, each
//! with the harness and the model that go with it. They are asked for one here, once each time, until their agent is on it.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use harbor_sdk::signin::{Answer, For, answer, machine, sign_in, who};
use harbor_sdk::{Client, Error, secret, shown};
use serde_json::{Value, json};

use crate::org::send_key;
use crate::person::take_flag;
use crate::seat;
use crate::talk::{Interrupts, Lines};

const FOR_TRIAL: For = For {
    what: "To start your free trial",
    again: "harbor try",
    otherwise: "",
    page: "trial",
    refused: "there is no free trial to have right now. The page in your browser says more",
};

/// How long the site is tried when it does not answer, or only with trouble. An answer that hangs can make it longer.
const TRIES: Duration = Duration::from_secs(45);

/// When to ask the site again. However it answers, it is not asked without a pause, nor forgotten.
fn pause(again: Option<u64>) -> Duration {
    if cfg!(debug_assertions) {
        return Duration::from_millis(200);
    }
    Duration::from_secs(again.unwrap_or(10).clamp(1, 60))
}

/// What the site has to say, for a terminal.
fn words(said: &Value) -> String {
    shown(said["say"].as_str().unwrap_or_default())
}

/// Ask the site about the trial of whoever holds this token: how it stands, or with `begin` to begin it.
async fn asked(http: &reqwest::Client, site: &str, token: &str, begin: bool) -> Result<(u16, Value)> {
    let at = format!("{site}/api/trial");
    // What is made for it takes the site a while.
    let (r, most) = if begin { (http.post(at), 90) } else { (http.get(at), 10) };
    answer(r.timeout(Duration::from_secs(most)).bearer_auth(token), "Harbor").await
}

fn why(said: &Value) -> &str {
    harbor_sdk::signin::said(said).unwrap_or("it did not say why")
}

/// What came of asking the site to begin a trial, or to go on with one.
enum Begun {
    Yes(Value),
    /// The site does not know this sign-in any more.
    SignedOut,
    /// It has no trial for them.
    None,
}

/// Have the site begin the trial, or go on with it: asked until there is an organization, and with `running`, until there
/// is no more to wait for.
async fn begun(http: &reqwest::Client, site: &str, token: &str, running: bool) -> Result<Begun> {
    // Since when nothing sensible is answered.
    let mut fails = None;
    let mut told = String::new();
    let mut tell = |what: String| {
        if !what.is_empty() && what != told {
            println!("{what}");
            told = what;
        }
    };
    loop {
        let now = Instant::now();
        let trouble = match asked(http, site, token, true).await {
            Ok((200..=299, said)) if said["next"].is_string() => {
                match said["next"].as_str() {
                    Some("wait") if running => {
                        fails = None;
                        tell(words(&said));
                        tokio::time::sleep(pause(said["again"].as_u64())).await;
                        continue;
                    }
                    Some("wait" | "talk" | "over") => return Ok(Begun::Yes(said)),
                    // What a later one may be told.
                    _ => bail!("{}\nThis `harbor` is too old to go on. Run `harbor update`", words(&said)),
                }
            }
            Ok((401, _)) => return Ok(Begun::SignedOut),
            Ok((404, _)) => return Ok(Begun::None),
            // Being begun by another, or a hiccup: asked again.
            Ok((200..=299 | 409 | 429 | 500..=599, said)) => why(&said).to_owned(),
            Ok((_, said)) => bail!("{}", why(&said)),
            Err(e) => format!("{e:#}"),
        };
        if fails.get_or_insert(now).elapsed() > TRIES {
            bail!("{}. Run `harbor try` again in a while: it goes on from here", trouble.trim_end_matches('.'));
        }
        tell("Harbor does not answer yet. Trying again...".to_owned());
        tokio::time::sleep(pause(Some(3))).await;
    }
}

/// The agent on the trial's computer, made if there is none. Its id.
async fn agent(api: &Client, trial: &Value) -> Result<String> {
    let runner = trial["runner"].as_str().context("Harbor did not say which computer it lends you")?;
    let dir = api.get("/v1/directory").await.map_err(seat::explained)?;
    let id = |a: &Value| a["id"].as_str().map(str::to_owned).context("the switchboard did not say which agent that is");
    let mut all = dir["actors"].as_array().into_iter().flatten();
    if let Some(had) = all.find(|a| a["kind"] == "agent" && a["runner"] == runner) {
        return id(had);
    }
    let its = &trial["agent"];
    // One they made elsewhere may be called so already.
    for handle in its["handles"].as_array().into_iter().flatten() {
        let new = json!({"handle": handle, "name": its["name"], "runner": runner, "harness": its["harness"], "model": its["model"]});
        match api.post("/v1/agents", &new).await {
            Err(Error::Status(409, _)) => {}
            made => return id(&made.map_err(seat::explained)?),
        }
    }
    bail!("every name for its agent is another agent's already. Rename one, and run this again")
}

/// `harbor try`.
pub async fn try_it(mut args: Vec<String>) -> Result<()> {
    let no_browser = take_flag(&mut args, "--no-browser");
    if !args.is_empty() {
        bail!("harbor try [--no-browser]");
    }
    if secret::inside() {
        bail!("this was started inside the agents' sandbox, where nobody signs in");
    }
    let http = harbor_sdk::tls::client();
    let before = seat::signed_in()?;
    let mut going = None;
    if let Some(p) = &before {
        let text = |key: &str| p[key].as_str().unwrap_or_default();
        let now = match p["site"].as_str() {
            // A trial's, or somebody's who has none: that is the site's to say, however they signed in.
            Some(site) => begun(&http, site, text("person_token"), true).await?,
            // On a switchboard of their own. One that no longer works is signed in over, as `harbor login` does.
            None => match Client::new(text("url"), text("person_token"), None).get("/v1/me").await {
                Err(Error::Refused(_) | Error::Waiting(_)) => Begun::SignedOut,
                _ => Begun::None,
            },
        };
        match now {
            Begun::Yes(trial) => going = Some(trial),
            Begun::SignedOut => println!("Your sign-in has ended, so sign in once more.\n"),
            Begun::None => bail!(
                "you are signed in to Harbor already, as @{} in {}. The free trial is for someone new to it. `harbor agents` lists your agents",
                text("person"),
                text("org")
            ),
        }
    }
    let (seat, trial) = match (before, going) {
        (Some(seat), Some(trial)) => (seat, trial),
        (before, _) => {
            if !begin(&http, no_browser, before).await? {
                return Ok(());
            }
            let seat = seat::signed_in()?.context("the sign-in was not kept")?;
            let text = |key: &str| seat[key].as_str().unwrap_or_default();
            let Begun::Yes(trial) = begun(&http, text("site"), text("person_token"), true).await? else {
                bail!("Harbor does not know your sign-in yet. Run `harbor try` again");
            };
            (seat, trial)
        }
    };
    // Each where it was kept to be, whatever is said since.
    let text = |key: &str| seat[key].as_str().unwrap_or_default();
    let api = Client::new(text("url"), text("person_token"), None);
    if trial["next"] == "over" {
        println!("\n{}", words(&trial));
        return Ok(());
    }
    let id = agent(&api, &trial).await?;
    println!("\n{}", shown(trial["opening"].as_str().unwrap_or("Ready.")));
    let mut notices = Notices {
        http,
        site: text("site").to_owned(),
        token: text("person_token").to_owned(),
        ask_at: tokio::time::Instant::now() + pause(trial["again"].as_u64()),
        heard: trial,
        told: String::new(),
        asked_key: false,
    };
    crate::talk::talk(&api, &id, Some(&mut notices)).await
}

/// Sign them in, have their organization made, and keep the sign-in as `harbor login` does, in place of `before`. That
/// comes first: a computer can be waited for longer than an ID token is good. False if it is over already, and that was said.
async fn begin(http: &reqwest::Client, no_browser: bool, before: Option<Value>) -> Result<bool> {
    let (site, config, at) = seat::hosted(http).await?;
    let offer = &config["trial"];
    if offer["open"] != true {
        bail!("{}", offer["say"].as_str().unwrap_or("free trials of Harbor are not open right now"));
    }
    println!("{}\n", words(offer));
    let id_token = who(http, &at, no_browser, &FOR_TRIAL, false).await?;
    println!("Setting up...");
    let trial = match begun(http, &site, &id_token, false).await? {
        Begun::Yes(trial) => trial,
        Begun::SignedOut => bail!("Harbor did not take your sign-in. Run `harbor try` again"),
        Begun::None => bail!("there is no free trial for this account. Run `harbor login` if you have Harbor already"),
    };
    if trial["next"] == "over" {
        println!("\n{}", words(&trial));
        return Ok(false);
    }
    let org = trial["organization"]["id"].as_str().context("Harbor did not say which space it made")?;
    let label = json!({"label": format!("harbor on {}", machine())});
    let got = match sign_in(http, &at, Some(&id_token), Some(org), label).await? {
        Answer::In(got) => got,
        Answer::Refused(status, why) => bail!("the switchboard would not sign you in: {status} {why}"),
        Answer::WhichOrg(_) | Answer::Handle { .. } => {
            bail!("the switchboard does not know your new space yet. Run `harbor try` again")
        }
    };
    seat::keep(&at, &got, Some(&site), before).await?;
    Ok(true)
}

/// Something the site has to say while they talk.
pub enum Note {
    Say(String),
    /// It is over, and nothing answers any more.
    Over(String),
    /// Their agent is to have a key of theirs (`own_key`). With the site's answer.
    Key(Value),
}

/// What the site has to say while they talk, asked for now and then.
pub struct Notices {
    http: reqwest::Client,
    site: String,
    token: String,
    /// When it is asked next. Kept here, as `next` is given up and called again with every line they type.
    ask_at: tokio::time::Instant,
    /// Its last answer.
    heard: Value,
    /// What was said last: the same is not said twice.
    told: String,
    /// They were asked for their key.
    asked_key: bool,
}

impl Notices {
    fn note(&mut self) -> Option<Note> {
        let words = words(&self.heard);
        if self.heard["next"] == "over" {
            return Some(Note::Over(format!("\n{words}")));
        }
        if !words.is_empty() && words != self.told {
            self.told.clone_from(&words);
            return Some(Note::Say(words));
        }
        if !self.asked_key && self.heard["keys"].is_object() {
            self.asked_key = true;
            return Some(Note::Key(self.heard.clone()));
        }
        None
    }

    /// Waits until there is something to say.
    pub async fn next(&mut self) -> Note {
        loop {
            if let Some(note) = self.note() {
                return note;
            }
            tokio::time::sleep_until(self.ask_at).await;
            // One that is not answered is asked again: the trial goes on whether or not the site can say so.
            let got = asked(&self.http, &self.site, &self.token, false).await;
            if let Ok((200, said)) = got
                && matches!(said["next"].as_str(), Some("talk" | "over"))
            {
                self.heard = said;
            }
            self.ask_at = tokio::time::Instant::now() + pause(self.heard["again"].as_u64());
        }
    }
}

/// Whether what was sent may have been done all the same: no answer to it came back.
fn unanswered(e: &anyhow::Error) -> bool {
    use harbor_sdk::Error::{Status, Transport};
    matches!(e.downcast_ref(), Some(Transport(_) | Status(502..=504, _)))
}

/// Ask for the key their agent runs on from now on: whose it is, and the key itself. It goes to their computer sealed, and
/// the agent is put on what goes with it. Somebody who wants to do it later is told how. False if they were typing something
/// else, and are to be asked after that.
pub async fn own_key(
    api: &Client,
    agent: &str,
    trial: &Value,
    lines: &mut Lines,
    ctrl_c: &mut Interrupts,
) -> Result<bool> {
    let keys = &trial["keys"];
    // One this `harbor` has no name for could not be kept.
    let choices: Vec<&Value> = keys["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["key"].as_str().is_some_and(harbor_sdk::keys::is_one) && c["title"].is_string())
        .collect();
    let dir = api.get("/v1/directory").await.map_err(seat::explained)?;
    let now = dir["actors"].as_array().into_iter().flatten().find(|a| a["id"] == agent);
    // The model a trial begins on may be another by now than when this one began.
    let lent = now.is_some_and(|a| {
        let begun_on = |m: &Value| *m == a["model"];
        a["harness"] == trial["agent"]["harness"]
            && (begun_on(&trial["agent"]["model"]) || keys["lent"].as_array().is_some_and(|l| l.iter().any(begun_on)))
    });
    // On something else already, which was their own doing, here or elsewhere.
    if !lent || choices.is_empty() {
        return Ok(true);
    }
    // What they typed meanwhile is for the agent, and no answer to this.
    if !lines.is_empty() {
        return Ok(false);
    }
    let title = |c: &Value| shown(c["title"].as_str().unwrap_or_default());
    println!("\n{}", shown(keys["say"].as_str().unwrap_or("Whose API key is your agent to run on?")));
    for (i, c) in choices.iter().enumerate() {
        println!("  {:>2}  {}", i + 1, title(c));
    }
    let later = || println!("{}", shown(keys["later"].as_str().unwrap_or("`harbor try` asks you again.")));
    let choice = loop {
        let Some(line) = answered("Its number, or Enter for later: ", lines, ctrl_c).await? else {
            later();
            return Ok(true);
        };
        match line.parse::<usize>().ok().and_then(|n| choices.get(n.checked_sub(1)?)) {
            Some(choice) => break *choice,
            // Not said back: it may be the key already.
            None => println!("Type a number from 1 to {}.", choices.len()),
        }
    };
    let name = choice["key"].as_str().unwrap_or_default();
    let (harness, model) =
        (choice["harness"].as_str().unwrap_or_default(), choice["model"].as_str().unwrap_or_default());
    let there = loop {
        let unseen = secret::Unseen::from_now();
        let hint = if cfg!(unix) { " (it is not shown)" } else { "" };
        let key = answered(&format!("Paste your {} API key{hint}: ", title(choice)), lines, ctrl_c).await;
        drop(unseen);
        println!();
        let Some(key) = key? else {
            later();
            return Ok(true);
        };
        let sent = async {
            let runners = api.get("/v1/runners").await.map_err(seat::explained)?;
            let computer = runners["runners"].as_array().into_iter().flatten().find(|r| r["id"] == trial["runner"]);
            send_key(api, computer.context("your computer is not in your space any more")?, name, Some(&key)).await
        };
        match sent.await {
            Ok(there) => break there,
            // It may have it all the same, and then runs nothing on the lent one: the agent is moved over either way.
            Err(e) if unanswered(&e) => {
                println!(
                    "Your computer did not say whether the key arrived. If your agent has none: harbor key set {name}"
                );
                break Value::Null;
            }
            Err(e) => println!("It did not arrive: {}. Try once more, or Enter for later.", shown(&format!("{e:#}"))),
        }
    };
    // The computer has the key, so the agent has to go with it, or it answers nothing. An empty model is the harness's own.
    let (to, path) = (json!({"harness": harness, "model": model}), format!("/v1/agents/{agent}"));
    let mut it = api.post(&path, &to).await;
    for _ in 0..3 {
        if it.is_ok() {
            break;
        }
        tokio::time::sleep(pause(Some(2))).await;
        it = api.post(&path, &to).await;
    }
    let handle = shown(now.and_then(|a| a["handle"].as_str()).unwrap_or_default());
    if let Err(e) = it {
        let model = if model.is_empty() { "\"\"" } else { model };
        bail!(
            "your computer has the key, but @{handle} is not on {} yet, and answers nothing until it is ({}). To put it there: harbor set {handle} --harness {} --model {}",
            title(choice),
            seat::explained(e),
            shown(harness),
            shown(model)
        );
    }
    if there["set_there"].as_array().is_some_and(|l| l.iter().any(|h| h == harness)) {
        println!(
            "Your computer has the key. @{handle} goes over to it, on {}, when your half hour is over.",
            title(choice)
        );
    } else {
        println!("@{handle} runs on {} from now on, with your key.", title(choice));
    }
    Ok(true)
}

/// Their answer, or None if they gave none: an empty line, Ctrl-C or Ctrl-D.
async fn answered(ask: &str, lines: &mut Lines, ctrl_c: &mut Interrupts) -> Result<Option<String>> {
    use std::io::Write;
    print!("{ask}");
    std::io::stdout().flush()?;
    let mut line = tokio::select! {
        line = lines.recv() => line,
        _ = ctrl_c.recv() => None,
    };
    // What was pasted with it is part of it, and nothing for the agent: a key can come with an empty line before or after.
    while line.is_some()
        && let Ok(Some(more)) = tokio::time::timeout(Duration::from_millis(40), lines.recv()).await
    {
        line = line.filter(|l| !l.trim().is_empty()).or(Some(more));
    }
    Ok(line.map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()))
}
