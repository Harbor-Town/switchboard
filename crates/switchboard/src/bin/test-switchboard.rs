//! A switchboard for another repo's tests, as a program: the same one `testing::TestServer` starts, on an empty
//! database of its own, for a test that talks to it over HTTP alone and so needs none of this crate compiled into it.
//!
//! It prints one line of JSON, `{"url": ..., "admin_token": ...}`, once it is listening, and runs until its standard
//! input closes, when it stops and drops its database. A test holds the input open for as long as it needs the server.
//!
//! `--runner-rate <per second>/<burst>` holds each runner to that rate; there are no limits otherwise.
//!
//! `--oidc` also starts the test issuer (`issuer::Issuer`) and has the switchboard trust it, for the app ID
//! `issuer::AUDIENCE`. The line then names it too, as `"issuer"`. Its codes are made as `issuer::code` makes them, and
//! its `/test/token` and `/test/approve` do for a test in another process what `Issuer::token` and `approve` do.
//!
//! Postgres comes from SB_TEST_POSTGRES, as for every test (default: the `just test-db` container).

use std::io::Read;
use switchboard::issuer::{AUDIENCE, Issuer};
use switchboard::limit::{Limits, Rate};
use switchboard::testing::TestServer;

#[tokio::main]
async fn main() {
    let (mut oidc, mut limits) = (false, Limits::off());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--oidc" => oidc = true,
            "--runner-rate" => match args.next().as_deref().map(Rate::parse) {
                Some(Ok(rate @ Some(_))) => limits.runner = rate,
                _ => fail("--runner-rate takes <per second>/<burst>, such as 2/8"),
            },
            other => fail(&format!("unknown argument {other} (there are --oidc and --runner-rate)")),
        }
    }
    let issuer = oidc.then(Issuer::start);
    let server = match &issuer {
        Some(issuer) => TestServer::with_oidc(&issuer.url, AUDIENCE, None, &[]).await,
        None => TestServer::with_limits(limits).await,
    };
    let mut said = serde_json::json!({"url": server.url(), "admin_token": switchboard::testing::ADMIN_TOKEN});
    if let Some(issuer) = &issuer {
        said["issuer"] = issuer.url.clone().into();
    }
    println!("{said}");
    // Standard input is read on a thread: it blocks, and the server's own runtime is not this one.
    tokio::task::spawn_blocking(|| {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
    })
    .await
    .unwrap();
    drop(server);
    drop(issuer);
}

fn fail(why: &str) -> ! {
    eprintln!("test-switchboard: {why}");
    std::process::exit(2);
}
