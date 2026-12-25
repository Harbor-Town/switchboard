//! Sessions: on a server that asks its issuer again, tokens work only while the issuer's word for their holder holds.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use diesel_async::RunQueryDsl;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::issuer::{AUDIENCE, Issuer};
use switchboard::oidc::Sessions;
use switchboard::testing::{Client, Org, TestServer};

const ANN: &str = "ann@example.test";

/// An org on a server whose issuer's word lasts this long, and Ann, an admin of it, signed in through the issuer
/// with a token of these claims. Keep the issuer: it stops when it is dropped.
async fn asking_with(sessions: Sessions, claims: impl FnOnce(&Issuer) -> Value) -> (Issuer, Org, Client, String) {
    let issuer = Issuer::start();
    let oidc = switchboard::OidcConfig {
        issuer: issuer.url.clone(),
        audience: AUDIENCE.into(),
        amr: None,
        email_assumed: false,
        everyone_joins: None,
        sessions: Some(sessions),
    };
    let org = TestServer::trusting(oidc, &[]).await.org("acme").await;
    let people = format!("/v1/admin/orgs/{}/people", org.id);
    let made = org.server.admin().post(&people, json!({"handle": "ann", "name": "Ann", "email": ANN})).await.ok();
    let id_token = issuer.sign(&claims(&issuer));
    let anyone = Client::new(org.url(), "");
    let signed_in = anyone.post("/v1/sign-in", json!({"id_token": id_token})).await.ok();
    let ann = Client::new(org.url(), signed_in["token"].as_str().unwrap());
    (issuer, org, ann, made["id"].as_str().unwrap().to_owned())
}

/// The same, with a person's word lasting an hour and a runner's a day.
async fn asking() -> (Issuer, Org, Client, String) {
    let sessions = Sessions { people: Duration::from_secs(3600), runners: Duration::from_secs(86_400) };
    asking_with(sessions, |issuer| issuer.claims(ANN)).await
}

/// Make it as if the issuer last vouched for everyone this long ago.
async fn vouched(org: &Org, ago: &str) {
    org.server.vouched(ago).await;
}

/// Another token of the caller's, never yet shown to the server, so no instance remembers it as good.
async fn another(of: &Client) -> Client {
    let made = of.post("/v1/tokens", json!({"label": "spare"})).await.ok();
    Client::new(&of.url, made["token"].as_str().unwrap())
}

async fn proofs(org: &Org) -> i64 {
    #[derive(diesel::QueryableByName)]
    struct N {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }
    let mut c = org.server.pool().get().await.unwrap();
    diesel::sql_query("SELECT count(*) AS n FROM proof").get_result::<N>(&mut c).await.unwrap().n
}

#[tokio::test]
async fn a_token_stops_when_the_issuers_word_runs_out_and_works_again_when_it_is_given() {
    let (issuer, org, ann, _) = asking().await;
    let anyone = Client::new(org.url(), "");
    let said = anyone.get("/v1/sign-in").await.ok();
    assert_eq!(said["oidc"]["session_seconds"], 3600, "an app is told how often to come back");
    ann.get("/v1/directory").await.ok();
    let spare = another(&ann).await;

    vouched(&org, "61 minutes").await;
    let refused = spare.get("/v1/directory").await;
    assert_eq!((refused.status, &refused.body["needs"]), (401, &json!("proof")), "{}", refused.body);

    let proved = anyone.post("/v1/sign-in/proof", json!({"id_token": issuer.token(ANN)})).await.ok();
    assert_eq!(proved["email"], ANN);
    assert!(proved["good_until"].is_string(), "{proved}");
    spare.get("/v1/directory").await.ok();
    // The token was never dead: it is listed as it was, and nothing was written about it.
    let listed = ann.get("/v1/tokens").await.ok();
    assert!(listed["tokens"].as_array().unwrap().iter().all(|t| t["revoked_at"].is_null()), "{listed}");
}

/// Whoever the issuer cannot be asked about is not let in: a person the server's admin made with no email, and a
/// runner of theirs. The admin token is the way in that is left.
#[tokio::test]
async fn nobody_gets_in_without_the_issuers_word() {
    let (_issuer, org, _ann, _) = asking().await;
    for client in [&org.me, &org.runner] {
        let refused = client.get("/v1/directory").await;
        assert_eq!((refused.status, &refused.body["needs"]), (401, &json!("proof")), "{}", refused.body);
    }
    org.server.admin().get("/v1/admin/audit").await.ok();
}

#[tokio::test]
async fn a_runner_lasts_as_long_as_its_owners_word_does_for_runners() {
    let (_issuer, org, ann, ann_id) = asking().await;
    let runners = format!("/v1/admin/orgs/{}/runners", org.id);
    let mut made = Vec::new();
    for name in ["desk", "rack"] {
        let r = org.server.admin().post(&runners, json!({"name": name, "owner": ann_id})).await.ok();
        made.push(Client::new(org.url(), r["token"].as_str().unwrap()));
    }
    let spare = another(&ann).await;

    // Past a person's hour and within a runner's day.
    vouched(&org, "2 hours").await;
    spare.get("/v1/directory").await.fails(401);
    made[0].get("/v1/directory").await.ok();

    vouched(&org, "25 hours").await;
    let refused = made[1].get("/v1/directory").await;
    assert_eq!((refused.status, &refused.body["needs"]), (401, &json!("proof")), "{}", refused.body);
    assert!(refused.body["error"].as_str().unwrap().contains("owner"), "{}", refused.body);
}

#[tokio::test]
async fn an_old_id_token_moves_nothing_back_and_a_stranger_proves_nothing() {
    let (issuer, org, _ann, _) = asking().await;
    let anyone = Client::new(org.url(), "");
    let fresh = anyone.post("/v1/sign-in/proof", json!({"id_token": issuer.token(ANN)})).await.ok();
    let mut old = issuer.claims(ANN);
    old["iat"] = json!(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() - 300);
    let again = anyone.post("/v1/sign-in/proof", json!({"id_token": issuer.sign(&old)})).await.ok();
    assert_eq!(again["proved_at"], fresh["proved_at"]);

    anyone.post("/v1/sign-in/proof", json!({"id_token": issuer.token("eve@example.test")})).await.fails(403);
    assert_eq!(proofs(&org).await, 1, "and nothing is kept about an account no one here has signed in as");
    // The word is for an account at the issuer, not an email: another account that says Ann's email proves nothing.
    let mut other = issuer.claims(ANN);
    other["sub"] = json!("someone-else");
    anyone.post("/v1/sign-in/proof", json!({"id_token": issuer.sign(&other)})).await.fails(403);
    let mut nobody = issuer.claims(ANN);
    nobody.as_object_mut().unwrap().remove("sub");
    anyone.post("/v1/sign-in/proof", json!({"id_token": issuer.sign(&nobody)})).await.fails(401);
    anyone.post("/v1/sign-in/proof", json!({"id_token": "not a token"})).await.fails(401);
    anyone.post("/v1/sign-in/proof", json!({})).await.fails(422);
    let plain = Org::new().await;
    Client::new(plain.url(), "").post("/v1/sign-in/proof", json!({"id_token": "x"})).await.fails(403);
}

/// A stream open when the word runs out is closed with a code of its own, 4002: the token is good, and whoever
/// holds it is to wait for the word and not throw the token away.
#[tokio::test]
async fn a_stream_closes_when_the_issuers_word_runs_out() {
    let (_issuer, org, ann, _) = asking().await;
    let mut stream = ann.stream(None).await;
    // The word has two seconds left when the stream looks at its token again, so the stream is still open then,
    // and is closed by its own clock with nothing more said to it.
    vouched(&org, "3598 seconds").await;
    let (code, why) = stream.closed().await;
    assert_eq!(code, 4002, "{why}");
    assert!(why.contains("issuer") && why.len() <= 123, "{why}");
}

/// And one whose token is looked at again for another reason, after the word ran out, is closed the same way.
#[tokio::test]
async fn a_stream_looked_at_again_after_the_word_ran_out_is_closed() {
    let (_issuer, org, ann, _) = asking().await;
    let mut stream = ann.stream(None).await;
    vouched(&org, "61 minutes").await;
    let (code, why) = stream.closed().await;
    assert_eq!(code, 4002, "{why}");
}

async fn sign_in(org: &Org, id_token: String) -> switchboard::testing::Reply {
    Client::new(org.url(), "").post("/v1/sign-in", json!({"id_token": id_token})).await
}

/// Whose token a sign-in gave.
async fn who(org: &Org, signed_in: Value) -> String {
    let me = Client::new(org.url(), signed_in["token"].as_str().unwrap()).get("/v1/me").await.ok();
    me["person"]["id"].as_str().unwrap_or_else(|| panic!("{me}")).to_owned()
}

/// A person is the account at the issuer they first signed in as. Another account that says the same email is not
/// them, until an admin invites the email again.
#[tokio::test]
async fn another_account_with_the_same_email_is_not_let_in_until_an_admin_says_it_is_them() {
    let (issuer, org, ann, ann_id) = asking().await;
    let mut other = issuer.claims(ANN);
    other["sub"] = json!("anns-new-account");
    let refused = sign_in(&org, issuer.sign(&other)).await;
    assert_eq!(refused.status, 403, "{}", refused.body);
    assert!(refused.body["error"].as_str().unwrap().contains("different account"), "{}", refused.body);
    let audit = ann.get("/v1/audit?after=0&limit=1000").await.ok();
    let entries = audit["entries"].as_array().unwrap();
    assert!(
        entries.iter().any(|e| e["action"] == "sign_in.refused" && e["detail"]["why"] == "other_account"),
        "{audit}"
    );

    // The same account under a new email is still Ann, found by who the issuer says she is.
    let mut moved = issuer.claims("ann@new.example.test");
    moved["sub"] = json!(ANN);
    assert_eq!(who(&org, sign_in(&org, issuer.sign(&moved)).await.ok()).await, ann_id);

    // An admin invites the email again, and the new account is Ann from then on.
    ann.post("/v1/invites", json!({"email": ANN})).await.ok();
    other["jti"] = json!(uuid::Uuid::now_v7());
    let (_, anns_runner) = {
        let runners = format!("/v1/admin/orgs/{}/runners", org.id);
        let r = org.server.admin().post(&runners, json!({"name": "anns", "owner": ann_id})).await.ok();
        (r["id"].clone(), Client::new(org.url(), r["token"].as_str().unwrap()))
    };
    anns_runner.get("/v1/directory").await.ok();
    let joined = sign_in(&org, issuer.sign(&other)).await.ok();
    let now = Client::new(org.url(), joined["token"].as_str().unwrap());
    assert_eq!(who(&org, joined).await, ann_id);
    let audit = now.get("/v1/audit?after=0&limit=1000").await.ok();
    let entries = audit["entries"].as_array().unwrap();
    let changed = entries.iter().find(|e| e["action"] == "person.account_changed").unwrap_or_else(|| panic!("{audit}"));
    assert_eq!(changed["detail"]["by"], "invite", "{changed}");
    assert!(changed["detail"]["invite"].is_string(), "{changed}");
    // What the old account held is no good now: its tokens, and its runners'. They are revoked, not waiting.
    for old in [&ann, &anns_runner] {
        let refused = old.get("/v1/directory").await;
        assert_eq!((refused.status, &refused.body["needs"]), (401, &Value::Null), "{}", refused.body);
    }
    // And the account she was before is the stranger now.
    sign_in(&org, issuer.token(ANN)).await.fails(403);
}

/// Someone who was here before accounts were kept, or who came in by an invite's code, has a token and an email and
/// is no account yet. A fresh ID token for their email is enough: they need not sign in to each org again.
#[tokio::test]
async fn someone_here_by_their_email_shows_a_fresh_id_token_and_is_that_account() {
    let (issuer, org, _ann, _) = asking().await;
    let people = format!("/v1/admin/orgs/{}/people", org.id);
    let bob = "bob@example.test";
    let made = org.server.admin().post(&people, json!({"handle": "bob", "name": "Bob", "email": bob})).await.ok();
    let bobs = Client::new(org.url(), made["token"].as_str().unwrap());
    let refused = bobs.get("/v1/directory").await;
    assert_eq!((refused.status, &refused.body["needs"]), (401, &json!("proof")), "{}", refused.body);

    let anyone = Client::new(org.url(), "");
    anyone.post("/v1/sign-in/proof", json!({"id_token": issuer.token(bob)})).await.ok();
    bobs.get("/v1/directory").await.ok();
    // He is that account from here: another one with his email proves nothing for him.
    let mut other = issuer.claims(bob);
    other["sub"] = json!("someone-else");
    anyone.post("/v1/sign-in/proof", json!({"id_token": issuer.sign(&other)})).await.fails(403);
}

/// Two people with the same name are two people: a name says nothing about who someone is. Each is their own
/// account at the issuer, no admin has to say so, and the issuer's word for one is not its word for the other.
#[tokio::test]
async fn two_people_with_the_same_name_are_each_their_own_account() {
    let (issuer, org, ann, _) = asking().await;
    let mut johns = Vec::new();
    for (email, handle) in [("john.smith@example.test", "john"), ("john.smith2@example.test", "john2")] {
        ann.post("/v1/invites", json!({"email": email})).await.ok();
        let body = json!({"id_token": issuer.token(email), "handle": handle, "name": "John Smith"});
        let signed_in = Client::new(org.url(), "").post("/v1/sign-in", body).await.ok();
        assert_eq!(signed_in["person"]["name"], "John Smith", "{signed_in}");
        johns.push((email, Client::new(org.url(), signed_in["token"].as_str().unwrap()), who(&org, signed_in).await));
    }
    assert_ne!(johns[0].2, johns[1].2);
    // Each signs in again as himself, with nothing more from an admin.
    for (email, _, id) in &johns {
        assert_eq!(&who(&org, sign_in(&org, issuer.token(email)).await.ok()).await, id);
    }
    // The word runs out for both, and is given again for the first only.
    vouched(&org, "61 minutes").await;
    Client::new(org.url(), "").post("/v1/sign-in/proof", json!({"id_token": issuer.token(johns[0].0)})).await.ok();
    johns[0].1.get("/v1/directory").await.ok();
    let refused = johns[1].1.get("/v1/directory").await;
    assert_eq!((refused.status, &refused.body["needs"]), (401, &json!("proof")), "{}", refused.body);
}

/// Someone who deletes their account has the account they were at the issuer forgotten here too.
#[tokio::test]
async fn deleting_an_account_forgets_when_it_was_proved() {
    let (_issuer, org, ann, _) = asking().await;
    assert_eq!(proofs(&org).await, 1);
    ann.post("/v1/me/delete", json!({})).await.ok();
    assert_eq!(proofs(&org).await, 0);
}
