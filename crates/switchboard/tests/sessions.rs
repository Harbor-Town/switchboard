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

/// The same, as someone new who says what to be called.
async fn join(org: &Org, id_token: String, handle: &str) -> switchboard::testing::Reply {
    Client::new(org.url(), "").post("/v1/sign-in", json!({"id_token": id_token, "handle": handle})).await
}

/// An ID token for this email from another account at the issuer than the one the email first signed in as.
fn other_account(issuer: &Issuer, email: &str) -> String {
    let mut claims = issuer.claims(email);
    claims["sub"] = json!(format!("another account with {email}"));
    issuer.sign(&claims)
}

async fn audited(as_admin: &Client, action: &str) -> Vec<Value> {
    let audit = as_admin.get("/v1/audit?after=0&limit=1000").await.ok();
    audit["entries"].as_array().unwrap().iter().filter(|e| e["action"] == action).cloned().collect()
}

/// A person is the account at the issuer they first signed in as, and nothing of theirs passes to another account
/// that has their email: it is turned away, and with an invite it is someone new.
#[tokio::test]
async fn another_account_with_someones_email_is_a_different_person() {
    let (issuer, org, ann, ann_id) = asking().await;
    let refused = sign_in(&org, other_account(&issuer, ANN)).await;
    assert_eq!(refused.status, 403, "{}", refused.body);
    assert!(refused.body["error"].as_str().unwrap().contains("different account"), "{}", refused.body);
    assert!(audited(&ann, "sign_in.refused").await.iter().any(|e| e["detail"]["why"] == "other_account"));

    // Invited, the other account joins as someone new, and has to say what to be called.
    ann.post("/v1/invites", json!({"email": ANN})).await.ok();
    let asked = sign_in(&org, other_account(&issuer, ANN)).await;
    assert_eq!((asked.status, &asked.body["needs"]), (422, &json!("handle")), "{}", asked.body);
    let joined = join(&org, other_account(&issuer, ANN), "ann2").await.ok();
    assert_eq!(joined["person"]["role"], "member", "not the admin Ann is: {joined}");
    let newcomer = who(&org, joined).await;
    assert_ne!(newcomer, ann_id);
    // Ann is who she was, with the tokens she had. Only the email is the newcomer's now, as the issuer says.
    assert_eq!(ann.get("/v1/me").await.ok()["person"]["id"], ann_id.as_str());
    let passed = audited(&ann, "person.email_changed").await;
    assert!(
        passed.iter().any(|e| e["detail"]["by"] == "another_account" && e["target"]["id"] == ann_id.as_str()),
        "{passed:?}"
    );
    // Each account signs in as its own person from here.
    assert_eq!(who(&org, sign_in(&org, issuer.token(ANN)).await.ok()).await, ann_id);
    assert_eq!(who(&org, sign_in(&org, other_account(&issuer, ANN)).await.ok()).await, newcomer);
}

/// Someone removed is brought back only as the account they were. Another account given their email, a new hire
/// with an old address, is someone new and has nothing of theirs.
#[tokio::test]
async fn a_removed_person_comes_back_only_as_the_account_they_were() {
    let (issuer, org, ann, _) = asking().await;
    let bob = "bob@example.test";
    ann.post("/v1/invites", json!({"email": bob, "role": "admin"})).await.ok();
    let bob_id = who(&org, join(&org, issuer.token(bob), "bob").await.ok()).await;
    ann.post(&format!("/v1/people/{bob_id}/remove"), json!({})).await.ok();

    // Neither account gets in while nothing is open for the email.
    sign_in(&org, issuer.token(bob)).await.fails(403);
    sign_in(&org, other_account(&issuer, bob)).await.fails(403);

    // Invited back, the account he was is Bob again.
    ann.post("/v1/invites", json!({"email": bob})).await.ok();
    assert_eq!(who(&org, sign_in(&org, issuer.token(bob)).await.ok()).await, bob_id);
    ann.post(&format!("/v1/people/{bob_id}/remove"), json!({})).await.ok();

    // The next invite to the email is taken by another account: a new person, not the admin Bob first came in as.
    ann.post("/v1/invites", json!({"email": bob})).await.ok();
    let joined = join(&org, other_account(&issuer, bob), "bob2").await.ok();
    assert_eq!(joined["person"]["role"], "member", "{joined}");
    assert_ne!(who(&org, joined).await, bob_id);
}

/// An admin who takes a person's email away locks them out: they are no account here, so the token they hold
/// needs the issuer's word and nothing gives it, and the account they were does not sign in as them.
#[tokio::test]
async fn a_person_whose_email_an_admin_takes_away_is_locked_out() {
    let (issuer, org, ann, _) = asking().await;
    let bob = "bob@example.test";
    ann.post("/v1/invites", json!({"email": bob})).await.ok();
    let signed_in = join(&org, issuer.token(bob), "bob").await.ok();
    let bobs = Client::new(org.url(), signed_in["token"].as_str().unwrap());
    let bob_id = who(&org, signed_in).await;
    bobs.get("/v1/directory").await.ok();

    ann.put(&format!("/v1/people/{bob_id}/email"), json!({"email": null})).await.ok();
    let refused = bobs.get("/v1/directory").await;
    assert_eq!((refused.status, &refused.body["needs"]), (401, &json!("proof")), "{}", refused.body);
    bobs.post("/v1/sign-in/proof", json!({"id_token": issuer.token(bob)})).await.fails(403);
    let refused = bobs.get("/v1/directory").await;
    assert_eq!((refused.status, &refused.body["needs"]), (401, &json!("proof")), "{}", refused.body);
    sign_in(&org, issuer.token(bob)).await.fails(403);
}

/// The one way a person becomes another account: an admin resets theirs. Whoever proves their email next is them,
/// and what the old account held is revoked.
#[tokio::test]
async fn an_admin_resets_a_persons_account_and_the_next_to_prove_their_email_is_them() {
    let (issuer, org, ann, _) = asking().await;
    let bob = "bob@example.test";
    ann.post("/v1/invites", json!({"email": bob})).await.ok();
    let signed_in = join(&org, issuer.token(bob), "bob").await.ok();
    let bobs = Client::new(org.url(), signed_in["token"].as_str().unwrap());
    let bob_id = who(&org, signed_in).await;
    let runners = format!("/v1/admin/orgs/{}/runners", org.id);
    let made = org.server.admin().post(&runners, json!({"name": "bobs", "owner": bob_id})).await.ok();
    let bobs_runner = Client::new(org.url(), made["token"].as_str().unwrap());
    bobs_runner.get("/v1/directory").await.ok();

    // A code for adding a machine, asked for by the old account and not yet used.
    let code = bobs.post("/v1/enrolments", json!({"name": "old"})).await.ok()["code"].as_str().unwrap().to_owned();

    let reset = format!("/v1/people/{bob_id}/account/reset");
    bobs.post(&reset, json!({})).await.fails(403);
    let done = ann.post(&reset, json!({})).await.ok();
    assert_eq!((&done["id"], &done["tokens_revoked"]), (&json!(bob_id), &json!(2)), "{done}");
    let logged = audited(&ann, "person.account_reset").await;
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0]["detail"]["enrolments_withdrawn"], 1, "{logged:?}");
    Client::new(org.url(), "").post("/v1/enrol", json!({"code": code})).await.fails(404);
    // What the old account held is revoked, not waiting on a proof.
    for old in [&bobs, &bobs_runner] {
        let refused = old.get("/v1/directory").await;
        assert_eq!((refused.status, &refused.body["needs"]), (401, &Value::Null), "{}", refused.body);
    }

    // The new account is Bob, with no invite, and the old one is a stranger.
    assert_eq!(who(&org, sign_in(&org, other_account(&issuer, bob)).await.ok()).await, bob_id);
    sign_in(&org, issuer.token(bob)).await.fails(403);
    ann.post(&format!("/v1/people/{}/account/reset", uuid::Uuid::now_v7()), json!({})).await.fails(404);
}

/// The same person with a new email at the issuer is still themself, with nothing for an admin to do: their account
/// there is the one it was. The email kept here follows, so a reset later waits for the address they have now, and
/// the address they had is free for someone new.
#[tokio::test]
async fn the_same_account_with_a_new_email_is_the_same_person_and_their_email_here_follows() {
    let (issuer, org, ann, _) = asking().await;
    let (old, new) = ("bob@example.test", "robert@example.test");
    ann.post("/v1/invites", json!({"email": old, "role": "admin"})).await.ok();
    // He first signed in a minute ago: an ID token no newer than the last one shown moves no email.
    let mut first = issuer.claims(old);
    first["iat"] = json!(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() - 60);
    let bob_id = who(&org, join(&org, issuer.sign(&first), "bob").await.ok()).await;
    let renamed = || {
        let mut claims = issuer.claims(new);
        claims["sub"] = json!(old);
        issuer.sign(&claims)
    };

    let again = sign_in(&org, renamed()).await.ok();
    assert_eq!((&again["person"]["id"], &again["person"]["role"]), (&json!(bob_id), &json!("admin")), "{again}");
    assert_eq!(again["person"]["email"], new);
    let changed = audited(&ann, "person.email_changed").await;
    assert_eq!(changed[0]["detail"], json!({"from": old, "to": new, "by": "issuer"}), "{changed:?}");

    // Someone new given the address he had is a stranger until invited, and then a person of their own.
    sign_in(&org, other_account(&issuer, old)).await.fails(403);
    ann.post("/v1/invites", json!({"email": old})).await.ok();
    let hired = join(&org, other_account(&issuer, old), "bob2").await.ok();
    assert_eq!(hired["person"]["role"], "member", "{hired}");
    assert_ne!(who(&org, hired).await, bob_id);

    // Reset, it is whoever proves the email he has now that is him.
    ann.post(&format!("/v1/people/{bob_id}/account/reset"), json!({})).await.ok();
    sign_in(&org, issuer.token(old)).await.fails(403);
    assert_eq!(who(&org, sign_in(&org, issuer.token(new)).await.ok()).await, bob_id);
}

/// Someone in two orgs signs in to each with the one ID token the issuer gave them, and their new email is kept in
/// both.
#[tokio::test]
async fn one_id_token_moves_the_email_in_every_org_it_signs_in_to() {
    let (issuer, org, ann, _) = asking().await;
    let other = org.server.org("other").await;
    let (old, new) = ("bob@example.test", "robert@example.test");
    ann.post("/v1/invites", json!({"email": old})).await.ok();
    // The other org's own admin has shown the issuer nothing, so the server's admin lets him in there.
    let admin = org.server.admin();
    admin.post(&format!("/v1/admin/orgs/{}/allowed", other.id), json!({"emails": [old]})).await.ok();
    let ago = |secs: u64| json!(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() - secs);
    let to = async |id_token: String, at: &Org| {
        let body = json!({"id_token": id_token, "handle": "bob", "org": at.id});
        Client::new(org.url(), "").post("/v1/sign-in", body).await
    };
    let mut first = issuer.claims(old);
    first["iat"] = ago(60);
    let first = issuer.sign(&first);
    to(first.clone(), &org).await.ok();
    to(first, &other).await.ok();

    let mut renamed = issuer.claims(new);
    renamed["sub"] = json!(old);
    let renamed = issuer.sign(&renamed);
    assert_eq!(to(renamed.clone(), &org).await.ok()["person"]["email"], new);
    assert_eq!(to(renamed, &other).await.ok()["person"]["email"], new);
    let there = admin.get(&format!("/v1/admin/orgs/{}/audit?after=0&limit=1000", other.id)).await.ok();
    let moved = there["entries"].as_array().unwrap().iter().filter(|e| e["action"] == "person.email_changed");
    assert_eq!(moved.count(), 1, "{there}");
}

/// An app that only ever shows fresh ID tokens keeps the email here current too, and an older ID token for the
/// address they had moves it nowhere.
#[tokio::test]
async fn showing_a_fresh_id_token_moves_the_email_and_an_older_one_moves_nothing_back() {
    let (issuer, org, ann, _) = asking().await;
    let (old, new) = ("bob@example.test", "robert@example.test");
    ann.post("/v1/invites", json!({"email": old})).await.ok();
    let ago = |secs: u64| json!(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() - secs);
    let mut first = issuer.claims(old);
    first["iat"] = ago(120);
    let bob_id = who(&org, join(&org, issuer.sign(&first), "bob").await.ok()).await;
    let email = async || {
        let people = ann.get("/v1/people").await.ok();
        people["people"].as_array().unwrap().iter().find(|p| p["id"] == bob_id.as_str()).unwrap()["email"].clone()
    };

    let mut renamed = issuer.claims(new);
    renamed["sub"] = json!(old);
    let anyone = Client::new(org.url(), "");
    anyone.post("/v1/sign-in/proof", json!({"id_token": issuer.sign(&renamed)})).await.ok();
    assert_eq!(email().await, new);

    let mut stale = issuer.claims(old);
    stale["iat"] = ago(60);
    anyone.post("/v1/sign-in/proof", json!({"id_token": issuer.sign(&stale)})).await.ok();
    assert_eq!(email().await, new);
}

/// Someone with no email is not reset: nobody could prove to be them after, and they would be locked out for good.
#[tokio::test]
async fn a_person_with_no_email_is_not_reset() {
    let (_issuer, org, ann, _) = asking().await;
    let (_, cat_id) = org.person("cat").await;
    let refused = ann.post(&format!("/v1/people/{cat_id}/account/reset"), json!({})).await;
    assert_eq!(refused.status, 409, "{}", refused.body);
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
