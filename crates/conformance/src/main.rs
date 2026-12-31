//! `switchboard-conformance <url>`: check that the switchboard at `<url>` speaks the protocol.
//!
//! The server's admin token comes from SWITCHBOARD_ADMIN_TOKEN, never from a flag, since a command line is shown to
//! everyone on the machine. `<url>` can come from SWITCHBOARD_URL instead. Every other argument is the usual test
//! harness's: a name to run only the cases that contain it, `--list`, `--exact`, `--test-threads N`, and so on.
//!
//! Each case makes an org of its own and leaves it there, so point this at a server you can throw away.

use std::process::ExitCode;

use switchboard_conformance::Target;

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().collect();
    let given = args
        .iter()
        .skip(1)
        .position(|a| a.starts_with("http://") || a.starts_with("https://"))
        .map(|i| args.remove(i + 1));
    let url = given.or_else(|| std::env::var("SWITCHBOARD_URL").ok());
    let listing = args.iter().any(|a| a == "--list");
    let (url, admin) = match (url, std::env::var("SWITCHBOARD_ADMIN_TOKEN")) {
        (Some(url), Ok(admin)) => (url, admin),
        // Listing the cases needs no server.
        _ if listing => (String::new(), String::new()),
        (None, _) => return usage("say which switchboard to check: switchboard-conformance <url>, or SWITCHBOARD_URL"),
        (_, Err(_)) => {
            return usage(
                "set SWITCHBOARD_ADMIN_TOKEN to the server's admin token: each case makes a space of its own",
            );
        }
    };
    let target = Target::new(&url, &admin);
    let trials = switchboard_conformance::trials(move || {
        let target = target.clone();
        Box::pin(async move { (target, ()) })
    });
    libtest_mimic::run(&libtest_mimic::Arguments::from_iter(args), trials).exit_code()
}

fn usage(why: &str) -> ExitCode {
    eprintln!("switchboard-conformance: {why}");
    ExitCode::from(2)
}
