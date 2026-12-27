//! `harbor acp`: Harbor as an agent in an editor, as whoever is signed in here. The editor starts it and talks to it on
//! stdin and stdout, so nothing else may be printed there.

use anyhow::{Result, bail};
use harbor_acp::Settings;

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
    // Asked when a chat opens and not before, so someone who signs in after the editor started need not restart it.
    harbor_acp::serve(|| {
        if let Some(file) = &config {
            let flags = ["--config", file].into_iter().chain(agent.iter().flat_map(|a| ["--agent", a]));
            return harbor_acp::settings(&flags.map(str::to_owned).collect::<Vec<_>>());
        }
        // Never the folder's `.harbor.json` unasked: an editor starts this in whatever folder is open.
        let Some(person) = seat::person()? else { bail!("you are not signed in. Run `harbor login`") };
        let text = |key: &str| person[key].as_str().unwrap_or_default().to_owned();
        Ok(Settings {
            url: text("url"),
            token: text("person_token"),
            agent: agent.clone().or(std::env::var("HARBOR_AGENT").ok().filter(|a| !a.is_empty())),
            saved: None,
            renew: "Run `harbor login`, then start Harbor in the editor again.".into(),
        })
    })
    .await
}
