//! Who may join an org with no invite, where the server trusts an issuer: the emails it allows, and, if the server is
//! set so, everyone the issuer signs in. And the commands that add an org and its admins from the server itself.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::issuer::{AUDIENCE, Issuer};
use switchboard::testing::{Client, Org, Reply, TestServer};

/// An org, `acme`, on a server that trusts a test issuer, and lets everyone it signs in join `everyone`.
async fn trusting(everyone: Option<&str>) -> (Issuer, Org) {
    let issuer = Issuer::start();
    let oidc = switchboard::OidcConfig {
        issuer: issuer.url.clone(),
        audience: AUDIENCE.into(),
        amr: None,
        email_assumed: false,
        everyone_joins: everyone.map(Into::into),
        sessions: None,
    };
    let org = TestServer::trusting(oidc, &[]).await.org("acme").await;
    (issuer, org)
}

async fn sign_in(issuer: &Issuer, org: &Org, email: &str, handle: &str) -> Reply {
    let body = json!({"id_token": issuer.token(email), "handle": handle});
    Client::new(org.url(), "").post("/v1/sign-in", body).await
}

async fn allow(who: &Client, emails: &[&str], role: &str) -> Vec<String> {
    let done = who.post("/v1/allowed", json!({"emails": emails, "role": role})).await.ok();
    let result = |e: &Value| format!("{} {}", e["email"].as_str().unwrap(), e["result"].as_str().unwrap());
    done["emails"].as_array().unwrap().iter().map(result).collect()
}

async fn listed(who: &Client) -> Vec<(String, String)> {
    let list = who.get("/v1/allowed").await.ok();
    let pair = |a: &Value| (a["email"].as_str().unwrap().to_owned(), a["role"].as_str().unwrap().to_owned());
    list["allowed"].as_array().unwrap().iter().map(pair).collect()
}

#[tokio::test]
async fn an_allowed_email_joins_by_signing_in_and_is_then_off_the_list() {
    let (issuer, org) = trusting(None).await;
    sign_in(&issuer, &org, "bob@example.test", "bob").await.fails(403);
    let done = allow(&org.me, &[" Bob@Example.test", "ann@example.test", "bob@example.test"], "member").await;
    assert_eq!(done, ["ann@example.test allowed", "bob@example.test allowed"]);
    assert_eq!(listed(&org.me).await.len(), 2);

    // Someone new is asked for a handle first, and that uses nothing up.
    let new = json!({"id_token": issuer.token("bob@example.test")});
    Client::new(org.url(), "").post("/v1/sign-in", new).await.fails(422);
    let bob = sign_in(&issuer, &org, "bob@example.test", "bob").await.ok();
    assert_eq!((&bob["person"]["handle"], &bob["person"]["role"]), (&json!("bob"), &json!("member")));
    assert_eq!(listed(&org.me).await, [("ann@example.test".to_owned(), "member".to_owned())]);
    // And they sign in from then on as anyone does.
    sign_in(&issuer, &org, "bob@example.test", "bob").await.ok();
}

/// Being on the list once is not a way back in: whoever is removed stays out until someone allows them again.
#[tokio::test]
async fn a_removed_person_is_not_let_back_in_by_having_been_allowed() {
    let (issuer, org) = trusting(None).await;
    allow(&org.me, &["bob@example.test"], "member").await;
    let bob = sign_in(&issuer, &org, "bob@example.test", "bob").await.ok();
    let id = bob["person"]["id"].as_str().unwrap();
    org.me.post(&format!("/v1/people/{id}/remove"), json!({})).await.ok();
    sign_in(&issuer, &org, "bob@example.test", "bob").await.fails(403);

    // Nor by the same list sent again, as a deploy sends it. Bringing someone back is asked for.
    assert_eq!(allow(&org.me, &["bob@example.test"], "admin").await, ["bob@example.test removed"]);
    assert_eq!(listed(&org.me).await, []);
    sign_in(&issuer, &org, "bob@example.test", "bob").await.fails(403);
    let again = json!({"emails": ["bob@example.test"], "role": "admin", "bring_back": true});
    org.me.post("/v1/allowed", again).await.ok();
    let back = sign_in(&issuer, &org, "bob@example.test", "bob").await.ok();
    assert_eq!((&back["person"]["id"], &back["person"]["role"]), (&json!(id), &json!("admin")));
}

/// Someone who came in another way while their email was on the list, and was then removed, is out too.
#[tokio::test]
async fn an_email_allowed_and_then_claimed_goes_with_its_person() {
    let (issuer, org) = trusting(None).await;
    let (bob, id) = org.person("bob").await;
    allow(&org.me, &["bob@example.test"], "member").await;
    bob.put(&format!("/v1/people/{id}/email"), json!({"id_token": issuer.token("bob@example.test")})).await.ok();
    org.me.post(&format!("/v1/people/{id}/remove"), json!({})).await.ok();
    assert_eq!(listed(&org.me).await, []);
    sign_in(&issuer, &org, "bob@example.test", "bob2").await.fails(403);
}

/// The same list can be sent again and again: it makes people more than they were, and never less.
#[tokio::test]
async fn allowing_again_changes_nothing_but_can_make_an_admin() {
    let (issuer, org) = trusting(None).await;
    allow(&org.me, &["ann@example.test"], "admin").await;
    allow(&org.me, &["ann@example.test", "bob@example.test"], "member").await;
    assert_eq!(listed(&org.me).await[0].1, "admin");
    sign_in(&issuer, &org, "bob@example.test", "bob").await.ok();
    let before = org.log().await.len();
    assert_eq!(allow(&org.me, &["bob@example.test"], "member").await, ["bob@example.test already_in"]);
    assert_eq!(org.log().await.len(), before);
    assert_eq!(allow(&org.me, &["bob@example.test"], "admin").await, ["bob@example.test made_admin"]);
    let logged = org.log().await.pop().unwrap();
    assert_eq!((&logged["kind"], &logged["body"]["role"]), (&json!("actor.changed"), &json!("admin")));
    assert_eq!(logged["actor"], json!(org.me_id));
    assert_eq!(allow(&org.me, &["bob@example.test"], "member").await, ["bob@example.test already_in"]);
    let people = org.me.get("/v1/people").await.ok();
    let bob = people["people"].as_array().unwrap().iter().find(|p| p["handle"] == "bob").unwrap().clone();
    assert_eq!(bob["role"], "admin");
}

/// Someone already in the org proves an email that was allowed as an admin's: they are an admin, not just let by.
#[tokio::test]
async fn a_member_who_proves_an_email_allowed_as_an_admin_becomes_one() {
    let (issuer, org) = trusting(None).await;
    let hired = json!({"emails": ["bob@example.test"], "role": "member"});
    org.me.post("/v1/allowed", hired).await.ok();
    let bob = sign_in(&issuer, &org, "bob@example.test", "bob").await.ok();
    let bobs = Client::new(org.url(), bob["token"].as_str().unwrap());
    allow(&org.me, &["bob@new.test"], "admin").await;
    let mine = format!("/v1/people/{}/email", bob["person"]["id"].as_str().unwrap());
    // His account at the issuer is the one it was, with a new email.
    let renamed = || {
        let mut claims = issuer.claims("bob@new.test");
        claims["sub"] = json!("bob@example.test");
        issuer.sign(&claims)
    };
    bobs.put(&mine, json!({"id_token": renamed()})).await.ok();
    let again = Client::new(org.url(), "").post("/v1/sign-in", json!({"id_token": renamed()})).await.ok();
    assert_eq!(again["person"]["role"], "admin");
    assert_eq!(org.log().await.pop().unwrap()["body"]["role"], "admin");
    assert_eq!(listed(&org.me).await, []);
}

/// Whoever made an email an admin's is who the list names.
#[tokio::test]
async fn the_list_names_who_gave_the_role() {
    let (_issuer, org) = trusting(None).await;
    let path = format!("/v1/admin/orgs/{}/allowed", org.id);
    let by = async || org.me.get("/v1/allowed").await.ok()["allowed"][0]["allowed_by"].clone();
    allow(&org.me, &["eve@example.test"], "member").await;
    org.server.admin().post(&path, json!({"emails": ["eve@example.test"]})).await.ok();
    assert_eq!(by().await, json!(org.me_id));
    org.server.admin().post(&path, json!({"emails": ["eve@example.test"], "role": "admin"})).await.ok();
    assert_eq!(by().await, Value::Null);
}

#[tokio::test]
async fn an_email_is_taken_off_the_list() {
    let (issuer, org) = trusting(None).await;
    allow(&org.me, &["bob@example.test"], "member").await;
    let gone = org.me.post("/v1/allowed/remove", json!({"emails": ["bob@example.test", "no@example.test"]})).await.ok();
    assert_eq!(gone, json!({"removed": ["bob@example.test"]}));
    sign_in(&issuer, &org, "bob@example.test", "bob").await.fails(403);
}

#[tokio::test]
async fn only_an_admin_keeps_the_list_and_only_where_anissuer_is_trusted() {
    let (issuer, org) = trusting(None).await;
    allow(&org.me, &["bob@example.test"], "member").await;
    let member =
        Client::new(org.url(), sign_in(&issuer, &org, "bob@example.test", "bob").await.ok()["token"].as_str().unwrap());
    let one = json!({"emails": ["eve@example.test"]});
    member.get("/v1/allowed").await.fails(403);
    member.post("/v1/allowed", one.clone()).await.fails(403);
    member.post("/v1/allowed/remove", one.clone()).await.fails(403);
    org.me.post("/v1/admin/orgs/x/allowed", one.clone()).await.fails(401);
    org.me.post("/v1/allowed", json!({"emails": ["not an email"]})).await.fails(422);
    org.me.post("/v1/allowed", json!({"emails": []})).await.fails(422);
    org.me.post("/v1/allowed", json!({"emails": ["a@b.c"], "role": "owner"})).await.fails(422);

    let alone = Org::new().await;
    assert!(alone.me.post("/v1/allowed", one).await.fails(403).contains("make an invite"));
}

#[tokio::test]
async fn the_servers_admin_adds_an_orgs_first_admin_later() {
    let (issuer, org) = trusting(None).await;
    let admin = org.server.admin();
    let made = admin.post("/v1/admin/orgs", json!({"slug": "empty", "name": "Empty"})).await.ok();
    let path = format!("/v1/admin/orgs/{}/allowed", made["id"].as_str().unwrap());
    admin.post(&path, json!({"emails": ["ann@example.test"], "role": "admin"})).await.ok();
    assert_eq!(admin.get(&path).await.ok()["allowed"][0]["allowed_by"], Value::Null);
    let ann = sign_in(&issuer, &org, "ann@example.test", "ann").await.ok();
    assert_eq!((&ann["org_slug"], &ann["person"]["role"]), (&json!("empty"), &json!("admin")));
    let nowhere = "/v1/admin/orgs/00000000-0000-0000-0000-000000000001/allowed";
    admin.post(nowhere, json!({"emails": ["ann@example.test"]})).await.fails(404);
}

/// `SB_OIDC_JOIN`: the issuer decides who is let in to one org, and to no other.
#[tokio::test]
async fn everyone_theissuer_signs_in_joins_the_org_that_is_set_and_no_other() {
    let (issuer, org) = trusting(Some("acme")).await;
    let other = org.server.org("other").await;
    assert_eq!(org.me.get("/v1/allowed").await.ok()["everyone"], true);
    assert_eq!(other.me.get("/v1/allowed").await.ok()["everyone"], false);
    let bob = sign_in(&issuer, &org, "bob@example.test", "bob").await.ok();
    assert_eq!((&bob["org_slug"], &bob["person"]["role"]), (&json!("acme"), &json!("member")));
    let there = json!({"id_token": issuer.token("eve@example.test"), "handle": "eve", "org": other.id});
    Client::new(org.url(), "").post("/v1/sign-in", there).await.fails(403);

    // An admin's word on one person stands over the issuer's.
    let id = bob["person"]["id"].as_str().unwrap();
    org.me.post(&format!("/v1/people/{id}/remove"), json!({})).await.ok();
    sign_in(&issuer, &org, "bob@example.test", "bob").await.fails(403);
    // Allowed as an admin, they join as one.
    allow(&org.me, &["ann@example.test"], "admin").await;
    assert_eq!(sign_in(&issuer, &org, "ann@example.test", "ann").await.ok()["person"]["role"], "admin");
}

/// Run `switchboard` with these arguments beside a server. Gives whether it succeeded, and what it printed.
async fn command(org: &Org, issuer: Option<&Issuer>, args: &[&str]) -> (bool, String) {
    let mut run = tokio::process::Command::new(env!("CARGO_BIN_EXE_switchboard"));
    run.args(args).env("DATABASE_URL", org.server.database_url());
    for unset in ["SB_OIDC_ISSUER", "SB_OIDC_AUDIENCE", "SB_OIDC_JOIN", "SB_OIDC_EMAIL_VERIFIED", "SB_DATABASE_CA"] {
        run.env_remove(unset);
    }
    if let Some(issuer) = issuer {
        run.env("SB_OIDC_ISSUER", &issuer.url).env("SB_OIDC_AUDIENCE", AUDIENCE);
    }
    let out = run.output().await.expect("switchboard runs");
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[tokio::test]
async fn an_org_and_its_admins_are_added_from_the_servers_command_line() {
    let (issuer, org) = trusting(None).await;
    let run = async |args: &[&str]| {
        let (ok, said) = command(&org, Some(&issuer), args).await;
        assert!(ok, "{args:?}: {said}");
        said.trim().to_owned()
    };
    assert_eq!(run(&["org", "add", "late", "--name", "Late Ltd"]).await, "late is made");
    assert_eq!(run(&["org", "add", "late"]).await, "late is there already");
    let add = ["admin", "add", "Ann@example.test", "--org", "late"];
    assert_eq!(run(&add).await, "ann@example.test can sign in to late");
    assert_eq!(run(&add).await, "ann@example.test can sign in to late");
    let ann = sign_in(&issuer, &org, "ann@example.test", "ann").await.ok();
    assert_eq!((&ann["org_name"], &ann["person"]["role"]), (&json!("Late Ltd"), &json!("admin")));
    assert_eq!(run(&add).await, "ann@example.test is in late already");
    // By its id as well as its name.
    run(&["member", "add", "bob@example.test", "eve@example.test", "--org", ann["org"].as_str().unwrap()]).await;
    let bob = sign_in(&issuer, &org, "bob@example.test", "bob").await.ok();
    assert_eq!(bob["person"]["role"], "member");
    // The running server hears that bob is an admin now: he may do what only one can.
    let bobs = Client::new(org.url(), bob["token"].as_str().unwrap());
    bobs.get("/v1/allowed").await.fails(403);
    let mut stream = bobs.stream(None).await;
    assert_eq!(
        run(&["admin", "add", "bob@example.test", "--org", "late"]).await,
        "bob@example.test is an admin of late now"
    );
    assert_eq!(stream.next().await["body"]["role"], "admin");
    bobs.get("/v1/allowed").await.ok();
    // The deploy that added ann runs again after she was removed, and does not undo it.
    let anns = format!("/v1/people/{}/remove", ann["person"]["id"].as_str().unwrap());
    bobs.post(&anns, json!({})).await.ok();
    assert!(run(&add).await.contains("was removed from late and stays out"));
    sign_in(&issuer, &org, "ann@example.test", "ann").await.fails(403);
    assert_eq!(run(&[&add[..], &["--bring-back"]].concat()).await, "ann@example.test can sign in to late");
    sign_in(&issuer, &org, "ann@example.test", "ann").await.ok();
}

#[tokio::test]
async fn a_command_that_cannot_be_done_says_why() {
    let (issuer, org) = trusting(None).await;
    for (issuer, args, why) in [
        (None, &["admin", "add", "ann@example.test", "--org", "acme"][..], "trusts no issuer"),
        (Some(&issuer), &["admin", "add", "ann@example.test", "--org", "nope"], "there is no org nope"),
        (Some(&issuer), &["admin", "add", "ann", "--org", "acme"], "not an email"),
        (Some(&issuer), &["admin", "add", "--org", "acme"], "switchboard admin add"),
        (Some(&issuer), &["admin", "add", "ann@example.test"], "switchboard admin add"),
        (Some(&issuer), &["org", "add", "No Good"], "cannot be a slug"),
        (Some(&issuer), &["serve"], "switchboard admin add"),
        (Some(&issuer), &["org", "add", "x", "--loud"], "no option --loud"),
    ] {
        let (ok, said) = command(&org, issuer, args).await;
        assert!(!ok && said.contains(why), "{args:?}: {said}");
    }
}
