//! A switchboard for another repo's tests, as a program: the same one `testing::TestServer` starts, on an empty
//! database of its own, for a test that talks to it over HTTP alone and so needs none of this crate compiled into it.
//!
//! It prints one line of JSON, `{"url": ..., "admin_token": ...}`, once it is listening, and runs until its standard
//! input closes, when it stops and drops its database. A test holds the input open for as long as it needs the server.
//!
//! `--oidc` also starts the test issuer (`issuer::Issuer`) and has the switchboard trust it, for the app ID
//! `issuer::AUDIENCE`. The line then names it too, as `"issuer"`. Its codes are made as `issuer::code` makes them.
//!
//! Postgres comes from SB_TEST_POSTGRES, as for every test (default: the `just db` container).

use std::io::Read;
use switchboard::issuer::{AUDIENCE, Issuer};
use switchboard::testing::TestServer;

#[tokio::main]
async fn main() {
    let oidc = match std::env::args().nth(1).as_deref() {
        None => false,
        Some("--oidc") => true,
        Some(other) => {
            eprintln!("test-switchboard: unknown argument {other} (the one there is: --oidc)");
            std::process::exit(2);
        }
    };
    let issuer = oidc.then(Issuer::start);
    let server = match &issuer {
        Some(issuer) => TestServer::with_oidc(&issuer.url, AUDIENCE, None, &[]).await,
        None => TestServer::start().await,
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
