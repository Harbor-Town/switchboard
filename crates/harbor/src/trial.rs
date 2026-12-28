//! `harbor try`: half an hour with an agent on a computer of its own, for someone new to Harbor. They confirm their email
//! in the browser, Harbor's site lends them the computer, and they talk to the agent here. What was made is a real
//! organization, which stays theirs if they keep it.
//!
//! The site says how the trial stands and what its agent runs on. Here it is only asked for and shown.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use harbor_sdk::signin::{Answer, For, SITE, answer, machine, sign_in, site_may_ask, who};
use harbor_sdk::{Client, Error, secret};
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
/// How long the site is tried when it does not answer.
const TRIES: Duration = Duration::from_secs(45);
/// With so many minutes left, that is said.
const SAID_AT: [u64; 5] = [20, 10, 5, 2, 1];

fn site() -> String {
    std::env::var("HARBOR_SITE").unwrap_or_else(|_| SITE.into()).trim_end_matches('/').to_owned()
}

/// Ask the site about the trial of whoever holds this token: how it stands, or with `begin` to begin it.
async fn asked(http: &reqwest::Client, site: &str, token: &str, begin: bool) -> Result<(u16, Value)> {
    let at = format!("{site}/api/trial");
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

/// What came of asking the site to begin a trial, or to go on with one.
enum Begun {
    Yes(Value),
    /// The site does not know this sign-in any more.
    SignedOut,
    /// It has no trial for them.
    None,
}

/// Whether what was saved is on its way back, as they paid after their time was up.
fn comes_back(trial: &Value) -> bool {
    matches!(trial["state"].as_str(), Some("saving" | "saved")) && trial["paid"] == true
}

/// Have the site begin the trial, or go on with it: asked until there is an organization, and with `running`, until its
/// computer runs.
async fn begun(http: &reqwest::Client, site: &str, token: &str, running: bool) -> Result<Begun> {
    // Since when it starts, and since when nothing sensible is answered.
    let (mut starts, mut fails) = (None, None);
    let mut told = "";
    let mut tell = |what: &'static str| {
        if std::mem::replace(&mut told, what) != what {
            println!("{what}");
        }
    };
    loop {
        let got = asked(http, site, token, true).await;
        let mut pause = PAUSE.min(Duration::from_secs(3));
        let trouble = match got {
            Ok((200..=299, said)) => {
                fails = None;
                match said["state"].as_str() {
                    _ if running && comes_back(&said) => {
                        tell("You paid, and your computer is being brought back. This goes on by itself once it is.");
                        (pause, starts) = (PAUSE, None);
                    }
                    Some("waiting") if running => {
                        tell("No computer is free just now. This goes on by itself once one is; Ctrl-C stops waiting.");
                        (pause, starts) = (PAUSE, None);
                    }
                    Some("starting" | "restoring") if running => {
                        tell("Starting your computer...");
                        if starts.get_or_insert_with(Instant::now).elapsed() > PATIENCE {
                            bail!(
                                "your computer is not there yet. Run `harbor try` again in a while: it goes on from here"
                            );
                        }
                    }
                    _ => return Ok(Begun::Yes(said)),
                }
                None
            }
            Ok((401, _)) => return Ok(Begun::SignedOut),
            Ok((404, _)) => return Ok(Begun::None),
            // Being begun by another, or a hiccup: asked again.
            Ok((409 | 429 | 500..=599, said)) => Some(why(&said).to_owned()),
            Ok((_, said)) => bail!("{}", why(&said)),
            Err(e) => Some(format!("{e:#}")),
        };
        if let Some(trouble) = trouble {
            if fails.get_or_insert_with(Instant::now).elapsed() > TRIES {
                bail!("{trouble}. Run `harbor try` again in a while: it goes on from here");
            }
            tell("Harbor does not answer yet. Trying again...");
        }
        tokio::time::sleep(pause).await;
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
            // One they made elsewhere may be called so already.
            let mut handles = ["harbor", "harbor-cloud", "harbor-trial"].into_iter();
            loop {
                let handle =
                    handles.next().context("there are agents called harbor already. Rename one, and run this again")?;
                let new = json!({"handle": handle, "name": "Harbor", "runner": runner, "harness": its["harness"], "model": its["model"]});
                match api.post("/v1/agents", &new).await {
                    Err(Error::Status(409, _)) => {}
                    made => break made.map_err(seat::explained)?,
                }
            }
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
    let before = seat::signed_in()?;
    let mut going = None;
    if let Some(p) = &before {
        let text = |key: &str| p[key].as_str().unwrap_or_default();
        let already = || {
            anyhow::anyhow!(
                "you are signed in to Harbor already, as @{} in {}. The free trial is for someone new to it. `harbor agents` lists your agents",
                text("person"),
                text("org")
            )
        };
        let ended = match p["site"].as_str() {
            // A trial's, or somebody's who has none: that is the site's to say, however they signed in.
            Some(site) => match begun(&http, site, text("person_token"), true).await? {
                Begun::Yes(trial) => {
                    going = Some(trial);
                    false
                }
                Begun::SignedOut => true,
                Begun::None => return Err(already()),
            },
            // On a switchboard of their own. One that no longer works is signed in over, as `harbor login` does.
            None => {
                let me = Client::new(text("url"), text("person_token"), None).get("/v1/me").await;
                matches!(me, Err(Error::Refused(_) | Error::Waiting(_)))
            }
        };
        if ended {
            println!("Your sign-in has ended, so sign in once more.\n");
        } else if going.is_none() {
            return Err(already());
        }
    }
    let (seat, trial) = match (before, going) {
        (Some(seat), Some(trial)) => (seat, trial),
        (before, _) => {
            begin(&http, no_browser, before).await?;
            let seat = seat::signed_in()?.context("the sign-in was not kept")?;
            let token = seat["person_token"].as_str().unwrap_or_default();
            let Begun::Yes(trial) = begun(&http, &site_of(&seat), token, true).await? else {
                bail!("Harbor does not know your sign-in yet. Run `harbor try` again");
            };
            (seat, trial)
        }
    };
    // Each where it was kept to be, whatever is said since.
    let token = seat["person_token"].as_str().unwrap_or_default().to_owned();
    let api = Client::new(seat["url"].as_str().unwrap_or_default(), &token, None);
    let mut clock = Clock::new(http, site_of(&seat), token, &trial);
    if let Some(over) = clock.over() {
        println!("{over}");
        return Ok(());
    }
    let id = agent(&api, &trial).await?;
    println!(
        "\nReady. Your agent has a computer of its own: it can write and run code, install tools and use the web.\nTry: make a small web page about tide pools, and tell me how you did it"
    );
    crate::talk::talk(&api, &id, Some(&mut clock)).await
}

/// The site a trial's sign-in went through.
fn site_of(seat: &Value) -> String {
    seat["site"].as_str().map_or_else(site, str::to_owned)
}

/// Sign them in, have their organization made, and keep the sign-in as `harbor login` does, in place of `before`. That
/// comes first: a computer can be waited for longer than an ID token is good.
async fn begin(http: &reqwest::Client, no_browser: bool, before: Option<Value>) -> Result<()> {
    let site = site();
    let (status, config) = answer(http.get(format!("{site}/api/config")), "Harbor").await?;
    if config["trial"] != true {
        if before.is_some() {
            bail!("no new free trials begin right now. To go on with yours, run `harbor login`, and then `harbor try`");
        }
        bail!("free trials of Harbor are not open right now");
    }
    let at = config["switchboard_url"]
        .as_str()
        .with_context(|| format!("{site} did not say where its switchboard is ({status})"))?
        .trim_end_matches('/')
        .to_owned();
    site_may_ask(&site, &at)?;
    println!("Half an hour with an agent on a computer of its own. It is free, and nothing here needs a card.\n");
    let id_token = who(http, &at, no_browser, &FOR_TRIAL, false).await?;
    println!("Setting up...");
    let trial = match begun(http, &site, &id_token, false).await? {
        Begun::Yes(trial) => trial,
        Begun::SignedOut => bail!("Harbor did not take your sign-in. Run `harbor try` again"),
        Begun::None => bail!("there is no free trial for this account. Run `harbor login` if you have Harbor already"),
    };
    let org = trial["organization"]["id"].as_str().context("Harbor did not say which organization it made")?;
    let label = json!({"label": format!("harbor on {}", machine())});
    let got = match sign_in(http, &at, Some(&id_token), Some(org), label).await? {
        Answer::In(got) => got,
        Answer::Refused(status, why) => bail!("the switchboard would not sign you in: {status} {why}"),
        Answer::WhichOrg(_) | Answer::Handle { .. } => {
            bail!("the switchboard does not know your new organization yet. Run `harbor try` again")
        }
    };
    seat::keep(&at, &got, Some(&site), before).await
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
    site: String,
    token: String,
    state: String,
    ends: Option<Instant>,
    /// The fewest minutes that were said to be left.
    said: u64,
    kept: bool,
    paid: bool,
    /// Once it is over, for how many seconds what was made is saved.
    saved: Option<u64>,
}

impl Clock {
    fn new(http: reqwest::Client, site: String, token: String, trial: &Value) -> Self {
        let mut it = Self {
            http,
            site,
            token,
            state: String::new(),
            ends: None,
            said: u64::MAX,
            kept: trial["state"] == "kept",
            paid: false,
            saved: None,
        };
        it.heard(trial);
        it
    }

    fn heard(&mut self, trial: &Value) {
        if let Some(state) = trial["state"].as_str() {
            state.clone_into(&mut self.state);
            self.paid = trial["paid"] == true;
            self.saved = trial["saved_seconds"].as_u64();
            self.ends = trial["seconds_left"].as_u64().map(|s| Instant::now() + Duration::from_secs(s));
        }
    }

    fn over(&self) -> Option<String> {
        match self.state.as_str() {
            "saving" | "saved" if self.paid => {
                Some("\nThank you. Your computer is being brought back. Run `harbor try` again to go on.".to_owned())
            }
            "saving" | "saved" => Some(format!(
                "\nYour half hour is over. Everything on the computer is saved{}.\nTo get it back and keep it: {}/keep",
                match self.saved.map(|s| s.div_ceil(86_400)) {
                    Some(1) => " for one more day".to_owned(),
                    Some(days) => format!(" for {days} days"),
                    None => String::new(),
                },
                self.site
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
        Some(Note::Say(format!("({minutes} minute{s} left. To keep this computer: {}/keep)", self.site)))
    }

    /// Waits until there is something to say.
    pub async fn next(&mut self) -> Note {
        loop {
            if let Some(note) = self.note() {
                return note;
            }
            tokio::time::sleep(PAUSE).await;
            // One that is not answered is asked again: the trial goes on whether or not the site can say so.
            if let Ok((200, said)) = asked(&self.http, &self.site, &self.token, false).await {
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
        let mut clock =
            Clock::new(reqwest::Client::new(), "https://harbor.town".into(), String::new(), &trial("running", 1800));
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
        for (paid, left, says) in
            [(false, 500_000, "for 6 days"), (false, 9, "for one more day"), (true, 9, "Thank you")]
        {
            clock.heard(&json!({"state": "saved", "paid": paid, "saved_seconds": left}));
            assert!(matches!(clock.note(), Some(Note::Over(it)) if it.contains(says) && it.contains("/keep") != paid));
        }
    }
}
