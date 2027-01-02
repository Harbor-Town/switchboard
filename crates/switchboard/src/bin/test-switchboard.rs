//! A switchboard for another repo's tests, as a program: the same one `testing::TestServer` starts, on an empty
//! database of its own, for a test that talks to it over HTTP alone and so needs none of this crate compiled into it.
//!
//! It prints one line of JSON, `{"url": ..., "admin_token": ...}`, once it is listening, and runs until its standard
//! input closes, when it stops and drops its database. A test holds the input open for as long as it needs the server.
//! A line `lapse` on that input makes it as if the issuer last vouched for everyone two days ago.
//!
//! `--runner-rate <per second>/<burst>` holds each runner to that rate; there are no limits otherwise.
//! `--calls <origin>` lets it call connections there.
//!
//! `--oidc` also starts the test issuer (`issuer::Issuer`) and has the switchboard trust it, for the app ID
//! `issuer::AUDIENCE`. The line then names it too, as `"issuer"`. Its codes are made as `issuer::code` makes them, and
//! its `/test/token` and `/test/approve` do for a test in another process what `Issuer::token` and `approve` do.
//!
//! `--sessions` is `--oidc` on a server that asks for the issuer's word again: every hour for a person, every day
//! for their runners.
//!
//! Postgres comes from SB_TEST_POSTGRES, as for every test (default: the `just test-db` container).

use std::time::Duration;

use switchboard::issuer::{AUDIENCE, Issuer};
use switchboard::limit::{Limits, Rate};
use switchboard::oidc::Sessions;
use switchboard::testing::TestServer;

#[tokio::main]
async fn main() {
    let (mut oidc, mut sessions, mut limits, mut calls) = (false, None, Limits::off(), None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--oidc" => oidc = true,
            "--sessions" => {
                oidc = true;
                sessions = Some(Sessions { people: Duration::from_secs(3600), runners: Duration::from_secs(86_400) });
            }
            "--runner-rate" => match args.next().as_deref().map(Rate::parse) {
                Some(Ok(rate @ Some(_))) => limits.runner = rate,
                _ => fail("--runner-rate takes <per second>/<burst>, such as 2/8"),
            },
            "--calls" => match args.next() {
                Some(origin) => calls = Some(origin),
                None => fail("--calls takes an origin, such as http://127.0.0.1:4700"),
            },
            other => {
                fail(&format!("unknown argument {other} (there are --oidc, --sessions, --runner-rate and --calls)"))
            }
        }
    }
    let issuer = oidc.then(Issuer::start);
    let server = match &issuer {
        Some(issuer) => {
            let oidc = switchboard::OidcConfig {
                issuer: issuer.url.clone(),
                audience: AUDIENCE.into(),
                amr: None,
                email_assumed: false,
                everyone_joins: None,
                sessions,
            };
            TestServer::trusting(oidc, &[]).await
        }
        None => match &calls {
            Some(origin) => TestServer::asking(&[origin]).await,
            None => TestServer::with_limits(limits).await,
        },
    };
    let mut said = serde_json::json!({"url": server.url(), "admin_token": switchboard::testing::ADMIN_TOKEN});
    if let Some(issuer) = &issuer {
        said["issuer"] = issuer.url.clone().into();
    }
    println!("{said}");
    // Standard input is read on a thread: it blocks.
    let (tx, mut lines) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    while let Some(line) = lines.recv().await {
        match line.trim() {
            "lapse" => server.vouched("2 days").await,
            "" => {}
            other => eprintln!("test-switchboard: unknown line {other:?} (there is lapse)"),
        }
    }
    drop(server);
    drop(issuer);
}

fn fail(why: &str) -> ! {
    eprintln!("test-switchboard: {why}");
    std::process::exit(2);
}
