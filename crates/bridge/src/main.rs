//! harbor-bridge: carry a person's messages between a chat app and the agents they own in Harbor.
//!
//!   harbor-bridge --url <switchboard> --deliver <the app's address> [--listen 127.0.0.1:4610]
//!                 [--state harbor-bridge.json] [--limit 4000]
//!
//! The app is reached by signed HTTP (see webhook.rs for the two bodies and the signature). Two secrets are read
//! from the environment, never from the command line, where other programs on the machine could read them:
//!
//!   HARBOR_BRIDGE_TOKEN   the bridge's token, shown once when an admin makes the bridge (`POST /v1/bridges`)
//!   HARBOR_BRIDGE_SECRET  what the bridge and the app sign with, at least 32 bytes
//!
//! It listens on this machine alone unless told otherwise: put it behind whatever serves HTTPS for the app to reach.

use std::sync::Arc;

use anyhow::{Context, bail};
use harbor_bridge::webhook::{Signer, Webhook, router, system_clock};
use harbor_bridge::{Bridge, Settings, State};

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
            "harbor-bridge --url <switchboard> --deliver <the app's address> [--listen 127.0.0.1:4610] [--state harbor-bridge.json] [--limit 4000]\n\
             with HARBOR_BRIDGE_TOKEN and HARBOR_BRIDGE_SECRET in the environment"
        );
        return Ok(());
    }
    let url = take(&mut args, "--url")?
        .or_else(|| std::env::var("HARBOR_URL").ok())
        .context("say where the switchboard is: --url")?;
    let deliver = take(&mut args, "--deliver")?.context("say where the app takes messages: --deliver")?;
    let listen = take(&mut args, "--listen")?.unwrap_or_else(|| "127.0.0.1:4610".into());
    let state = take(&mut args, "--state")?.unwrap_or_else(|| "harbor-bridge.json".into());
    let limit: usize = match take(&mut args, "--limit")? {
        Some(limit) => limit.parse().ok().filter(|l| *l > 0).context("--limit is a number of characters")?,
        None => 4000,
    };
    if let Some(unknown) = args.first() {
        bail!("{unknown} is not something harbor-bridge takes: see --help");
    }
    let token = secret("HARBOR_BRIDGE_TOKEN")?;
    let shared = secret("HARBOR_BRIDGE_SECRET")?;
    if shared.len() < 32 {
        bail!(
            "HARBOR_BRIDGE_SECRET is shorter than 32 bytes: anyone who guesses it can write as the people linked here"
        );
    }
    let signer = Signer::new(shared.as_bytes(), system_clock());
    let state = State::load(state.into()).context("the state file could not be read")?;
    let app = Webhook::new(&deliver, signer.clone(), limit);
    let bridge = Arc::new(Bridge::new(&url, &token, app, state, Settings::default()));
    let listener =
        tokio::net::TcpListener::bind(&listen).await.with_context(|| format!("could not listen on {listen}"))?;
    eprintln!("harbor-bridge: listening on {listen}, carrying {url} to {deliver}");
    let door = axum::serve(listener, router(bridge.clone(), signer));
    tokio::select! {
        stopped = door => stopped.context("the listener stopped"),
        refused = bridge.run() => bail!("{refused}: make a new bridge in Harbor and start this with its token"),
    }
}
