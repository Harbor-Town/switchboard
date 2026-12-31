//! Tokens on this server: expiry, set straight in the database, and what a refusal says. And an org admin revoking
//! others' tokens, from Accounts. The rest of the token routes are checked by the conformance suite.

use std::time::Duration;

use diesel_async::{RunQueryDsl, SimpleAsyncConnection};
use futures_util::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::testing::{Client, Org, PATIENCE};

fn token_id(me: &Value) -> String {
    me["token"]["id"].as_str().unwrap().to_owned()
}

/// Set when the token with this secret expires, straight in the test's database. A token is made before it expires,
/// which the schema checks, so one that expired in the past was also made before then.
async fn expire(org: &Org, token: &str, sql_time: &str) {
    let mut c = org.server.pool().get().await.unwrap();
    diesel::sql_query(format!("UPDATE token SET expires_at = {sql_time}, created_at = least(created_at, {sql_time} - interval '1 day') WHERE hash = $1"))
        .bind::<diesel::sql_types::Bytea, _>(switchboard::hash_token(token).to_vec())
        .execute(&mut c)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_holder_cannot_see_or_revoke_anyone_elses_token() {
    let org = Org::new().await;
    // Someone the server's admin makes is an admin of the org, who may revoke any of its tokens. bob is to be a member.
    let (bob, bob_id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    let mine = token_id(&org.me.get("/v1/me").await.ok());
    let runners = token_id(&org.runner.get("/v1/me").await.ok());
    assert!(
        bob.post(&format!("/v1/tokens/{mine}/revoke"), json!({})).await.fails(404).starts_with("you have no token")
    );
    assert!(
        bob.post(&format!("/v1/tokens/{runners}/revoke"), json!({})).await.fails(404).starts_with("you have no token"),
        "nor a runner's"
    );
    assert!(
        org.runner
            .post(&format!("/v1/tokens/{mine}/revoke"), json!({}))
            .await
            .fails(404)
            .starts_with("you have no token"),
        "nor a runner a person's"
    );
    assert_eq!(bob.get("/v1/tokens").await.ok()["tokens"].as_array().unwrap().len(), 1);
    org.me.get("/v1/me").await.ok();
}

#[tokio::test]
async fn an_expired_token_is_refused_with_when() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    expire(&org, &bob.token, "now() - interval '1 second'").await;
    let why = bob.get("/v1/me").await.fails(401);
    assert!(why.starts_with("this token expired at") && why.ends_with("ask for a new one"), "{why}");
    assert_eq!(bob.get("/v1/tokens").await.status, 401, "an expired token cannot make its own replacement");
}

#[tokio::test]
async fn a_stream_closes_when_its_token_expires() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    expire(&org, &bob.token, "now() + interval '1 second'").await;
    let mut s = bob.stream(None).await;
    assert_eq!(s.closed().await, (4001, "this token expired; ask for a new one".into()));
}

/// A client signed in with a token that `holder` makes for itself.
async fn another(org: &Org, holder: &Client) -> Client {
    Client::new(org.url(), holder.post("/v1/tokens", json!({})).await.ok()["token"].as_str().unwrap())
}

/// Whoever has a token can make more of its holder's with it. Revoking the one that was taken leaves those working,
/// so the holder stops every one at once.
#[tokio::test]
async fn revoking_all_stops_the_tokens_a_taken_one_made() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    let (first, second) = (another(&org, &bob).await, another(&org, &bob).await);
    let mut stream = second.stream(None).await;
    let revoked = bob.post("/v1/tokens/revoke-all", json!({})).await.ok();
    assert_eq!(revoked["revoked"].as_array().unwrap().len(), 3);
    for token in [&bob, &first, &second] {
        assert!(token.get("/v1/me").await.fails(401).starts_with("this token was revoked at"));
    }
    assert_eq!(stream.closed().await.0, 4001);
    org.me.get("/v1/me").await.ok();
    org.runner.get("/v1/me").await.ok();
}

/// A person's token makes runners, each with a token, and more tokens for the runners they have. Whoever took one
/// could hold any of those, so revoking all of a person's stops every token of their runners too.
#[tokio::test]
async fn revoking_all_of_a_person_stops_their_runners_tokens() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    let made = bob.post("/v1/runners", json!({"name": "bobs"})).await.ok();
    let (id, runner) = (made["id"].as_str().unwrap(), Client::new(org.url(), made["token"].as_str().unwrap()));
    let minted = bob.post("/v1/tokens", json!({"runner": id})).await.ok();
    let minted = Client::new(org.url(), minted["token"].as_str().unwrap());
    let (carol, _) = org.person("carol").await;
    let hers = carol.post("/v1/runners", json!({"name": "carols"})).await.ok();
    let hers = Client::new(org.url(), hers["token"].as_str().unwrap());

    assert_eq!(bob.post("/v1/tokens/revoke-all", json!({})).await.ok()["revoked"].as_array().unwrap().len(), 3);
    for token in [&bob, &runner, &minted] {
        assert!(token.get("/v1/me").await.fails(401).starts_with("this token was revoked at"));
    }
    hers.get("/v1/me").await.ok();
    carol.get("/v1/me").await.ok();

    // An admin's revoke-all of a person reaches their runners the same way.
    let (dan, dan_id) = org.person("dan").await;
    let his = dan.post("/v1/runners", json!({"name": "dans"})).await.ok();
    let his = Client::new(org.url(), his["token"].as_str().unwrap());
    org.me.post("/v1/tokens/revoke-all", json!({"person": dan_id})).await.ok();
    his.get("/v1/me").await.fails(401);
}

#[tokio::test]
async fn a_runners_tokens_are_all_revoked_by_its_owner_or_an_org_admin_and_no_one_else() {
    let org = Org::new().await;
    let (bob, bob_id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    let (carol, carol_id) = org.person("carol").await;
    org.me.put(&format!("/v1/people/{carol_id}/role"), json!({"role": "member"})).await.ok();
    let made = bob.post("/v1/runners", json!({"name": "bobs"})).await.ok();
    let (id, runner) = (made["id"].as_str().unwrap(), Client::new(org.url(), made["token"].as_str().unwrap()));
    let copy = another(&org, &runner).await;

    let refused = "you can revoke your own tokens and those of a runner you own; an admin of the space, anyone's";
    assert_eq!(carol.post("/v1/tokens/revoke-all", json!({"runner": id})).await.fails(403), refused);
    assert_eq!(carol.post("/v1/tokens/revoke-all", json!({"person": bob_id})).await.fails(403), refused);
    assert_eq!(org.runner.post("/v1/tokens/revoke-all", json!({"runner": id})).await.fails(403), refused);
    copy.get("/v1/me").await.ok();

    assert_eq!(
        bob.post("/v1/tokens/revoke-all", json!({"runner": id})).await.ok()["revoked"].as_array().unwrap().len(),
        2
    );
    for token in [&runner, &copy] {
        token.get("/v1/me").await.fails(401);
    }
    // Its owner gives it another, and an admin of the org can stop that one too, and bob's own.
    let again = bob.post("/v1/tokens", json!({"runner": id})).await.ok();
    assert_eq!(org.me.post("/v1/tokens/revoke-all", json!({"runner": id})).await.ok()["revoked"], json!([again["id"]]));
    org.me.post("/v1/tokens/revoke-all", json!({"person": bob_id})).await.ok();
    bob.get("/v1/me").await.fails(401);
    carol.get("/v1/me").await.ok();
    assert_eq!(
        org.me.post("/v1/tokens/revoke-all", json!({"person": bob_id, "runner": id})).await.fails(422),
        "say whose tokens: a person's id, a runner's or an extension's, and only one"
    );
}

/// Another org's ids name no one here.
#[tokio::test]
async fn revoking_all_never_reaches_another_org() {
    let org = Org::new().await;
    let other = org.server.org("other").await;
    let reply = org.me.post("/v1/tokens/revoke-all", json!({"person": other.me_id})).await.ok();
    assert_eq!(reply["revoked"], json!([]));
    org.me.post("/v1/tokens/revoke-all", json!({"runner": other.runner_id})).await.ok();
    other.me.get("/v1/me").await.ok();
    other.runner.get("/v1/me").await.ok();
}

#[tokio::test]
async fn the_servers_admin_revokes_all_of_anyones_tokens() {
    let org = Org::new().await;
    let copy = another(&org, &org.runner).await;
    let route = format!("/v1/admin/orgs/{}/tokens/revoke-all", org.id);
    assert_eq!(
        org.server.admin().post(&route, json!({})).await.fails(422),
        "say whose tokens: a person's id, a runner's or an extension's"
    );
    let revoked = org.server.admin().post(&route, json!({"runner": org.runner_id})).await.ok();
    assert_eq!(revoked["revoked"].as_array().unwrap().len(), 2);
    copy.get("/v1/me").await.fails(401);
    org.me.get("/v1/me").await.ok();
}

/// A runner's token can leave only so many more behind it.
#[tokio::test]
async fn a_holder_makes_itself_only_so_many_tokens_that_work() {
    let org = Org::new().await;
    let mut made = vec![];
    for _ in 0..4 {
        made.push(org.runner.post("/v1/tokens", json!({})).await.ok()["id"].as_str().unwrap().to_owned());
    }
    let full = "that runner already has 5 tokens that work, the most a holder can make for themself; revoke one first";
    assert_eq!(org.runner.post("/v1/tokens", json!({})).await.fails(409), full);
    // One that no longer works leaves a place, and the server's admin is not held to the count.
    org.runner.post(&format!("/v1/tokens/{}/revoke", made[0]), json!({})).await.ok();
    org.runner.post("/v1/tokens", json!({})).await.ok();
    assert_eq!(org.runner.post("/v1/tokens", json!({})).await.fails(409), full);
    let admin = org.server.admin();
    admin.post(&format!("/v1/admin/orgs/{}/tokens", org.id), json!({"runner": org.runner_id})).await.ok();
}

/// Asked for all at once, they are still counted one by one.
#[tokio::test]
async fn tokens_asked_for_at_once_do_not_get_past_the_count() {
    let org = Org::new().await;
    let asked = (0..12).map(|_| org.runner.post("/v1/tokens", json!({})));
    let made = futures_util::future::join_all(asked).await.into_iter().filter(|r| r.status < 300).count();
    assert_eq!(made, 4);
}

/// A token in an address ends up in logs and in a browser's history, and a link with one in it acts as whoever's
/// token it is when followed. Only the stream takes one there, which a link cannot open, and the admin token never.
#[tokio::test]
async fn only_the_stream_takes_a_token_in_its_address() {
    let org = Org::new().await;
    let (http, url) = (reqwest::Client::new(), org.url().to_owned());
    let status = |path: String| {
        let (http, url) = (http.clone(), url.clone());
        async move { http.get(format!("{url}{path}")).send().await.unwrap().status().as_u16() }
    };
    let token = &org.me.token;
    assert_eq!(status(format!("/v1/me?token={token}")).await, 401);
    assert_eq!(status(format!("/v1/tokens?token={token}")).await, 401);
    let admin = org.server.admin().token.clone();
    assert_eq!(status(format!("/v1/admin/orgs/{}/tokens?token={admin}", org.id)).await, 401);
    // Not a WebSocket, so it is refused as one; it got past the token.
    assert_eq!(status(format!("/v1/stream?token={token}")).await, 400);
    assert_eq!(status("/v1/stream?token=harbor_p_wrong".into()).await, 401);
}

/// While this is held, no server on the database can read how far an org's log has come, so none can know where a
/// stream that starts from now starts. Dropped or rolled back, it lets go.
async fn nowhere_to_start(org: &Org) -> impl SimpleAsyncConnection {
    let mut c = org.server.pool().get().await.unwrap();
    c.batch_execute("BEGIN; LOCK TABLE organization IN ACCESS EXCLUSIVE MODE").await.unwrap();
    c
}

/// Long enough for a stream to open where nothing holds it up. A slower machine makes the tests below miss what they
/// look for, and never fail for it.
const A_MOMENT: Duration = Duration::from_millis(300);

/// A client is told its stream is open once the server knows where it starts, and not before: what is posted from
/// then on comes down it. Told sooner, a client that reads what it missed meanwhile and then waits on the stream, as
/// a runner reads its open tasks, is never told of a post in between.
#[tokio::test]
async fn a_stream_is_open_only_once_it_is_known_where_it_starts() {
    let org = Org::new().await;
    // The server knows the token, so checking it is not what a stream waits for.
    org.me.get("/v1/me").await.ok();
    let mut held = nowhere_to_start(&org).await;
    let one = harbor_sdk::Client::new(org.url(), &org.me.token, None);
    let mut opening = std::pin::pin!(one.stream(None));
    assert!(tokio::time::timeout(A_MOMENT, &mut opening).await.is_err(), "it opened, and starts nobody knows where");
    held.batch_execute("ROLLBACK").await.unwrap();
    opening.await.expect("it opens once that is known");
}

/// A token revoked while a stream is being opened with it does not leave the stream open.
#[tokio::test]
async fn a_token_revoked_as_its_stream_opens_closes_it() {
    let org = Org::new().await;
    let taken = another(&org, &org.me).await;
    let id = token_id(&taken.get("/v1/me").await.ok());
    let mut held = nowhere_to_start(&org).await;
    let one = harbor_sdk::Client::new(org.url(), &taken.token, None);
    let mut opening = std::pin::pin!(one.stream(None));
    let opened = tokio::time::timeout(A_MOMENT, &mut opening).await;
    // As the revoke route does it, which would wait here for the org.
    let revoke = format!("UPDATE token SET revoked_at = now() WHERE id = '{id}'; SELECT pg_notify('sb_token', '{id}')");
    org.server.pool().get().await.unwrap().batch_execute(&revoke).await.unwrap();
    // Asked of a route that does not read the org, which is still held.
    let heard = async {
        while taken.get("/v1/tokens").await.status != 401 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(PATIENCE, heard).await.expect("the server heard of the revoke");
    held.batch_execute("ROLLBACK").await.unwrap();

    let opened = match opened {
        Ok(opened) => opened,
        Err(_) => opening.await,
    };
    let mut stream = match opened {
        Err(harbor_sdk::Error::Refused(_)) => return,
        opened => opened.expect("it is refused or it opens"),
    };
    let closed = async {
        while let Some(Ok(frame)) = stream.next().await {
            if harbor_sdk::refused(&frame).is_some() {
                return true;
            }
        }
        false
    };
    assert_eq!(tokio::time::timeout(PATIENCE, closed).await, Ok(true), "the stream is still open on a revoked token");
}
