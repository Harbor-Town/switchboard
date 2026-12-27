//! `harbor acp`: Harbor as an agent in an editor, as whoever is signed in here. The editor starts it and talks to it on
//! stdin and stdout, so nothing else may be printed there.

use anyhow::{Context, Result, bail};
use harbor_acp::Settings;
use serde_json::Value;

use crate::person::take;
use crate::seat;

const USAGE: &str = "harbor acp [--agent <agent>] [--config <file>]\n       started by an editor that speaks the Agent Client Protocol. Without --agent each chat picks its agent";

pub async fn acp(mut args: Vec<String>, here: bool) -> Result<()> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let given = args.clone();
    let agent = take(&mut args, "--agent");
    let config = take(&mut args, "--config").or(here.then(|| seat::LOCAL.to_owned()));
    if !args.is_empty() || ["--agent", "--config"].iter().any(|f| given.last().is_some_and(|a| a == f)) {
        bail!("{USAGE}");
    }
    let agent = agent.or(std::env::var("HARBOR_AGENT").ok().filter(|a| !a.is_empty()));
    // Asked when a chat opens and not before, so someone who signs in after the editor started need not restart it.
    harbor_acp::serve(|| {
        // Never the folder's `.harbor.json` unasked: an editor starts this in whatever folder is open. One that is asked
        // for says both where and with which token, so no other token goes to an address it names.
        let (seat, renew) = match &config {
            Some(file) => {
                let read = || Ok(serde_json::from_str::<Value>(&std::fs::read_to_string(file)?)?);
                let saved = read().map_err(|e: anyhow::Error| e.context(file.clone()))?;
                (saved, format!("Put a new one in {file}, as `harbor rotate` does, and send the prompt again."))
            }
            None => {
                let Some(person) = seat::person()? else { bail!("you are not signed in. Run `harbor login`") };
                let how = if std::env::var_os("HARBOR_TOKEN").is_some_and(|t| !t.is_empty()) {
                    "Put a new one in HARBOR_TOKEN"
                } else {
                    "Run `harbor login`"
                };
                (person, format!("{how}, then start Harbor in the editor again."))
            }
        };
        let text = |key: &str| seat[key].as_str().map(str::to_owned);
        let missing = |key| format!("{} has no {key}", config.as_deref().unwrap_or("the sign-in"));
        Ok(Settings {
            url: text("url").with_context(|| missing("url"))?,
            token: text("person_token").with_context(|| missing("person_token"))?,
            agent: agent.clone().or(config.as_ref().and(text("agent"))),
            saved: config.as_ref().map(Into::into),
            prove: "Run `harbor login`, then start Harbor in the editor again.".into(),
            renew,
        })
    })
    .await
}
