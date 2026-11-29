//! The switchboard server. Settings come from the environment:
//!   DATABASE_URL      Postgres to use (default: the `just db` container)
//!   SB_LISTEN         address to listen on (default 127.0.0.1:4600)
//!   SB_ADMIN_TOKEN    the token that may create orgs, people and runners (default "dev-admin", for local use only)
//!   SB_POOL           database connections to keep (default 16)
//!   SB_RATE_PERSON    requests one person can make, as <per second>/<burst> or off (default 10/50)
//!   SB_RATE_RUNNER    requests one runner can make, for all its agents (default 200/1000)
//!   SB_RATE_ADMIN     wrong admin tokens from one address (default 1/20). Behind a proxy every caller has the proxy's.
//!   SB_STREAMS        streams one caller can hold open (default 20)

use switchboard::limit::{Limits, Rate};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into())).init();
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.into());
    let d = Limits::default();
    let rate = |k: &str, d: Option<Rate>| match std::env::var(k) {
        Ok(v) => Rate::parse(&v).map_err(|e| anyhow::anyhow!("{k}: {e}")),
        Err(_) => Ok(d),
    };
    let cfg = switchboard::Config {
        database_url: env("DATABASE_URL", "postgres://harbor:harbor@127.0.0.1:54329/switchboard"),
        admin_token: env("SB_ADMIN_TOKEN", "dev-admin"),
        pool: env("SB_POOL", "16").parse()?,
        limits: Limits {
            person: rate("SB_RATE_PERSON", d.person)?,
            runner: rate("SB_RATE_RUNNER", d.runner)?,
            wrong_admin: rate("SB_RATE_ADMIN", d.wrong_admin)?,
            streams: env("SB_STREAMS", &d.streams.to_string()).parse()?,
            ping: d.ping,
        },
    };
    let listener = tokio::net::TcpListener::bind(env("SB_LISTEN", "127.0.0.1:4600")).await?;
    tracing::info!("switchboard listening on http://{}", listener.local_addr()?);
    switchboard::serve(listener, cfg).await
}
