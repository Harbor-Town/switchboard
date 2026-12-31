//! Accounts: signing in with an ID token or an invite's code, and what an org's admins can do to its people.

use std::time::{SystemTime, UNIX_EPOCH};

use diesel_async::RunQueryDsl;
use pretty_assertions::assert_eq;
use rstest::rstest;
use serde_json::{Value, json};
use switchboard::issuer::{AUDIENCE, Issuer};
use switchboard::testing::{Client, Org, Reply, TestServer};

/// A page that may call the server that trusts the test issuer.
const ORIGIN: &str = "https://front.test";

/// An org on a server that trusts a test issuer and wants sign-ins made with a code. Keep the issuer: it stops when
/// it is dropped.
async fn trusting() -> (Issuer, Org) {
    let issuer = Issuer::start();
    let org = TestServer::with_oidc(&issuer.url, AUDIENCE, Some("otp"), &[ORIGIN]).await.org("acme").await;
    (issuer, org)
}

/// Whoever has no token yet.
fn anyone(org: &Org) -> Client {
    Client::new(org.url(), "")
}

/// `who` invites this email. Gives the invite's id and its code.
async fn invite(who: &Client, email: &str, role: &str) -> (String, String) {
    let i = who.post("/v1/invites", json!({"email": email, "role": role})).await.ok();
    (i["id"].as_str().unwrap().to_owned(), i["code"].as_str().unwrap().to_owned())
}

async fn sign_in(org: &Org, body: Value) -> Reply {
    anyone(org).post("/v1/sign-in", body).await
}

/// The client of whoever a sign-in let in.
fn client(org: &Org, signed_in: &Value) -> Client {
    Client::new(org.url(), signed_in["token"].as_str().unwrap())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

async fn sql(org: &Org, statement: &str) {
    let mut c = org.server.pool().get().await.unwrap();
    diesel::sql_query(statement).execute(&mut c).await.unwrap();
}

#[tokio::test]
async fn an_invited_email_signs_in_with_an_id_token_and_becomes_a_person() {
    let (issuer, org) = trusting().await;
    assert_eq!(
        anyone(&org).get("/v1/sign-in").await.ok(),
        json!({"oidc": {"issuer": issuer.url, "client_id": AUDIENCE}})
    );
    let (id, _) = invite(&org.me, "Bob@Example.test", "member").await;
    let token = issuer.token("bob@example.test");

    let first = sign_in(&org, json!({"id_token": token})).await;
    assert_eq!((first.status, &first.body["needs"]), (422, &json!("handle")), "someone new says what to be called");
    assert!(
        first.body["org_slug"].is_string() && first.body["org_name"].is_string(),
        "and for which org: {}",
        first.body
    );
    let taken = sign_in(&org, json!({"id_token": token, "handle": "me"})).await;
    assert_eq!((taken.status, &taken.body["needs"]), (409, &json!("handle")));
    assert_eq!(taken.body["org_name"], first.body["org_name"]);

    let made = sign_in(&org, json!({"id_token": token, "handle": "bob", "name": "Bob"})).await.ok();
    assert_eq!(
        (&made["org_slug"], &made["person"]["handle"], &made["person"]["role"], &made["person"]["email"]),
        (&json!("acme"), &json!("bob"), &json!("member"), &json!("bob@example.test"))
    );
    let bob = client(&org, &made);
    let me = bob.get("/v1/me").await.ok();
    assert_eq!((&me["email"], &me["person"]["id"]), (&json!("bob@example.test"), &made["person"]["id"]));
    let invites = org.me.get("/v1/invites").await.ok();
    assert_eq!(
        (&invites["invites"][0]["id"], &invites["invites"][0]["state"], &invites["invites"][0]["accepted_by"]),
        (&json!(id), &json!("accepted"), &made["person"]["id"])
    );
    assert!(invites.to_string().find("harbor_i_").is_none(), "a list never shows a code");

    // From now on the email is enough: no invite, no handle.
    let again = sign_in(&org, json!({"id_token": issuer.token("bob@example.test")})).await.ok();
    assert_eq!(again["person"]["id"], made["person"]["id"]);
    assert!(again["token"] != made["token"]);
}

/// The proof is good for some minutes, and may be left where another can read it: a page's storage, a log. A copy
/// gets no token where the first was given one. What it was never used for, it is still good for: another org, and
/// an org that asked for a handle or which org was meant.
#[tokio::test]
async fn an_id_token_signs_in_to_an_org_once() {
    let (issuer, acme) = trusting().await;
    let beta = acme.server.org("beta").await;
    invite(&acme.me, "bob@example.test", "member").await;
    invite(&beta.me, "bob@example.test", "member").await;
    let token = issuer.token("bob@example.test");
    let to = |org: &Org, more: Value| {
        let mut body = json!({"id_token": token, "org": org.id});
        body.as_object_mut().unwrap().extend(more.as_object().cloned().unwrap());
        body
    };

    sign_in(&acme, to(&acme, json!({}))).await.fails(422);
    let first = sign_in(&acme, to(&acme, json!({"handle": "bob"}))).await.ok();
    for _ in 0..2 {
        let why = sign_in(&acme, to(&acme, json!({}))).await.fails(401);
        assert_eq!(why, "the ID token is refused: it has already signed in to this space once; sign in again");
    }
    client(&acme, &first).get("/v1/me").await.ok();
    assert_eq!(client(&acme, &first).get("/v1/tokens").await.ok()["tokens"].as_array().unwrap().len(), 1);

    // The signature written another way is the same token.
    let (signed, signature) = token.rsplit_once('.').unwrap();
    sign_in(&acme, json!({"id_token": format!("{signed}.{signature}="), "org": acme.id})).await.fails(401);

    sign_in(&acme, to(&beta, json!({"handle": "bob"}))).await.ok();
    sign_in(&acme, to(&beta, json!({}))).await.fails(401);
    sign_in(&acme, json!({"id_token": issuer.token("bob@example.test"), "org": acme.id})).await.ok();
}

/// Asking which organizations an email is known to is only a question: it gives no token, makes no one, and leaves
/// the ID token good for the sign-in that follows.
#[tokio::test]
async fn an_id_token_lists_the_organizations_its_email_is_known_to_and_is_not_spent() {
    let (issuer, acme) = trusting().await;
    let beta = acme.server.org("beta").await;
    let gone = acme.server.org("gone").await;
    acme.server.org("other").await;
    let listed = async |token: &str| anyone(&acme).post("/v1/sign-in/organizations", json!({"id_token": token})).await;
    let named = |org: &Org, slug: &str| json!({"id": org.id, "slug": slug, "name": slug});

    // Known to no organization: an empty list, not a refusal.
    let token = issuer.token("bob@example.test");
    assert_eq!(listed(&token).await.ok(), json!({"email": "bob@example.test", "organizations": []}));

    // An open invite makes the email known, and so does being someone there. A person who was removed is not.
    invite(&acme.me, "Bob@Example.test", "member").await;
    invite(&beta.me, "bob@example.test", "admin").await;
    invite(&gone.me, "bob@example.test", "member").await;
    let there = sign_in(&gone, json!({"id_token": issuer.token("bob@example.test"), "org": gone.id, "handle": "bob"}))
        .await
        .ok();
    gone.me.post(&format!("/v1/people/{}/remove", there["person"]["id"].as_str().unwrap()), json!({})).await.ok();
    for _ in 0..2 {
        assert_eq!(
            listed(&token).await.ok(),
            json!({"email": "bob@example.test", "organizations": [named(&acme, "acme"), named(&beta, "beta")]}),
            "in the order of their slugs, as often as it is asked"
        );
    }
    assert_eq!(acme.me.get("/v1/people").await.ok()["people"].as_array().unwrap().len(), 1, "no one was made");
    assert_eq!(acme.me.get("/v1/invites").await.ok()["invites"][0]["state"], "open", "and no invite was used");

    // The same ID token still signs in, to each of them.
    let made = sign_in(&acme, json!({"id_token": token, "org": acme.id, "handle": "bob"})).await.ok();
    assert_eq!(made["person"]["handle"], "bob");
    sign_in(&acme, json!({"id_token": token, "org": beta.id, "handle": "bob"})).await.ok();
    // Spent on signing in, it still answers the question: the answer is nothing to sign in with.
    assert_eq!(listed(&token).await.ok()["organizations"].as_array().unwrap().len(), 2);

    // What is not a good ID token is refused as a sign-in refuses it.
    assert!(listed("a.b.c").await.fails(401).contains("that ID token was not accepted"));
    let (signed, _) = token.rsplit_once('.').unwrap();
    listed(&format!("{signed}.AAAA")).await.fails(401);
    assert_eq!(anyone(&acme).post("/v1/sign-in/organizations", json!({})).await.fails(422), "send an `id_token`");

    // A server that trusts no issuer has no one to believe an ID token from.
    let plain = Org::new().await;
    let why = anyone(&plain).post("/v1/sign-in/organizations", json!({"id_token": token})).await.fails(403);
    assert!(why.contains("trusts no issuer"), "{why}");
}

/// Making an organization or a person says a name is taken, but not by which id. Whoever made one and did not hear the
/// answer, as an installer that was stopped, finds it again by its name.
#[tokio::test]
async fn the_admin_finds_an_organization_by_its_slug_and_a_person_by_their_handle() {
    let acme = Org::new().await;
    let beta = acme.server.org("beta").await;
    let admin = acme.server.admin();

    assert_eq!(
        admin.get("/v1/admin/organizations?slug=beta").await.ok(),
        json!({"slug": "beta", "organizations": [{"id": beta.id, "slug": "beta", "name": "beta"}]})
    );
    assert_eq!(
        admin.get("/v1/admin/organizations?slug=nobody").await.ok(),
        json!({"slug": "nobody", "organizations": []})
    );
    admin.get("/v1/admin/organizations?slug=Not%20A%20Slug").await.fails(422);

    let made = admin
        .post(&format!("/v1/admin/orgs/{}/people", beta.id), json!({"handle": "setup", "name": "Setup"}))
        .await
        .ok();
    let found = admin.get(&format!("/v1/admin/orgs/{}/people?handle=setup", beta.id)).await.ok();
    assert_eq!(found["people"].as_array().map(Vec::len), Some(1), "{found}");
    assert_eq!(found["people"][0]["id"], made["id"]);
    assert_eq!(found["people"][0]["role"], "admin");
    // The same handle in another organization is someone else, or no one.
    let elsewhere = admin.get(&format!("/v1/admin/orgs/{}/people?handle=setup", acme.id)).await.ok();
    assert_eq!(elsewhere, json!({"handle": "setup", "people": []}));
    assert_eq!(admin.get(&format!("/v1/admin/orgs/{}/people", beta.id)).await.fails(422), "say who: ?handle=");

    // Not for a person of an organization, admin of it or not.
    acme.me.get("/v1/admin/organizations?slug=beta").await.fails(401);
    beta.me.get(&format!("/v1/admin/orgs/{}/people?handle=setup", beta.id)).await.fails(401);
}

/// Whoever runs the server can ask the same of any email, with the admin token and nothing of the person's.
#[tokio::test]
async fn the_admin_lists_the_organizations_an_email_is_known_to() {
    let acme = Org::new().await;
    let beta = acme.server.org("beta").await;
    let known = async |email: &str| acme.server.admin().get(&format!("/v1/admin/organizations?email={email}")).await;
    assert_eq!(known("bob@example.test").await.ok(), json!({"email": "bob@example.test", "organizations": []}));

    invite(&beta.me, "bob@example.test", "member").await;
    assert_eq!(
        known("Bob@Example.test").await.ok(),
        json!({"email": "bob@example.test", "organizations": [{"id": beta.id, "slug": "beta", "name": "beta"}]}),
        "however the email is written"
    );

    let which = "say which: ?email= for those an email is known to, or ?slug= for the one of that name";
    assert_eq!(acme.server.admin().get("/v1/admin/organizations").await.fails(422), which);
    assert_eq!(
        acme.server.admin().get("/v1/admin/organizations?email=bob@example.test&slug=beta").await.fails(422),
        which
    );
    acme.server.admin().get("/v1/admin/organizations?email=nobody").await.fails(422);
    // Not for a person of an organization, admin of it or not.
    acme.me.get("/v1/admin/organizations?email=bob@example.test").await.fails(401);
    anyone(&acme).get("/v1/admin/organizations?email=bob@example.test").await.fails(401);
}

/// Shown many times at once, it still gives one token.
#[tokio::test]
async fn an_id_token_shown_many_times_at_once_gives_one_token() {
    let (issuer, org) = trusting().await;
    invite(&org.me, "bob@example.test", "member").await;
    let made = sign_in(&org, json!({"id_token": issuer.token("bob@example.test"), "handle": "bob"})).await.ok();
    let token = issuer.token("bob@example.test");
    let all = futures_util::future::join_all((0..10).map(|_| sign_in(&org, json!({"id_token": token})))).await;
    assert_eq!(all.iter().filter(|r| r.status == 200).count(), 1);
    assert_eq!(all.iter().filter(|r| r.status == 401).count(), 9);
    assert_eq!(client(&org, &made).get("/v1/tokens").await.ok()["tokens"].as_array().unwrap().len(), 2);
}

/// Okta leaves `email_verified` out of an ID token it gives with an access token. A server told to takes such an
/// email as verified, and still refuses one the token says is not.
#[tokio::test]
async fn an_id_token_with_no_word_on_its_email_is_refused_and_told_of_the_setting() {
    let (issuer, org) = trusting().await;
    invite(&org.me, "bob@example.test", "member").await;
    let mut claims = issuer.claims("bob@example.test");
    claims.as_object_mut().unwrap().remove("email_verified");
    let refused = sign_in(&org, json!({"id_token": issuer.sign(&claims), "handle": "bob"})).await.fails(401);
    assert!(refused.contains("does not say its email is verified"), "{refused}");
    assert!(refused.contains("SB_OIDC_EMAIL_VERIFIED=assumed"), "{refused}");
}

#[tokio::test]
async fn an_issuer_that_leaves_the_word_out_is_believed_only_where_the_server_is_told_to() {
    let issuer = Issuer::start();
    let oidc = switchboard::OidcConfig {
        issuer: issuer.url.clone(),
        audience: AUDIENCE.into(),
        amr: None,
        email_assumed: true,
        everyone_joins: None,
        sessions: None,
    };
    let org = TestServer::trusting(oidc, &[ORIGIN]).await.org("acme").await;
    invite(&org.me, "bob@example.test", "member").await;
    let with = |word: Value| {
        let mut claims = issuer.claims("bob@example.test");
        claims.as_object_mut().unwrap().insert("email_verified".into(), word);
        issuer.sign(&claims)
    };

    let refused = sign_in(&org, json!({"id_token": with(json!(false)), "handle": "bob"})).await.fails(401);
    assert!(refused.contains("not verified"), "{refused}");
    let null = sign_in(&org, json!({"id_token": with(Value::Null), "handle": "bob"})).await.fails(401);
    assert!(null.contains("not verified"), "{null}");
    let mut claims = issuer.claims("bob@example.test");
    claims.as_object_mut().unwrap().remove("email_verified");
    let unsaid = sign_in(&org, json!({"id_token": issuer.sign(&claims), "handle": "bob"})).await.ok();
    assert_eq!(unsaid["person"]["handle"], "bob");
}

#[tokio::test]
async fn an_email_in_two_orgs_says_which_one_it_means() {
    let (issuer, acme) = trusting().await;
    let beta = acme.server.org("beta").await;
    invite(&acme.me, "bob@example.test", "member").await;
    invite(&beta.me, "bob@example.test", "admin").await;
    let token = issuer.token("bob@example.test");

    let which = sign_in(&acme, json!({"id_token": token, "handle": "bob"})).await;
    assert_eq!((which.status, &which.body["needs"]), (409, &json!("org")));
    let slugs: Vec<&str> = which.body["orgs"].as_array().unwrap().iter().map(|o| o["slug"].as_str().unwrap()).collect();
    assert_eq!(slugs, ["acme", "beta"]);

    let in_beta = sign_in(&acme, json!({"id_token": token, "handle": "bob", "org": beta.id})).await.ok();
    assert_eq!((&in_beta["org_slug"], &in_beta["person"]["role"]), (&json!("beta"), &json!("admin")));
    assert_eq!(
        client(&acme, &in_beta).get("/v1/people").await.ok()["people"].as_array().unwrap().len(),
        2,
        "the token is for beta and sees beta's people"
    );
}

#[rstest]
#[case::from_another_issuer(json!({"iss": "https://elsewhere.test"}), "another issuer")]
#[case::for_another_app(json!({"aud": ["another-app"]}), "another app")]
#[case::expired(json!({"iat": now() - 500, "exp": now() - 200}), "expired")]
#[case::made_long_ago(json!({"iat": now() - 3600, "exp": now() + 3600}), "too old")]
#[case::made_who_knows_when(json!({"iat": null}), "too old")]
#[case::an_unverified_email(json!({"email_verified": false}), "not verified")]
#[case::a_null_for_the_verified_email(json!({"email_verified": null}), "not verified")]
#[case::no_email(json!({"email": null}), "no email")]
#[case::a_sign_in_that_skipped_the_code(json!({"amr": []}), "`otp`")]
#[case::a_sign_in_by_another_means(json!({"amr": ["pwd"]}), "`otp`")]
#[tokio::test]
async fn an_id_token_that_is_wrong_in_any_way_is_refused(#[case] change: Value, #[case] why: &str) {
    let (issuer, org) = trusting().await;
    invite(&org.me, "bob@example.test", "member").await;
    let mut claims = issuer.claims("bob@example.test");
    claims.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
    let refused = sign_in(&org, json!({"id_token": issuer.sign(&claims), "handle": "bob"})).await.fails(401);
    assert!(refused.contains(why), "{refused}");
    assert_eq!(
        org.me.get("/v1/invites").await.ok()["invites"][0]["state"],
        "open",
        "and the invite is still there for the real bob"
    );
}

#[tokio::test]
async fn an_id_token_no_key_of_the_issuer_signed_is_refused() {
    let (issuer, org) = trusting().await;
    invite(&org.me, "bob@example.test", "member").await;

    // The claims of one token under the signature of another.
    let (bobs, eves) = (issuer.token("bob@example.test"), issuer.token("eve@example.test"));
    let forged = format!("{}.{}", bobs.rsplit_once('.').unwrap().0, eves.rsplit_once('.').unwrap().1);
    assert!(
        sign_in(&org, json!({"id_token": forged, "handle": "bob"})).await.fails(401).contains("signature is wrong")
    );

    // Signed with a secret anyone could pick, such as the issuer's public key.
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
    header.kid = Some("test".into());
    let shared = jsonwebtoken::encode(
        &header,
        &issuer.claims("bob@example.test"),
        &jsonwebtoken::EncodingKey::from_secret(b"anything").unwrap(),
    )
    .unwrap();
    assert!(
        sign_in(&org, json!({"id_token": shared, "handle": "bob"}))
            .await
            .fails(401)
            .contains("not signed with a key pair")
    );

    assert!(
        sign_in(&org, json!({"id_token": "not a token", "handle": "bob"}))
            .await
            .fails(401)
            .contains("not a signed token")
    );
}

#[tokio::test]
async fn a_proved_email_no_one_invited_is_not_let_in() {
    let (issuer, org) = trusting().await;
    let stranger = issuer.token("eve@example.test");
    assert!(
        sign_in(&org, json!({"id_token": stranger, "handle": "eve"})).await.fails(403).contains("no invite is open")
    );
    assert!(
        sign_in(&org, json!({"id_token": stranger, "handle": "eve", "org": org.id}))
            .await
            .fails(403)
            .contains("no invite is open")
    );

    // Where an issuer is trusted, holding a code proves nothing: the email must be proved.
    let (_, code) = invite(&org.me, "bob@example.test", "member").await;
    assert!(sign_in(&org, json!({"invite": code, "handle": "bob"})).await.fails(403).contains("through its issuer"));
    sign_in(&org, json!({"id_token": stranger, "invite": code})).await.fails(422);
    sign_in(&org, json!({})).await.fails(422);
}

#[tokio::test]
async fn with_no_issuer_an_invites_code_signs_in_once() {
    let org = Org::new().await;
    assert_eq!(anyone(&org).get("/v1/sign-in").await.ok(), json!({"invite": true}));
    let (_, code) = invite(&org.me, "bob@example.test", "admin").await;
    let checked = anyone(&org).post("/v1/invites/check", json!({"code": code})).await.ok();
    assert_eq!(
        (&checked["open"], &checked["email"], &checked["role"], &checked["org_slug"]),
        (&json!(true), &json!("bob@example.test"), &json!("admin"), &json!("acme"))
    );

    let first = sign_in(&org, json!({"invite": code})).await;
    assert_eq!((first.status, &first.body["needs"]), (422, &json!("handle")), "asking what to send uses nothing up");
    let made = sign_in(&org, json!({"invite": code, "handle": "bob"})).await.ok();
    assert_eq!(
        (&made["person"]["handle"], &made["person"]["name"], &made["person"]["role"]),
        (&json!("bob"), &json!("bob"), &json!("admin"))
    );
    client(&org, &made).get("/v1/me").await.ok();

    assert!(sign_in(&org, json!({"invite": code, "handle": "bob2"})).await.fails(401).contains("not open"));
    assert_eq!(anyone(&org).post("/v1/invites/check", json!({"code": code})).await.ok(), json!({"open": false}));
    assert_eq!(org.me.get("/v1/people").await.ok()["people"].as_array().unwrap().len(), 2);

    // A server that trusts no issuer has no one to believe an ID token from.
    assert!(sign_in(&org, json!({"id_token": "a.b.c"})).await.fails(403).contains("trusts no issuer"));
}

#[tokio::test]
async fn an_invite_that_expired_or_was_revoked_or_replaced_lets_no_one_in() {
    let org = Org::new().await;
    let (_, expired) = invite(&org.me, "ann@example.test", "member").await;
    sql(&org, "UPDATE invite SET created_at = now() - interval '2 days', expires_at = now() - interval '1 day'").await;
    sign_in(&org, json!({"invite": expired, "handle": "ann"})).await.fails(401);

    let (id, revoked) = invite(&org.me, "bob@example.test", "member").await;
    assert_eq!(org.me.post(&format!("/v1/invites/{id}/revoke"), json!({})).await.ok()["state"], "revoked");
    sign_in(&org, json!({"invite": revoked, "handle": "bob"})).await.fails(401);
    org.me.post(&format!("/v1/invites/{id}/revoke"), json!({})).await.fails(404);

    // Inviting an email again takes the earlier invite back, so only the newest code works.
    let (_, older) = invite(&org.me, "cat@example.test", "member").await;
    let (_, newer) = invite(&org.me, "cat@example.test", "admin").await;
    sign_in(&org, json!({"invite": older, "handle": "cat"})).await.fails(401);
    assert_eq!(sign_in(&org, json!({"invite": newer, "handle": "cat"})).await.ok()["person"]["role"], "admin");

    let list = org.me.get("/v1/invites").await.ok();
    let mut seen: Vec<(String, String)> = list["invites"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["email"].as_str().unwrap().to_owned(), i["state"].as_str().unwrap().to_owned()))
        .collect();
    seen.sort();
    let seen: Vec<(&str, &str)> = seen.iter().map(|(e, s)| (e.as_str(), s.as_str())).collect();
    assert_eq!(
        seen,
        [
            ("ann@example.test", "expired"),
            ("bob@example.test", "revoked"),
            ("cat@example.test", "accepted"),
            ("cat@example.test", "revoked")
        ]
    );
}

#[rstest]
#[case::not_an_email(json!({"email": "bob"}), "not an email")]
#[case::two_ats(json!({"email": "bob@a@b"}), "not an email")]
#[case::an_unknown_role(json!({"email": "bob@example.test", "role": "owner"}), "a role is")]
#[case::open_too_long(json!({"email": "bob@example.test", "days": 31}), "1 to 30 days")]
#[case::open_no_time(json!({"email": "bob@example.test", "days": 0}), "1 to 30 days")]
#[tokio::test]
async fn an_invite_that_makes_no_sense_is_refused(#[case] body: Value, #[case] why: &str) {
    let org = Org::new().await;
    let refused = org.me.post("/v1/invites", body).await.fails(422);
    assert!(refused.contains(why), "{refused}");
}

#[tokio::test]
async fn only_an_admin_invites_and_removes_and_sees_emails() {
    let org = Org::new().await;
    let (_, code) = invite(&org.me, "bob@example.test", "member").await;
    let made = sign_in(&org, json!({"invite": code, "handle": "bob"})).await.ok();
    let (bob, bob_id) = (client(&org, &made), made["person"]["id"].as_str().unwrap());
    let (_, code) = invite(&org.me, "cat@example.test", "member").await;
    sign_in(&org, json!({"invite": code, "handle": "cat"})).await.ok();
    let (id, _) = invite(&org.me, "dan@example.test", "member").await;

    for who in [&bob, &org.runner] {
        who.post("/v1/invites", json!({"email": "eve@example.test"})).await.fails(403);
        who.get("/v1/invites").await.fails(403);
        who.post(&format!("/v1/invites/{id}/revoke"), json!({})).await.fails(403);
        who.post(&format!("/v1/people/{}/remove", org.me_id), json!({})).await.fails(403);
        who.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "admin"})).await.fails(403);
        who.put(&format!("/v1/people/{bob_id}/email"), json!({"email": "eve@example.test"})).await.fails(403);
        who.get("/v1/tokens?all=1").await.fails(403);
    }

    let emails = |people: &Value| -> Vec<(String, Value)> {
        people["people"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p["handle"].as_str().unwrap().to_owned(), p["email"].clone()))
            .collect()
    };
    assert_eq!(
        emails(&bob.get("/v1/people").await.ok()),
        [("bob".into(), json!("bob@example.test")), ("cat".into(), Value::Null), ("me".into(), Value::Null)],
        "a member sees their own and no one else's"
    );
    assert_eq!(
        emails(&org.me.get("/v1/people").await.ok()),
        [
            ("bob".into(), json!("bob@example.test")),
            ("cat".into(), json!("cat@example.test")),
            ("me".into(), Value::Null)
        ],
        "an admin sees them all"
    );
    for seen in [
        bob.get("/v1/directory").await.ok(),
        org.runner.get("/v1/directory").await.ok(),
        org.me.get("/v1/directory").await.ok(),
        json!(org.log().await),
    ] {
        assert!(!seen.to_string().contains("example.test"), "no email is in the directory or the log: {seen}");
    }
}

#[tokio::test]
async fn a_role_change_and_a_removal_are_on_the_stream_and_end_what_the_person_held() {
    let org = Org::new().await;
    let (_, code) = invite(&org.me, "bob@example.test", "member").await;
    let made = sign_in(&org, json!({"invite": code, "handle": "bob"})).await.ok();
    let (bob, bob_id) = (client(&org, &made), made["person"]["id"].as_str().unwrap());
    let mut mine = org.me.stream(None).await;
    let mut bobs = Client::new(&org.server.another().await, &bob.token).stream(None).await;
    let about_bob = |e: &Value| e["kind"] == "actor.changed" && e["body"]["id"] == bob_id;

    assert_eq!(org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "admin"})).await.ok()["role"], "admin");
    assert_eq!(mine.until(about_bob).await["body"]["role"], "admin");
    bob.get("/v1/invites").await.ok();
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    assert_eq!(mine.until(about_bob).await["body"]["role"], "member");
    let before = org.log().await.len();
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    assert_eq!(org.log().await.len(), before, "saying what is already so writes nothing");

    let removed = org.me.post(&format!("/v1/people/{bob_id}/remove"), json!({})).await.ok();
    assert!(removed["removed_at"].is_string());
    let said = mine.until(about_bob).await;
    assert!(said["body"]["removed_at"].is_string() && said["body"].get("email").is_none(), "{said}");
    assert_eq!(bobs.closed().await.0, 4001, "their stream closes, on whichever instance it is");
    bob.get("/v1/me").await.fails(401);
    let dir = org.me.get("/v1/directory").await.ok().to_string();
    assert!(dir.contains(bob_id), "they stay in the directory, so what they said still has a name");
    let tokens = org.me.get("/v1/tokens?all=1").await.ok();
    assert!(
        tokens["tokens"].as_array().unwrap().iter().filter(|t| t["person"] == bob_id).all(|t| t["state"] == "revoked"),
        "{tokens}"
    );
    org.server.admin().post(&format!("/v1/admin/orgs/{}/tokens", org.id), json!({"person": bob_id})).await.fails(403);

    // An invite brings them back as who they were.
    let (_, code) = invite(&org.me, "bob@example.test", "admin").await;
    let back = sign_in(&org, json!({"invite": code})).await.ok();
    assert_eq!(
        (&back["person"]["id"], &back["person"]["role"], &back["person"]["removed_at"]),
        (&json!(bob_id), &json!("admin"), &Value::Null)
    );
    assert_eq!(mine.until(about_bob).await["body"]["removed_at"], Value::Null);
}

#[tokio::test]
async fn a_removed_person_cannot_sign_in_with_their_email() {
    let (issuer, org) = trusting().await;
    invite(&org.me, "bob@example.test", "member").await;
    let made = sign_in(&org, json!({"id_token": issuer.token("bob@example.test"), "handle": "bob"})).await.ok();
    org.me.post(&format!("/v1/people/{}/remove", made["person"]["id"].as_str().unwrap()), json!({})).await.ok();
    sign_in(&org, json!({"id_token": issuer.token("bob@example.test")})).await.fails(403);
    assert!(
        sign_in(&org, json!({"id_token": issuer.token("bob@example.test"), "org": org.id}))
            .await
            .fails(403)
            .contains("removed")
    );
}

#[tokio::test]
async fn an_org_always_has_an_admin() {
    let org = Org::new().await;
    assert!(
        org.me.post(&format!("/v1/people/{}/remove", org.me_id), json!({})).await.fails(409).contains("only admin")
    );
    assert!(
        org.me
            .put(&format!("/v1/people/{}/role", org.me_id), json!({"role": "member"}))
            .await
            .fails(409)
            .contains("only admin")
    );
    org.me.put(&format!("/v1/people/{}/role", org.me_id), json!({"role": "owner"})).await.fails(422);
    org.me.post(&format!("/v1/people/{}/remove", org.runner_id), json!({})).await.fails(404);

    // Someone the server's admin makes is an admin, so now there are two and either can go.
    let (bob, bob_id) = org.person("bob").await;
    bob.put(&format!("/v1/people/{}/role", org.me_id), json!({"role": "member"})).await.ok();
    org.me.post("/v1/invites", json!({"email": "eve@example.test"})).await.fails(403);
    assert!(bob.post(&format!("/v1/people/{bob_id}/remove"), json!({})).await.fails(409).contains("only admin"));
}

/// Deleting an account is the person's own to do. It signs them out everywhere and forgets their email, so the same
/// email invited later is someone new. What they said keeps its name.
#[tokio::test]
async fn a_person_deletes_their_own_account_and_their_email_is_forgotten() {
    let (issuer, org) = trusting().await;
    invite(&org.me, "bob@example.test", "member").await;
    let made = sign_in(&org, json!({"id_token": issuer.token("bob@example.test"), "handle": "bob"})).await.ok();
    let (bob, bob_id) = (client(&org, &made), made["person"]["id"].as_str().unwrap());
    let mut mine = org.me.stream(None).await;
    let mut bobs = Client::new(&org.server.another().await, &bob.token).stream(None).await;
    org.runner.post("/v1/me/delete", json!({})).await.fails(403);

    let gone = bob.post("/v1/me/delete", json!({})).await.ok();
    assert!(gone["removed_at"].is_string() && gone["email"].is_null(), "{gone}");
    let said = mine.until(|e| e["kind"] == "actor.changed" && e["body"]["id"] == bob_id).await;
    assert!(said["body"]["removed_at"].is_string(), "{said}");
    assert_eq!(bobs.closed().await.0, 4001, "their stream closes, on whichever instance it is");
    bob.get("/v1/me").await.fails(401);
    let people = org.me.get("/v1/people").await.ok();
    let theirs = people["people"].as_array().unwrap().iter().find(|p| p["id"] == bob_id).unwrap();
    assert_eq!((&theirs["handle"], &theirs["email"]), (&json!("bob"), &Value::Null), "the name stays, the email goes");
    let invites = org.me.get("/v1/invites").await.ok().to_string();
    assert!(!invites.contains("bob@example.test"), "{invites}");

    // The email is no one's now: without an invite it signs no one in, and with one it is a new person.
    sign_in(&org, json!({"id_token": issuer.token("bob@example.test"), "org": org.id})).await.fails(403);
    invite(&org.me, "bob@example.test", "member").await;
    let again = sign_in(&org, json!({"id_token": issuer.token("bob@example.test"), "handle": "bobby"})).await.ok();
    assert_ne!(again["person"]["id"], json!(bob_id));
}

/// An org with people in it keeps an admin, so its only admin hands that on before deleting their account. The last
/// person of all has no one to hand it to, and may go.
#[tokio::test]
async fn an_only_admin_deletes_their_account_once_nobody_else_is_in_the_org() {
    let org = Org::new().await;
    let (_, code) = invite(&org.me, "bob@example.test", "member").await;
    let bob = client(&org, &sign_in(&org, json!({"invite": code, "handle": "bob"})).await.ok());
    assert!(org.me.post("/v1/me/delete", json!({})).await.fails(409).contains("you are the space's only admin"));
    bob.post("/v1/me/delete", json!({})).await.ok();
    let (_, open) = invite(&org.me, "carol@example.test", "member").await;
    org.me.post("/v1/me/delete", json!({})).await.ok();
    org.me.get("/v1/me").await.fails(401);
    // An invite left open would bring someone into an org with no admin, so it went with the last person.
    sign_in(&org, json!({"invite": open, "handle": "carol"})).await.fails(401);
}

/// Someone made without an email, such as an org's first person, proves one so they can sign in with it.
#[tokio::test]
async fn a_person_made_without_an_email_proves_one() {
    let (issuer, org) = trusting().await;
    sign_in(&org, json!({"id_token": issuer.token("me@example.test")})).await.fails(403);
    let mine = format!("/v1/people/{}/email", org.me_id);
    let proof = issuer.token("Me@Example.test");
    assert_eq!(org.me.put(&mine, json!({"id_token": proof})).await.ok()["email"], "me@example.test");
    // Spent, as a sign-in is: a copy of it proves nothing again, here or at the door.
    assert!(org.me.put(&mine, json!({"id_token": proof})).await.fails(401).contains("already been used"));
    sign_in(&org, json!({"id_token": proof})).await.fails(401);
    let (bob, bob_id) = org.person("bob").await;
    let bobs = format!("/v1/people/{bob_id}/email");
    assert!(
        bob.put(&bobs, json!({"id_token": issuer.token("me@example.test")})).await.fails(409).contains("someone else")
    );
    bob.put(&bobs, json!({"id_token": "nope"})).await.fails(401);
    bob.put(&bobs, json!({"id_token": issuer.token("bob@example.test"), "email": "bob@example.test"})).await.fails(422);

    let before = org.log().await.len();
    let made = sign_in(&org, json!({"id_token": issuer.token("me@example.test")})).await.ok();
    assert_eq!(made["person"]["id"], org.me_id.as_str());
    assert_eq!(org.log().await.len(), before, "signing in changes nothing anyone is told of");

    // The server's admin can give the email as it makes the person.
    let p = org
        .server
        .admin()
        .post(
            &format!("/v1/admin/orgs/{}/people", org.id),
            json!({"handle": "cat", "name": "Cat", "email": "cat@example.test"}),
        )
        .await
        .ok();
    assert_eq!(
        sign_in(&org, json!({"id_token": issuer.token("cat@example.test")})).await.ok()["person"]["id"],
        p["id"]
    );
}

/// An email decides who signs in. Where an issuer is trusted, an admin who could give someone's account an
/// address of their own could sign in as that person: their conversations, their runners. So an admin can give
/// none, not even with a proof of their own, and can only take one away.
#[tokio::test]
async fn an_admin_cannot_give_someone_elses_account_an_address() {
    let (issuer, org) = trusting().await;
    invite(&org.me, "bob@example.test", "member").await;
    let made = sign_in(&org, json!({"id_token": issuer.token("bob@example.test"), "handle": "bob"})).await.ok();
    let bobs = format!("/v1/people/{}/email", made["person"]["id"].as_str().unwrap());
    let (_, cat_id) = org.person("cat").await;
    let cats = format!("/v1/people/{cat_id}/email");

    for path in [&bobs, &cats] {
        assert!(
            org.me
                .put(path, json!({"email": "mallory@example.test"}))
                .await
                .fails(403)
                .contains("is proved, not given")
        );
        assert!(
            org.me
                .put(path, json!({"id_token": issuer.token("mallory@example.test")}))
                .await
                .fails(403)
                .contains("only the person themself")
        );
    }
    sign_in(&org, json!({"id_token": issuer.token("mallory@example.test")})).await.fails(403);
    assert_eq!(org.me.get("/v1/people").await.ok().to_string().matches("mallory").count(), 0);

    // Taken away, he is no account here either, so the account he was does not sign in as him.
    assert_eq!(org.me.put(&bobs, json!({"email": null})).await.ok()["email"], Value::Null);
    sign_in(&org, json!({"id_token": issuer.token("bob@example.test")})).await.fails(403);
}

/// Where no issuer is trusted, the admin hands out the invites that sign people in, and gives emails as well.
#[tokio::test]
async fn with_no_issuer_an_admin_gives_an_email() {
    let org = Org::new().await;
    let (bob, bob_id) = org.person("bob").await;
    let bobs = format!("/v1/people/{bob_id}/email");
    assert_eq!(org.me.put(&bobs, json!({"email": "Bob@Example.test"})).await.ok()["email"], "bob@example.test");
    assert!(org.me.put(&bobs, json!({"email": "me@example.test"})).await.ok()["email"] == "me@example.test");
    org.me.put(&bobs, json!({"email": "nope"})).await.fails(422);
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    bob.put(&bobs, json!({"email": "bob@example.test"})).await.fails(403);
    assert!(org.me.put(&bobs, json!({"id_token": "a.b.c"})).await.fails(403).contains("trusts no issuer"));
}

#[tokio::test]
async fn an_invite_for_someone_already_here_signs_them_in() {
    let org = Org::new().await;
    org.me.put(&format!("/v1/people/{}/email", org.me_id), json!({"email": "me@example.test"})).await.ok();
    let (_, code) = invite(&org.me, "me@example.test", "member").await;
    let before = org.log().await.len();
    let made = sign_in(&org, json!({"invite": code, "handle": "ignored"})).await.ok();
    assert_eq!(
        (&made["person"]["id"], &made["person"]["handle"], &made["person"]["role"]),
        (&json!(org.me_id), &json!("me"), &json!("admin")),
        "who they are does not change"
    );
    assert_eq!(org.log().await.len(), before);
    let next = org.say(&org.me_id, "still in order").await;
    assert_eq!(next["seq"].as_i64().unwrap(), before as i64 + 1, "and no place in the log was used up");
}

#[tokio::test]
async fn an_admin_sees_and_revokes_any_token_of_the_org() {
    let org = Org::new().await;
    let (_, code) = invite(&org.me, "bob@example.test", "member").await;
    let made = sign_in(&org, json!({"invite": code, "handle": "bob", "label": "laptop"})).await.ok();
    let bob = client(&org, &made);
    assert_eq!(org.me.get("/v1/tokens").await.ok()["tokens"].as_array().unwrap().len(), 1);
    let all = org.me.get("/v1/tokens?all=1").await.ok();
    assert_eq!(all["tokens"].as_array().unwrap().len(), 3, "mine, the runner's and bob's: {all}");
    assert!(all.to_string().find("harbor_").is_none());

    let mine = org.me.get("/v1/me").await.ok()["token"]["id"].as_str().unwrap().to_owned();
    bob.post(&format!("/v1/tokens/{mine}/revoke"), json!({})).await.fails(404);
    org.me.post(&format!("/v1/tokens/{}/revoke", made["id"].as_str().unwrap()), json!({})).await.ok();
    bob.get("/v1/me").await.fails(401);
}

#[tokio::test]
async fn a_page_at_an_allowed_origin_may_call_and_no_other() {
    let (_issuer, org) = trusting().await;
    let http = reqwest::Client::new();
    let allowed = |origin: &'static str| {
        let (http, url) = (http.clone(), format!("{}/v1/sign-in", org.url()));
        async move {
            http.get(url)
                .header("origin", origin)
                .send()
                .await
                .unwrap()
                .headers()
                .get("access-control-allow-origin")
                .map(|v| v.to_str().unwrap().to_owned())
        }
    };
    assert_eq!(allowed(ORIGIN).await.as_deref(), Some(ORIGIN));
    assert_eq!(allowed("https://elsewhere.test").await, None);

    let asked = http
        .request(reqwest::Method::OPTIONS, format!("{}/v1/invites", org.url()))
        .header("origin", ORIGIN)
        .header("access-control-request-method", "POST")
        .header("access-control-request-headers", "authorization,content-type")
        .send()
        .await
        .unwrap();
    let allows = asked.headers().get("access-control-allow-headers").unwrap().to_str().unwrap().to_lowercase();
    assert!(
        asked.status().is_success() && allows.contains("authorization") && allows.contains("content-type"),
        "{allows}"
    );

    let plain = Org::new().await;
    let none = http.get(format!("{}/v1/sign-in", plain.url())).header("origin", ORIGIN).send().await.unwrap();
    assert_eq!(none.headers().get("access-control-allow-origin"), None, "a server told of no origins allows none");
}

/// A member who signed in with an invite, and their id.
async fn member(org: &Org, handle: &str) -> (Client, String) {
    let (_, code) = invite(&org.me, &format!("{handle}@example.test"), "member").await;
    let made = sign_in(org, json!({"invite": code, "handle": handle})).await.ok();
    (client(org, &made), made["person"]["id"].as_str().unwrap().to_owned())
}

/// `who` makes a runner of their own. Gives it signed in, and its id.
async fn runner_of(org: &Org, who: &Client, name: &str) -> (Client, String) {
    let r = who.post("/v1/runners", json!({"name": name})).await.ok();
    (Client::new(org.url(), r["token"].as_str().unwrap()), r["id"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn a_member_removes_only_their_own_runner() {
    let org = Org::new().await;
    let (bob, _) = member(&org, "bob").await;
    let (cat, _) = member(&org, "cat").await;
    let (_, bobs) = runner_of(&org, &bob, "bob's laptop").await;
    assert!(cat.post(&format!("/v1/runners/{bobs}/remove"), json!({})).await.fails(403).contains("owner"));
    bob.post(&format!("/v1/runners/{}/remove", org.runner_id), json!({})).await.fails(403);
    org.runner.get("/v1/me").await.ok();
    // Two runners that are in the org cannot share a name. One that was removed no longer holds its name.
    assert!(bob.post("/v1/runners", json!({"name": "bob's laptop"})).await.fails(409).contains("already exists"));
    bob.post(&format!("/v1/runners/{bobs}/remove"), json!({})).await.ok();
    let (_, again) = runner_of(&org, &bob, "bob's laptop").await;
    assert_ne!(again, bobs);
}

#[tokio::test]
async fn a_removed_persons_runners_go_with_them() {
    let org = Org::new().await;
    let (bob, bob_id) = member(&org, "bob").await;
    let (laptop, id) = runner_of(&org, &bob, "bob's laptop").await;
    let (mine, _) = runner_of(&org, &org.me, "mine").await;
    let mut its = Client::new(&org.server.another().await, &laptop.token).stream(None).await;
    let mut watching = org.me.stream(None).await;
    org.me.post(&format!("/v1/people/{bob_id}/remove"), json!({})).await.ok();
    assert_eq!(its.closed().await.0, 4001, "the runner's stream closes, on whichever instance it is");
    laptop.get("/v1/me").await.fails(401);
    // Its coming, on the other instance, may be told first.
    let told = watching
        .until(|e| e["kind"] == "runner.changed" && e["body"]["id"] == json!(id) && !e["body"]["deleted_at"].is_null())
        .await;
    assert!(told["body"]["deleted_at"].is_string(), "{told}");
    let left: Vec<String> = org.me.get("/v1/runners").await.ok()["runners"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(left, ["local", "mine"]);
    mine.get("/v1/me").await.ok();
    assert!(
        org.server
            .admin()
            .post(&format!("/v1/admin/orgs/{}/runners", org.id), json!({"name": "again", "owner": bob_id}))
            .await
            .fails(404)
            .contains("owner")
    );
}

/// No runner is made with no owner any more, but a database from before holds some, and may hold one opened to the
/// org by a runner that never said what it runs on. Each is made here as that database has it.
#[tokio::test]
async fn a_runner_from_before_that_is_the_orgs_takes_everyones_asks_and_an_open_one_its_owners() {
    let org = Org::new().await;
    let (bob, _) = member(&org, "bob").await;
    let (_, bobs) = runner_of(&org, &bob, "bob's laptop").await;
    let wren = bob.post("/v1/agents", json!({"handle": "wren", "name": "Wren", "runner": bobs})).await.ok();
    let ask = async |who: &Client, agent: &Value| who.post("/v1/messages", json!({"to": [agent], "text": "hi"})).await;
    ask(&org.me, &wren["id"]).await.fails(403);

    // Open to the org, by a runner that has not said it keeps to API keys: still its owner's alone, and the one
    // refused is told that it is the runner that is waited for.
    sql(&org, &format!("UPDATE runner SET open_to_org = true WHERE id = '{bobs}'")).await;
    let why = ask(&org.me, &wren["id"]).await.fails(403);
    assert!(why.contains("has not yet said it runs on API keys alone"), "{why}");
    ask(&bob, &wren["id"]).await.ok();
    // Nor does its owner take it back: a runner is as it was made.
    let why = bob.post(&format!("/v1/runners/{bobs}"), json!({"open_to_org": false})).await.fails(422);
    assert!(why.contains("from when it is made"), "{why}");

    // The org's own: a member fills it and asks what is on it, only an admin removes it, and it is nobody's to close.
    sql(&org, &format!("UPDATE runner SET owner_id = NULL WHERE id = '{}'", org.runner_id)).await;
    let fox = org.agent("fox").await;
    ask(&bob, &json!(fox)).await.ok();
    bob.post("/v1/agents", json!({"handle": "otter", "name": "Otter", "runner": org.runner_id})).await.ok();
    let hers = format!("/v1/agents/{}", wren["id"].as_str().unwrap());
    assert_eq!(bob.post(&hers, json!({"runner": org.runner_id})).await.ok()["runner"], json!(org.runner_id));
    let its = format!("/v1/runners/{}", org.runner_id);
    assert!(org.me.post(&its, json!({"open_to_org": false})).await.fails(422).contains("the space's own"));
    bob.post(&format!("{its}/remove"), json!({})).await.fails(403);
    org.me.post(&format!("{its}/remove"), json!({})).await.ok();
}

#[tokio::test]
async fn a_member_puts_agents_on_their_own_runner_and_not_on_anothers() {
    let org = Org::new().await;
    let (bob, _) = member(&org, "bob").await;
    let (_, bobs) = runner_of(&org, &bob, "bob's laptop").await;
    // Another person's machine is theirs alone, even to an admin.
    assert!(org.agent_with(json!({"handle": "fox", "runner": bobs})).await.fails(403).contains("owner"));
    let fox = bob.post("/v1/agents", json!({"handle": "fox", "name": "Fox", "runner": bobs})).await.ok();
    // The runner the org began with is its first person's, so a member neither makes an agent there, nor moves one
    // there, nor removes it.
    let why = bob.post("/v1/agents", json!({"handle": "otter", "name": "Otter", "runner": org.runner_id})).await;
    assert!(why.fails(403).contains("owner"));
    bob.post(&format!("/v1/agents/{}", fox["id"].as_str().unwrap()), json!({"runner": org.runner_id})).await.fails(403);
    bob.post(&format!("/v1/runners/{}/remove", org.runner_id), json!({})).await.fails(403);
}
