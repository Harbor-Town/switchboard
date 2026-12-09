//! Rate limits, on a server that has them. The buckets themselves are tested in limit.rs.

use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::json;
use switchboard::limit::{Limits, Rate};
use switchboard::testing::{Client, Org, TestServer, opened};

/// Slow enough that nothing refills while a test runs.
const FIVE: Option<Rate> = Some(Rate { per_sec: 0.001, burst: 5.0 });

async fn server(limits: Limits) -> switchboard::testing::Org {
    TestServer::with_limits(limits).await.org("acme").await
}

#[tokio::test]
async fn a_person_over_their_burst_is_told_to_retry() {
    let org = server(Limits { person: FIVE, ..Limits::off() }).await;
    for _ in 0..5 {
        org.me.get("/v1/me").await.ok();
    }
    let r = org.me.get("/v1/me").await;
    assert_eq!(r.retry_after.as_deref(), Some("1"));
    assert_eq!(r.fails(429), "too many requests");
}

/// A person's allowance is theirs over every token they hold, and no one else's.
#[tokio::test]
async fn the_allowance_is_per_person_not_per_token() {
    let org = server(Limits { person: FIVE, ..Limits::off() }).await;
    let second = Client::new(org.url(), org.me.post("/v1/tokens", json!({})).await.ok()["token"].as_str().unwrap());
    for _ in 0..4 {
        second.get("/v1/me").await.ok();
    }
    org.me.get("/v1/me").await.fails(429);
    org.runner.get("/v1/me").await.ok();
    let (bob, _) = org.person("bob").await;
    bob.get("/v1/me").await.ok();
}

/// Something at an address that keeps trying a dead token, such as an editor left open after a rotate, must not
/// lock out the good tokens there. So wrong tokens are refused one by one and never counted.
#[tokio::test]
async fn wrong_tokens_never_lock_out_a_good_one_at_the_same_address() {
    let org = server(Limits { wrong_admin: FIVE, ..Limits::off() }).await;
    let wrong = Client::new(org.url(), "harbor_guess");
    for _ in 0..30 {
        assert_eq!(wrong.get("/v1/me").await.fails(401), "unknown token");
    }
    org.me.get("/v1/me").await.ok();
    org.runner.stream(None).await;
    org.server.admin().get(&format!("/v1/admin/orgs/{}/tokens", org.id)).await.ok();
}

/// The admin token is a chosen secret, so guesses at it are counted, and the address is then refused even with the right one.
#[tokio::test]
async fn wrong_admin_tokens_block_the_address_even_for_the_right_one() {
    let org = server(Limits { wrong_admin: FIVE, ..Limits::off() }).await;
    for _ in 0..5 {
        org.me.post("/v1/admin/orgs", json!({"slug": "x", "name": "x"})).await.fails(401);
    }
    let r = org.server.admin().post("/v1/admin/orgs", json!({"slug": "x", "name": "x"})).await;
    assert_eq!(r.retry_after.as_deref(), Some("1"));
    assert_eq!(r.fails(429), "too many wrong admin tokens from this address");
    org.me.get("/v1/me").await.ok();
}

/// A code for adding a machine comes with no token, so the ones that add nothing are counted per address. A code
/// that works is not held up by the admin's count, nor the admin by this one.
#[tokio::test]
async fn codes_that_add_no_machine_are_counted_per_address() {
    let org = server(Limits { wrong_admin: FIVE, ..Limits::off() }).await;
    let machine = Client::new(org.url(), "");
    let good = org.me.post("/v1/enrolments", json!({"name": "desk"})).await.ok();
    for _ in 0..5 {
        machine.post("/v1/enrol", json!({"code": format!("harbor_e_{}", "0".repeat(64))})).await.fails(404);
    }
    let r = machine.post("/v1/enrol", json!({"code": good["code"]})).await;
    assert_eq!(r.fails(429), "too many codes from this address that add no machine");
    org.server.admin().get(&format!("/v1/admin/orgs/{}/tokens", org.id)).await.ok();
}

/// Behind a proxy every caller comes from the proxy's address, so one guessing at the admin token would lock out the
/// real admin too. With the proxy trusted, each is counted as the address the proxy heard from, and what a caller
/// writes in the header themself is not believed.
#[tokio::test]
async fn behind_a_trusted_proxy_wrong_admin_tokens_block_only_who_sent_them() {
    let proxies = switchboard::limit::Net::parse_list("127.0.0.0/8, ::1").unwrap();
    let org = server(Limits { wrong_admin: FIVE, proxies, ..Limits::off() }).await;
    let path = format!("{}/v1/admin/orgs/{}/tokens", org.url(), org.id);
    let http = reqwest::Client::new();
    let ask = async |token: &str, forwarded: &str| {
        http.get(&path).bearer_auth(token).header("x-forwarded-for", forwarded).send().await.unwrap().status().as_u16()
    };
    let admin = org.server.admin().token.clone();
    for _ in 0..5 {
        // The guesser says it is the admin's address; the proxy adds where it really heard from.
        assert_eq!(ask("guess", "198.51.100.7, 203.0.113.66").await, 401);
    }
    assert_eq!(ask("guess", "203.0.113.66").await, 429);
    assert_eq!(ask(&admin, "198.51.100.7").await, 200, "the admin's own address is untouched");
    assert_eq!(ask(&admin, "203.0.113.66").await, 429);
}

/// From anyone not trusted, the header is not read: a guesser cannot spread its guesses over made-up addresses.
#[tokio::test]
async fn an_untrusted_caller_cannot_say_where_it_is_from() {
    let org = server(Limits { wrong_admin: FIVE, ..Limits::off() }).await;
    let path = format!("{}/v1/admin/orgs/{}/tokens", org.url(), org.id);
    let http = reqwest::Client::new();
    let mut statuses = Vec::new();
    for i in 0..6 {
        let r = http.get(&path).bearer_auth("guess").header("x-forwarded-for", format!("203.0.113.{i}")).send();
        statuses.push(r.await.unwrap().status().as_u16());
    }
    assert_eq!(statuses, [401, 401, 401, 401, 401, 429]);
}

#[tokio::test]
async fn the_right_admin_token_takes_nothing_from_the_address() {
    let org = server(Limits { wrong_admin: FIVE, ..Limits::off() }).await;
    for _ in 0..20 {
        org.server.admin().get(&format!("/v1/admin/orgs/{}/tokens", org.id)).await.ok();
    }
}

#[tokio::test]
async fn a_caller_holds_only_so_many_streams_and_a_closed_one_frees_its_place() {
    let org = server(Limits { streams: 2, ..Limits::off() }).await;
    let (a, b) = (org.me.stream(None).await, org.me.stream(None).await);
    assert_eq!(org.me.try_stream(None).await.err(), Some(429));
    org.runner.stream(None).await;
    drop((a, b));
    tokio::time::timeout(switchboard::testing::PATIENCE, async {
        while org.me.try_stream(None).await.is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a place came free");
}

/// Each runner by name, and whether it is here.
async fn here(org: &Org) -> Vec<(String, bool)> {
    org.me.get("/v1/runners").await.ok()["runners"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["name"].as_str().unwrap().to_owned(), r["here"] == true))
        .collect()
}

/// Wait until `local` is here, or is not.
async fn until_here(org: &Org, want: bool) {
    let deadline = tokio::time::Instant::now() + switchboard::testing::PATIENCE;
    while here(org).await[0].1 != want {
        assert!(tokio::time::Instant::now() < deadline, "local is still {}here", if want { "not " } else { "" });
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A server that pings every second, so a stream that answers nothing is closed within 2.5 seconds. Any shorter and a
/// stream that does answer is closed too, on a machine busy enough to keep either end from running for that long: a
/// CI machine running every test at once is, for over a second at times.
async fn pinging() -> Org {
    TestServer::with_limits(Limits { ping: Duration::from_millis(1000), ..Limits::off() }).await.org("acme").await
}

/// Such as a machine that lost power: nothing says the stream ended, and nothing answers on it.
#[tokio::test]
async fn a_stream_that_answers_nothing_is_closed_and_its_runner_is_gone() {
    let org = pinging().await;
    let unread = org.runner.stream(None).await;
    unread.stop_reading();
    until_here(&org, false).await;
}

#[tokio::test]
async fn a_quiet_stream_that_answers_its_pings_stays_open() {
    let org = pinging().await;
    let fox = org.agent("fox").await;
    let mut stream = org.runner.stream(None).await;
    assert_eq!(stream.next().await["kind"], "runner.changed", "its own arrival is the only thing announced");
    assert_eq!(
        stream.within(Duration::from_millis(3500)).await,
        None,
        "nothing happens for longer than a stream may be silent"
    );
    assert_eq!(here(&org).await, [("local".to_owned(), true)]);
    let task = org.ask(&fox, "still there?").await;
    assert_eq!(opened(&stream.next().await), task);
}
