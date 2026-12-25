//! harbor-bridge: carry a person's messages between a chat app and the agents they own in Harbor.
//!
//!   harbor-bridge --url <switchboard> --deliver <the app's address> [--limit 4000]
//!   harbor-bridge --url <switchboard> --slack
//!   harbor-bridge --url <switchboard> --discord
//!   harbor-bridge --url <switchboard> --teams
//!
//! and for any: [--state harbor-bridge.json], and for all but Discord: [--listen 127.0.0.1:4610]
//!
//! With `--deliver` the app is reached by signed HTTP (see webhook.rs for the two bodies and the signature). With
//! `--slack` it is a Slack app (see slack.rs for what the app needs), whose events come to `/slack/events` here. With
//! `--discord` it is a Discord bot (see discord.rs), which this connects out to: nothing has to reach it. With
//! `--teams` it is a Microsoft Teams bot (see teams.rs), whose messages come to `/teams/messages` here.
//! Secrets are read from the environment, never from the command line, where other programs on the machine could
//! read them:
//!
//!   HARBOR_BRIDGE_TOKEN   the bridge's token, shown once when an admin makes the bridge (`POST /v1/bridges`)
//!   HARBOR_BRIDGE_SECRET  with --deliver: what the bridge and the app sign with, at least 32 bytes
//!   SLACK_BOT_TOKEN       with --slack: the Slack app's bot token, `xoxb-...`
//!   SLACK_SIGNING_SECRET  with --slack: the Slack app's signing secret
//!   DISCORD_BOT_TOKEN     with --discord: the bot's token
//!   TEAMS_APP_ID          with --teams: the bot's Microsoft App ID
//!   TEAMS_APP_PASSWORD    with --teams: the client secret that goes with it
//!   TEAMS_TENANT_ID       with --teams: the Entra tenant the bot and its people are in
//!
//! Where it listens, it is on this machine alone unless told otherwise: put it behind whatever serves HTTPS for the app to reach.

use std::sync::Arc;

use anyhow::{Context, bail};
use harbor_bridge::discord::{self, Discord};
use harbor_bridge::slack::{self, Signing, Slack};
use harbor_bridge::teams::{self, Proof, Teams};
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
             harbor-bridge --url <switchboard> --teams\n\
             and for any: [--state harbor-bridge.json], and for all but Discord: [--listen 127.0.0.1:4610]\n\
             with HARBOR_BRIDGE_TOKEN in the environment, and HARBOR_BRIDGE_SECRET with --deliver,\n\
             SLACK_BOT_TOKEN and SLACK_SIGNING_SECRET with --slack, DISCORD_BOT_TOKEN with --discord,\n\
             or TEAMS_APP_ID, TEAMS_APP_PASSWORD and TEAMS_TENANT_ID with --teams"
        );
        return Ok(());
    }
    let url = take(&mut args, "--url")?
        .or_else(|| std::env::var("HARBOR_URL").ok())
        .context("say where the switchboard is: --url")?;
    let mut chosen = |flag: &str| args.iter().position(|a| a == flag).map(|at| args.remove(at)).is_some();
    let (slack, discord, teams) = (chosen("--slack"), chosen("--discord"), chosen("--teams"));
    let deliver = take(&mut args, "--deliver")?;
    let listen = take(&mut args, "--listen")?;
    let state = take(&mut args, "--state")?.unwrap_or_else(|| "harbor-bridge.json".into());
    let limit = take(&mut args, "--limit")?;
    if let Some(unknown) = args.first() {
        bail!("{unknown} is not something harbor-bridge takes: see --help");
    }
    if [slack, discord, teams, deliver.is_some()].into_iter().filter(|chosen| *chosen).count() != 1 {
        bail!("say where the app is, one of --deliver, --slack, --discord and --teams: a bridge carries one app");
    }
    if limit.is_some() && deliver.is_none() {
        bail!("--limit goes with --deliver: how much the others take is known");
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
    if teams {
        let (id, tenant) = (secret("TEAMS_APP_ID")?, secret("TEAMS_TENANT_ID")?);
        // Microsoft would sign the bot in by the tenant's domain too, and then no message would be from that tenant.
        for (variable, value) in [("TEAMS_APP_ID", &id), ("TEAMS_TENANT_ID", &tenant)] {
            if value.len() != 36 || !value.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit()) {
                bail!("{variable} is an id, as in 01234567-89ab-cdef-0123-456789abcdef, and not a name or a domain");
            }
        }
        let app = Teams::new(&id, &secret("TEAMS_APP_PASSWORD")?, &tenant, state.clone());
        match app.sign_in().await {
            Ok(()) => {}
            Err(Failed::Never(why)) => bail!("the bot could not sign in with what TEAMS_* say: {why}"),
            // Microsoft could not say. It is asked again when there is something to send.
            Err(Failed::Later { why, .. }) => eprintln!("harbor-bridge: {why}"),
        }
        let bridge = Arc::new(Bridge::new(&url, &token, app, state, Settings::default()));
        let proof = Proof::new(&id, system_clock());
        proof.read().await;
        let door = teams::router(bridge.clone(), proof);
        return carry(bridge, door, &listen, &format!("{url} to the Teams of tenant {tenant}")).await;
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
