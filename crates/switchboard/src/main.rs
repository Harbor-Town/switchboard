//! The switchboard server, and a few commands for whoever runs it (src/commands.rs). Settings come from the environment:
//!   DATABASE_URL      Postgres to use (default: the `just db` container). TLS is used when Postgres offers it, and
//!                     its certificate is then checked; `?sslmode=require` refuses a Postgres without it, and
//!                     `?sslmode=disable` never asks (see src/postgres.rs)
//!   SB_DATABASE_CA    a file of certificate authorities, as PEM, trusted for Postgres's certificate as well as the
//!                     system's (default: none). For a Postgres signed by an authority of its own, as RDS is
//!   SB_LISTEN         address to listen on (default 127.0.0.1:4600)
//!   SB_ADMIN_TOKEN    the token that may create orgs, people and runners (default "dev-admin", for local use only)
//!   SB_POOL           database connections to keep (default 16)
//!   SB_RATE_PERSON    requests one person can make, as <per second>/<burst> or off (default 10/50)
//!   SB_RATE_RUNNER    requests one runner can make, for all its agents (default 200/1000)
//!   SB_RATE_ADMIN     wrong admin tokens from one address (default 1/20). Behind a proxy every caller has the proxy's,
//!                     unless the proxy is in SB_TRUSTED_PROXIES.
//!   SB_TRUSTED_PROXIES  proxies in front of this server, as addresses or blocks such as 172.16.0.0/12, separated by
//!                     commas (default: none). Their X-Forwarded-For says who the caller is; from anyone else it is not
//!                     read. Name only proxies that add to that header, or anyone can say they are anyone.
//!   SB_STREAMS        streams one caller can hold open (default 20)
//!   SB_OIDC_ISSUER    the OpenID Connect issuer whose ID tokens sign people in (default: none, and people join and
//!                     sign in by an invite's code)
//!   SB_OIDC_AUDIENCE  what an ID token's `aud` must contain: the client id the issuer gave the apps. Needed with an issuer.
//!   SB_OIDC_AMR       if set, an ID token's `amr` must contain it, such as `otp`
//!   SB_OIDC_EMAIL_VERIFIED  `assumed`: an ID token that does not say whether its email is verified is believed, as
//!                     one that says it is. For a company's own directory that leaves the word out, as Okta does.
//!                     One that says the email is not verified is refused all the same (default: it must say so)
//!   SB_OIDC_SESSION   how long the issuer's word for someone is good for: `30m`, `1h`, `7d` (default: off). When it is
//!                     up their tokens stop until their app shows a fresh ID token, so someone the issuer no longer
//!                     signs in is out within this long, and so is everyone while the issuer cannot be reached.
//!                     `off`, or unset: the issuer is asked at sign-in and never again. Set it once the apps in
//!                     use can show a fresh ID token; one that cannot is signed out each time.
//!   SB_OIDC_RUNNER_SESSION  the same for a person's runners, which work while they are away (default: 24h, or
//!                     SB_OIDC_SESSION if that is longer)
//!   SB_OIDC_JOIN      the id or the slug of an org that everyone the issuer signs in may join, as a member and with no invite
//!                     (default: none). For an issuer that is a company's own and signs in only those it chose for
//!                     Harbor: at one where anyone can have an account, anyone could join
//!   SB_METRICS        an address to serve `GET /metrics` on, for whoever runs this server to watch it, such as
//!                     127.0.0.1:4601 (default: none, and it is not served). It needs no token, so give it an address
//!                     only your monitoring reaches, never the one people do
//!   SB_LOG            `json`: each line the server logs is one JSON object, with `timestamp`, `level` and `message`.
//!                     A request the server failed is logged with its `request_id`. For a log collector. (default:
//!                     `text`, a line for a person to read). RUST_LOG says how much is logged, as `info` or `debug`
//!   SB_AUDIT_STDOUT   `on`: every entry of the audit log is also printed, one JSON object a line with `target` as
//!                     `audit`, for a log collector that reads the server's output (default: off)
//!   SB_AUDIT_WEBHOOK  an address every entry of the audit log is posted to, as a JSON array of the same objects, in
//!                     order and until it takes them (default: none). For a company's own SIEM or log service
//!   SB_AUDIT_WEBHOOK_HEADERS  headers sent with each post, one `Name: value` a line, such as the key it asks for
//!   SB_AUDIT_KEEP     audit entries older than this are deleted, once every place above has them: `400d` (default:
//!                     all are kept)
//!   SB_TELEMETRY      `on`: once a day a usage report goes to the server's makers: its version, its system and a
//!                     few rough counts, under a random id; never a name, an email, a message or an address
//!                     (default: off). `switchboard telemetry show` prints the report; docs/telemetry.md
//!   SB_TELEMETRY_URL  where usage reports are posted (default: https://telemetry.harbor.town/v1/report)
//!   SB_ALLOWED_ORIGINS  web origins whose pages may call this server from a browser, separated by commas (default: none)
//!   SB_CONNECTION_ORIGINS  origins a connection may be asked at, separated by commas (default: none, and none is asked)

use switchboard::limit::{Limits, Net, Rate};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| matches!(a.as_str(), "--help" | "-h" | "help")) {
        println!("{}", switchboard::commands::USAGE);
        return Ok(());
    }
    if args.first().is_some_and(|a| a == "--version") {
        println!("switchboard {} (protocol {})", harbor_sdk::VERSION, harbor_sdk::PROTOCOL);
        return Ok(());
    }
    let logs = tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into()));
    match std::env::var("SB_LOG").ok().as_deref().map(str::trim) {
        None | Some("" | "text") => logs.init(),
        // One object a line, a line's own fields beside its message. What a request's span holds (its id) is under
        // `span`.
        Some("json") => logs.json().flatten_event(true).with_current_span(true).with_span_list(false).init(),
        Some(other) => anyhow::bail!("SB_LOG: `{other}` is neither `text` nor `json`"),
    }
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.into());
    let d = Limits::default();
    let rate = |k: &str, d: Option<Rate>| match std::env::var(k) {
        Ok(v) => Rate::parse(&v).map_err(|e| anyhow::anyhow!("{k}: {e}")),
        Err(_) => Ok(d),
    };
    let set = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let email_assumed = match set("SB_OIDC_EMAIL_VERIFIED").as_deref() {
        None => false,
        Some("assumed") => true,
        Some(other) => anyhow::bail!("SB_OIDC_EMAIL_VERIFIED: `{other}` is not `assumed`, the one thing it can say"),
    };
    let oidc = match (set("SB_OIDC_ISSUER"), set("SB_OIDC_AUDIENCE")) {
        (Some(issuer), Some(audience)) => Some(switchboard::OidcConfig {
            issuer,
            audience,
            amr: set("SB_OIDC_AMR"),
            email_assumed,
            everyone_joins: set("SB_OIDC_JOIN").map(|s| s.trim().to_owned()),
            sessions: switchboard::oidc::Sessions::parse(
                set("SB_OIDC_SESSION").as_deref(),
                set("SB_OIDC_RUNNER_SESSION").as_deref(),
            )
            .map_err(|e| anyhow::anyhow!(e))?,
        }),
        (None, None) if email_assumed => {
            anyhow::bail!("SB_OIDC_EMAIL_VERIFIED is about an issuer's tokens: set SB_OIDC_ISSUER too, or unset it")
        }
        (None, None) if set("SB_OIDC_SESSION").is_some() || set("SB_OIDC_RUNNER_SESSION").is_some() => {
            anyhow::bail!(
                "SB_OIDC_SESSION is about how long an issuer's word is good for: set SB_OIDC_ISSUER too, or unset it"
            )
        }
        (None, None) if set("SB_OIDC_JOIN").is_some() => {
            anyhow::bail!("SB_OIDC_JOIN is about who an issuer signs in: set SB_OIDC_ISSUER too, or unset it")
        }
        (None, None) => None,
        _ => anyhow::bail!("SB_OIDC_ISSUER and SB_OIDC_AUDIENCE go together: set both or neither"),
    };
    let mut cfg = switchboard::Config {
        oidc,
        allowed_origins: env("SB_ALLOWED_ORIGINS", "")
            .split(',')
            .map(|o| o.trim().trim_end_matches('/').to_owned())
            .filter(|o| !o.is_empty())
            .collect(),
        connection_origins: env("SB_CONNECTION_ORIGINS", "")
            .split(',')
            .map(|o| o.trim().trim_end_matches('/').to_owned())
            .filter(|o| !o.is_empty())
            .collect(),
        database_url: env("DATABASE_URL", "postgres://harbor:harbor@127.0.0.1:54329/switchboard"),
        database_tls: match set("SB_DATABASE_CA") {
            Some(file) => switchboard::postgres::Tls::trusting(file.as_ref())
                .map_err(|e| anyhow::anyhow!("SB_DATABASE_CA: {e:#}"))?,
            None => switchboard::postgres::Tls::system(),
        },
        // Listened on only by a server: a command run beside one must not ask for its address.
        metrics: None,
        audit: switchboard::audit_out::Out {
            stdout: match set("SB_AUDIT_STDOUT").as_deref().map(str::trim) {
                None | Some("off") => false,
                Some("on") => true,
                Some(other) => anyhow::bail!("SB_AUDIT_STDOUT: `{other}` is neither `on` nor `off`"),
            },
            webhook: match (set("SB_AUDIT_WEBHOOK"), set("SB_AUDIT_WEBHOOK_HEADERS")) {
                (Some(url), headers) => Some(
                    switchboard::audit_out::Webhook::parse(&url, headers.as_deref()).map_err(|e| anyhow::anyhow!(e))?,
                ),
                (None, Some(_)) => anyhow::bail!(
                    "SB_AUDIT_WEBHOOK_HEADERS is about the address the audit log is posted to: set SB_AUDIT_WEBHOOK \
                     too, or unset it"
                ),
                (None, None) => None,
            },
            keep: set("SB_AUDIT_KEEP")
                .map(|s| switchboard::audit_out::keep(&s))
                .transpose()
                .map_err(|e| anyhow::anyhow!(e))?,
            ..Default::default()
        },
        telemetry: switchboard::telemetry::Usage {
            on: match set("SB_TELEMETRY").as_deref().map(str::trim) {
                None | Some("off") => false,
                Some("on") => true,
                Some(other) => anyhow::bail!("SB_TELEMETRY: `{other}` is neither `on` nor `off`"),
            },
            url: match set("SB_TELEMETRY_URL") {
                Some(url) => {
                    switchboard::telemetry::address(&url).map_err(|e| anyhow::anyhow!("SB_TELEMETRY_URL: {e}"))?
                }
                None => switchboard::telemetry::Usage::default().url,
            },
            ..Default::default()
        },
        admin_token: env("SB_ADMIN_TOKEN", "dev-admin"),
        pool: env("SB_POOL", "16").parse()?,
        limits: Limits {
            person: rate("SB_RATE_PERSON", d.person)?,
            runner: rate("SB_RATE_RUNNER", d.runner)?,
            wrong_admin: rate("SB_RATE_ADMIN", d.wrong_admin)?,
            streams: env("SB_STREAMS", &d.streams.to_string()).parse()?,
            ping: d.ping,
            proxies: Net::parse_list(&env("SB_TRUSTED_PROXIES", ""))
                .map_err(|e| anyhow::anyhow!("SB_TRUSTED_PROXIES: {e}"))?,
        },
    };
    if !args.is_empty() {
        // An export of nothing prints nothing, not an empty line.
        let said = switchboard::commands::run(args, &cfg).await?;
        if !said.is_empty() {
            println!("{said}");
        }
        return Ok(());
    }
    let address = env("SB_LISTEN", "127.0.0.1:4600");
    if let Some(metrics) = set("SB_METRICS") {
        let metrics = metrics.trim();
        anyhow::ensure!(
            metrics != address.trim(),
            "SB_METRICS is the address in SB_LISTEN ({metrics}): metrics need one of their own, which only your \
             monitoring reaches"
        );
        let listener = std::net::TcpListener::bind(metrics)
            .map_err(|e| anyhow::anyhow!("SB_METRICS: cannot listen on {metrics}: {e}"))?;
        cfg.metrics = Some(listener);
    }
    let listener = tokio::net::TcpListener::bind(&address)
        .await
        .map_err(|e| anyhow::anyhow!("SB_LISTEN: cannot listen on {address}: {e}"))?;
    tracing::info!(
        "switchboard {} (protocol {}) listening on http://{}",
        harbor_sdk::VERSION,
        harbor_sdk::PROTOCOL,
        listener.local_addr()?
    );
    switchboard::serve(listener, cfg).await
}
