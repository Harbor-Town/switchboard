//! Rate limits, on a server that has them. The buckets themselves are tested in limit.rs.

use pretty_assertions::assert_eq;
use serde_json::json;
use switchboard::limit::{Limits, Rate};
use switchboard::testing::{Client, TestServer};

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
