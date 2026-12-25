//! harbor-bridge: carry a person's messages between a chat app and the agents they own in Harbor.
//!
//!   harbor-bridge --url <switchboard> --deliver <the app's address> [--limit 4000]
//!   harbor-bridge --url <switchboard> --slack
//!   harbor-bridge --url <switchboard> --discord
//!
//! and for any: [--state harbor-bridge.json], and for all but Discord: [--listen 127.0.0.1:4610]
//!
//! With `--deliver` the app is reached by signed HTTP (see webhook.rs for the two bodies and the signature). With
//! `--slack` it is a Slack app (see slack.rs for what the app needs), whose events come to `/slack/events` here. With
//! `--discord` it is a Discord bot (see discord.rs), which this connects out to: nothing has to reach it.
//! Secrets are read from the environment, never from the command line, where other programs on the machine could
//! read them:
//!
//!   HARBOR_BRIDGE_TOKEN   the bridge's token, shown once when an admin makes the bridge (`POST /v1/bridges`)
//!   HARBOR_BRIDGE_SECRET  with --deliver: what the bridge and the app sign with, at least 32 bytes
//!   SLACK_BOT_TOKEN       with --slack: the Slack app's bot token, `xoxb-...`
//!   SLACK_SIGNING_SECRET  with --slack: the Slack app's signing secret
//!   DISCORD_BOT_TOKEN     with --discord: the bot's token
//!
//! Where it listens, it is on this machine alone unless told otherwise: put it behind whatever serves HTTPS for the app to reach.

use std::sync::Arc;

use anyhow::{Context, bail};
use harbor_bridge::discord::{self, Discord};
use harbor_bridge::slack::{self, Signing, Slack};
use harbor_bridge::webhook::{self, Signer, Webhook, system_clock};
use harbor_bridge::{Adapter, Bridge, Failed, Settings, State};

/// The value after `flag`, taken out of `args`.
fn take(args: &mut Vec<String>, flag: &str) -> anyhow::Result<Option<String>> {
    let Some(at) = args.iter().position(|a| a == flag) else { return Ok(None) };
    if at + 1 >= args.len() {
        bail!("{flag} needs a value");
    }
    args.remove(at);
    Ok(Some(args.remove(at)))
}

fn secret(variable: &str) -> anyhow::Result<String> {
    std::env::var(variable).ok().filter(|v| !v.is_empty()).with_context(|| format!("set {variable}"))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "harbor-bridge --url <switchboard> --deliver <the app's address> [--limit 4000]\n\
             harbor-bridge --url <switchboard> --slack\n\
             harbor-bridge --url <switchboard> --discord\n\
             and for any: [--state harbor-bridge.json], and for all but Discord: [--listen 127.0.0.1:4610]\n\
             with HARBOR_BRIDGE_TOKEN in the environment, and HARBOR_BRIDGE_SECRET with --deliver,\n\
             SLACK_BOT_TOKEN and SLACK_SIGNING_SECRET with --slack, or DISCORD_BOT_TOKEN with --discord"
        );
        return Ok(());
    }
    let url = take(&mut args, "--url")?
        .or_else(|| std::env::var("HARBOR_URL").ok())
        .context("say where the switchboard is: --url")?;
    let mut chosen = |flag: &str| args.iter().position(|a| a == flag).map(|at| args.remove(at)).is_some();
    let (slack, discord) = (chosen("--slack"), chosen("--discord"));
    let deliver = take(&mut args, "--deliver")?;
    let listen = take(&mut args, "--listen")?;
    let state = take(&mut args, "--state")?.unwrap_or_else(|| "harbor-bridge.json".into());
    let limit = take(&mut args, "--limit")?;
    if let Some(unknown) = args.first() {
        bail!("{unknown} is not something harbor-bridge takes: see --help");
    }
    if [slack, discord, deliver.is_some()].into_iter().filter(|chosen| *chosen).count() != 1 {
        bail!("say where the app is, one of --deliver, --slack and --discord: a bridge carries one app");
    }
    if limit.is_some() && deliver.is_none() {
        bail!("--limit goes with --deliver: how much Slack or Discord takes is known");
    }
    if discord && listen.is_some() {
        bail!("--listen does not go with --discord: this connects to Discord, and nothing connects to it");
    }
    let listen = listen.unwrap_or_else(|| "127.0.0.1:4610".into());
    let token = secret("HARBOR_BRIDGE_TOKEN")?;
    let state = State::load(state.into()).context("the state file could not be read")?;
    if slack {
        let app = Slack::new(&secret("SLACK_BOT_TOKEN")?);
        let team = match app.sign_in().await {
            Ok(team) => team,
            Err(Failed::Later { why, .. } | Failed::Never(why)) => {
                bail!("Slack did not say which workspace SLACK_BOT_TOKEN is of: {why}")
            }
        };
        let signing = Signing::new(secret("SLACK_SIGNING_SECRET")?.as_bytes(), system_clock());
        let bridge = Arc::new(Bridge::new(&url, &token, app, state, Settings::default()));
        let door = slack::router(bridge.clone(), signing);
        return carry(bridge, door, &listen, &format!("{url} to the Slack workspace {team}")).await;
    }
    if discord {
        let app = Discord::new(&secret("DISCORD_BOT_TOKEN")?);
        match app.sign_in().await {
            Ok(()) => {}
            Err(Failed::Never(why)) => bail!("DISCORD_BOT_TOKEN was not taken: {why}"),
            // Discord could not say. It is asked again for as long as it takes.
            Err(Failed::Later { why, .. }) => eprintln!("harbor-bridge: {why}"),
        }
        let bridge = Arc::new(Bridge::new(&url, &token, app, state, Settings::default()));
        eprintln!("harbor-bridge: carrying {url} to Discord");
        tokio::select! {
            stopped = discord::listen(bridge.clone()) => bail!("{stopped}"),
            refused = bridge.run() => bail!("{refused}: make a new bridge in Harbor and start this with its token"),
        }
    }
    let deliver = deliver.context("say where the app takes messages: --deliver")?;
    let limit: usize = match limit {
        Some(limit) => limit.parse().ok().filter(|l| *l > 0).context("--limit is a number of characters")?,
        None => 4000,
    };
    let shared = secret("HARBOR_BRIDGE_SECRET")?;
    if shared.len() < 32 {
        bail!(
            "HARBOR_BRIDGE_SECRET is shorter than 32 bytes: anyone who guesses it can write as the people linked here"
        );
    }
    let signer = Signer::new(shared.as_bytes(), system_clock());
    let app = Webhook::new(&deliver, signer.clone(), limit);
    let bridge = Arc::new(Bridge::new(&url, &token, app, state, Settings::default()));
    let door = webhook::router(bridge.clone(), signer);
    carry(bridge, door, &listen, &format!("{url} to {deliver}")).await
}

/// Listen at `door` for what the app sends and follow Harbor's log for what goes to it, until one of the two stops.
async fn carry<A: Adapter>(
    bridge: Arc<Bridge<A>>,
    door: axum::Router,
    listen: &str,
    carrying: &str,
) -> anyhow::Result<()> {
    let listener =
        tokio::net::TcpListener::bind(listen).await.with_context(|| format!("could not listen on {listen}"))?;
    eprintln!("harbor-bridge: listening on {listen}, carrying {carrying}");
    tokio::select! {
        stopped = axum::serve(listener, door) => stopped.context("the listener stopped"),
        refused = bridge.run() => bail!("{refused}: make a new bridge in Harbor and start this with its token"),
    }
}
