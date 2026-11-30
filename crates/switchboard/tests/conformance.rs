//! The conformance suite in `crates/conformance`, run against this crate: each case on a server of its own.
//!
//! These are the protocol's tests. The other files here test what only this server does: its database, its limits,
//! more than one instance, and its command line.

use switchboard::testing::TestServer;

fn main() {
    let args = libtest_mimic::Arguments::from_args();
    let trials = switchboard_conformance::trials(|| {
        Box::pin(async {
            let server = TestServer::start().await;
            (server.target(), server)
        })
    });
    libtest_mimic::run(&args, trials).exit();
}
