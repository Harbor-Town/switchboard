//! `harbor try`: half an hour with an agent on a computer of its own, for someone new to Harbor. They confirm their email
//! in the browser, Harbor's site lends them the computer, and they talk to the agent here. What was made is a real
//! organization, which stays theirs if they keep it.
//!
//! The site says how the trial stands and what its agent runs on. Here it is only asked for and shown.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use harbor_sdk::signin::{Answer, For, SITE, answer, machine, sign_in, who};
use harbor_sdk::{Client, secret};
use serde_json::{Value, json};

use crate::person::take_flag;
use crate::seat;

const FOR_TRIAL: For = For {
    what: "To start your free trial",
    again: "harbor try",
    otherwise: "",
    page: "trial",
    refused: "there is no free trial to have right now. The page in your browser says more",
};

/// How often the site is asked how the trial stands.
const PAUSE: Duration = if cfg!(debug_assertions) { Duration::from_millis(200) } else { Duration::from_secs(10) };
/// How long a computer is waited for. It takes about a minute, and one that fails is followed by another.
const PATIENCE: Duration = Duration::from_secs(10 * 60);
/// With so many minutes left, that is said.
const SAID_AT: [u64; 5] = [20, 10, 5, 2, 1];

fn site() -> String {
    std::env::var("HARBOR_SITE").unwrap_or_else(|_| SITE.into()).trim_end_matches('/').to_owned()
}

/// Ask the site about the trial of whoever holds this token: how it stands, or with `begin` to begin it.
async fn asked(http: &reqwest::Client, token: &str, begin: bool) -> Result<(u16, Value)> {
    let at = format!("{}/api/trial", site());
    // What is made for it takes the site a while.
    let r = if begin {
        http.post(at).timeout(Duration::from_secs(90))
    } else {
        http.get(at).timeout(PAUSE.max(PATIENCE / 60))
    };
    answer(r.bearer_auth(token), "Harbor").await
}

fn why(said: &Value) -> &str {
    said["message"].as_str().or(said["statusMessage"].as_str()).unwrap_or("it did not say why")
}

/// Have the site begin the trial, or go on with it: asked until there is an organization, and with `running`, until its
/// computer runs.
async fn begun(http: &reqwest::Client, token: &str, running: bool) -> Result<Value> {
    let since = Instant::now();
    let mut told = false;
    loop {
        let (status, said) = asked(http, token, true).await.unwrap_or((502, Value::Null));
        match (status, said["state"].as_str()) {
            (200..=299, Some("starting" | "restoring")) if running => {}
            (200..=299, Some(_)) => return Ok(said),
            // Being begun by another, no computer ready yet, or a hiccup: asked again.
            (409 | 429 | 500..=599, _) => {
                if status == 503 && !std::mem::replace(&mut told, true) {
                    println!("{} This goes on by itself; Ctrl-C stops waiting.", why(&said));
                }
            }
            _ => bail!("{}", why(&said)),
        }
        if since.elapsed() > PATIENCE {
            bail!("your computer did not start. Nothing of your trial is used up: run `harbor try` again in a while");
        }
        tokio::time::sleep(PAUSE.min(Duration::from_secs(3))).await;
    }
}

/// The agent on the trial's computer, made if there is none. Its id.
async fn agent(api: &Client, trial: &Value) -> Result<String> {
    let runner = &trial["runner"];
    let dir = api.get("/v1/directory").await.map_err(seat::explained)?;
    let had = dir["actors"].as_array().into_iter().flatten().find(|a| a["kind"] == "agent" && a["runner"] == *runner);
    let made = match had {
        Some(a) => a.clone(),
        None => {
            let its = &trial["agent"];
            let new = json!({"handle": "harbor", "name": "Harbor", "runner": runner, "harness": its["harness"], "model": its["model"]});
            api.post("/v1/agents", &new).await.map_err(seat::explained)?
        }
    };
    Ok(made["id"].as_str().context("the switchboard did not say which agent that is")?.to_owned())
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
    let before = seat::signed_in().unwrap_or_default();
    if let Some(p) = &before
        && p["trial"] != true
    {
        bail!(
            "you are signed in to Harbor already, as @{} in {}. The free trial is for someone new to it. `harbor agents` lists your agents",
            p["person"].as_str().unwrap_or_default(),
            p["org"].as_str().unwrap_or_default()
        );
    }
    let token = match before {
        Some(p) => p["person_token"].as_str().unwrap_or_default().to_owned(),
        None => begin(&http, no_browser).await?,
    };
    println!("Starting your computer...");
    let trial = begun(&http, &token, true).await?;
    let mut clock = Clock::new(http, token.clone(), &trial);
    if let Some(over) = clock.over() {
        println!("{over}");
        return Ok(());
    }
    let url = trial["organization"]["url"].as_str().context("Harbor did not say where its switchboard is")?;
    let api = Client::new(url, &token, None);
    let id = agent(&api, &trial).await?;
    println!(
        "\nReady. Your agent has a computer of its own: it can write and run code, install tools and use the web.\nTry: make a small web page about tide pools, and tell me how you did it"
    );
    crate::talk::talk(&api, &id, Some(&mut clock)).await
}

/// Sign them in, have the trial begun, and keep the sign-in as `harbor login` does. Gives the token.
async fn begin(http: &reqwest::Client, no_browser: bool) -> Result<String> {
    let site = site();
    let (status, config) = answer(http.get(format!("{site}/api/config")), "Harbor").await?;
    if config["trial"] != true {
        bail!("free trials of Harbor are not open right now");
    }
    let at = config["switchboard_url"]
        .as_str()
        .with_context(|| format!("{site} did not say where its switchboard is ({status})"))?
        .trim_end_matches('/')
        .to_owned();
    println!("Half an hour with an agent on a computer of its own. It is free, and nothing here needs a card.\n");
    let id_token = who(http, &at, no_browser, &FOR_TRIAL, false).await?;
    println!("Setting up...");
    let trial = begun(http, &id_token, false).await?;
    let org = trial["organization"]["id"].as_str().context("Harbor did not say which organization it made")?;
    let label = json!({"label": format!("harbor on {}", machine())});
    let got = match sign_in(http, &at, Some(&id_token), Some(org), label).await? {
        Answer::In(got) => got,
        Answer::Refused(status, why) => bail!("the switchboard would not sign you in: {status} {why}"),
        Answer::WhichOrg(_) | Answer::Handle { .. } => {
            bail!("the switchboard does not know your new organization yet. Run `harbor try` again")
        }
    };
    seat::keep(&at, &got, Some(&site), true, None).await?;
    Ok(got["token"].as_str().unwrap_or_default().to_owned())
}

/// What there is to say of the time while they talk.
pub enum Note {
    Say(String),
    /// It is over, and nothing answers any more.
    Over(String),
}

/// How the trial stands, asked of the site now and then. Between, this computer counts down by itself: what the site
/// says is how long is left, so neither clock need be right.
pub struct Clock {
    http: reqwest::Client,
    token: String,
    state: String,
    ends: Option<Instant>,
    /// The fewest minutes that were said to be left.
    said: u64,
    kept: bool,
}

impl Clock {
    fn new(http: reqwest::Client, token: String, trial: &Value) -> Self {
        let mut it =
            Self { http, token, state: String::new(), ends: None, said: u64::MAX, kept: trial["state"] == "kept" };
        it.heard(trial);
        it
    }

    fn heard(&mut self, trial: &Value) {
        if let Some(state) = trial["state"].as_str() {
            state.clone_into(&mut self.state);
            self.ends = trial["seconds_left"].as_u64().map(|s| Instant::now() + Duration::from_secs(s));
        }
    }

    fn over(&self) -> Option<String> {
        match self.state.as_str() {
            "saving" | "saved" => Some(format!(
                "\nYour half hour is over. Everything on the computer is saved for 7 days.\nTo get it back and keep it: {}/keep",
                site()
            )),
            "deleted" => Some("\nYour free trial is over, and what was made in it is deleted.".to_owned()),
            _ => None,
        }
    }

    fn note(&mut self) -> Option<Note> {
        if let Some(over) = self.over() {
            return Some(Note::Over(over));
        }
        if self.state == "kept" {
            return (!std::mem::replace(&mut self.kept, true))
                .then(|| Note::Say("Thank you. This computer and everything on it is yours to keep.".to_owned()));
        }
        let left = self.ends?.saturating_duration_since(Instant::now());
        let minutes = left.as_secs().div_ceil(60);
        // The first time however many there are, and then as each of these is passed.
        let next = SAID_AT.iter().copied().filter(|m| *m < self.said).max().unwrap_or(0);
        if minutes == 0 || (self.said != u64::MAX && minutes > next) {
            return None;
        }
        self.said = minutes;
        let s = if minutes == 1 { "" } else { "s" };
        Some(Note::Say(format!("({minutes} minute{s} left. To keep this computer: {}/keep)", site())))
    }

    /// Waits until there is something to say.
    pub async fn next(&mut self) -> Note {
        loop {
            if let Some(note) = self.note() {
                return note;
            }
            tokio::time::sleep(PAUSE).await;
            // One that is not answered is asked again: the trial goes on whether or not the site can say so.
            if let Ok((200, said)) = asked(&self.http, &self.token, false).await {
                self.heard(&said);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn the_time_left_is_said_at_first_and_as_it_runs_out() {
        let trial = |state: &str, left: u64| json!({"state": state, "seconds_left": left});
        let mut clock = Clock::new(reqwest::Client::new(), String::new(), &trial("running", 1800));
        let mut said = Vec::new();
        for left in [1800, 1500, 1199, 1100, 599, 40, 30, 0] {
            clock.heard(&trial("running", left));
            if let Some(Note::Say(it)) = clock.note() {
                said.push(it.split(" left").next().unwrap().to_owned());
            }
        }
        assert_eq!(said, ["(30 minutes", "(20 minutes", "(10 minutes", "(1 minute"]);
        clock.heard(&trial("kept", 0));
        assert!(matches!(clock.note(), Some(Note::Say(it)) if it.contains("yours to keep")));
        assert!(clock.note().is_none(), "it is said once");
        clock.heard(&trial("saving", 0));
        assert!(matches!(clock.note(), Some(Note::Over(it)) if it.contains("/keep")));
    }
}
