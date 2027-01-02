//! What only the server's admin does to a whole org: give it another name, and delete it.

use diesel::sql_types::{Int8, Text};
use diesel_async::RunQueryDsl;
use pretty_assertions::assert_eq;
use serde_json::json;
use switchboard::issuer::{AUDIENCE, Issuer};
use switchboard::testing::{Client, Org, TestServer};

const PAST: &str = "2020-01-01T00:00:00Z";

fn to(org: &Org, what: &str) -> String {
    format!("/v1/admin/orgs/{}/{what}", org.id)
}

async fn close(org: &Org) {
    org.server.admin().post(&to(org, "limits"), json!({"ends_at": PAST})).await.ok();
}

/// An org with a row in every table that has an org's rows.
async fn lived_in(org: &Org) {
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hello").await;
    org.me.post("/v1/conversations", json!({"title": "plans", "members": [fox]})).await.ok();
    org.me.post("/v1/invites", json!({"email": "ann@example.test"})).await.ok();
    org.me.post("/v1/enrolments", json!({"name": "laptop"})).await.ok();
    org.me.post("/v1/connections", json!({"kind": "module", "name": "notes"})).await.ok();
    org.me.post(&format!("/v1/agents/{fox}/connections/notes"), json!({"on": true})).await.ok();
    assert_eq!(org.task(&task).await["state"], "open");
    // Two that take an issuer to come about.
    let mut c = org.server.pool().get().await.unwrap();
    for q in [
        "INSERT INTO spent_sign_in (id, organization_id, proof_hash, good_until) \
         VALUES (uuidv7(), $1::uuid, sha256($1::bytea), now() + interval '1 hour')",
        "INSERT INTO allowed_email (organization_id, email, role) VALUES ($1::uuid, 'bob@example.test', 'member')",
    ] {
        diesel::sql_query(q).bind::<Text, _>(&org.id).execute(&mut c).await.unwrap();
    }
}

#[derive(diesel::QueryableByName)]
struct Count {
    #[diesel(sql_type = Text)]
    called: String,
    #[diesel(sql_type = Int8)]
    n: i64,
}

/// How many rows each table has of this org, by every column named for one, but the audit log's.
async fn rows(org: &Org) -> Vec<(String, i64)> {
    let mut c = org.server.pool().get().await.unwrap();
    let tables: Vec<Count> = diesel::sql_query(
        "SELECT table_name::text AS called, 0::int8 AS n FROM information_schema.columns \
         WHERE table_schema = 'public' AND column_name = 'organization_id' AND table_name NOT LIKE 'audit%' \
         ORDER BY 1",
    )
    .load(&mut c)
    .await
    .unwrap();
    let mut found = vec![];
    for t in tables {
        let q = format!("SELECT '' AS called, count(*) AS n FROM {} WHERE organization_id = $1::uuid", t.called);
        let n: Count = diesel::sql_query(q).bind::<Text, _>(&org.id).get_result(&mut c).await.unwrap();
        found.push((t.called, n.n));
    }
    found
}

#[tokio::test]
async fn a_renamed_org_is_the_same_org() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let task = org.ask(&fox, "hello").await;
    let mut stream = org.me.stream(None).await;
    let admin = org.server.admin();
    let named = admin.post(&to(&org, "name"), json!({"slug": "bread", "name": "Bread & Co"})).await.ok();
    assert_eq!(named, json!({"id": org.id, "slug": "bread", "name": "Bread & Co"}));

    // The same tokens, a person's and a runner's, the same work, and a stream that never closed.
    for who in [&org.me, &org.runner] {
        let me = who.get("/v1/me").await.ok();
        assert_eq!(
            (&me["org"], &me["org_slug"], &me["org_name"]),
            (&json!(org.id), &json!("bread"), &json!("Bread & Co"))
        );
    }
    assert_eq!(org.task(&task).await["state"], "open");
    org.say(&fox, "still here?").await;
    stream.until(|e| e["kind"] == "message").await;

    let old = admin.get("/v1/admin/organizations?slug=acme").await.ok();
    assert_eq!(old["organizations"], json!([]));
    // Saying it again changes nothing and is no second entry.
    admin.post(&to(&org, "name"), json!({"slug": "bread", "name": "Bread & Co"})).await.ok();
    let detail = json!({"slug_before": "acme", "slug": "bread", "name_before": "acme", "name": "Bread & Co"});
    for log in ["/v1/admin/audit".to_owned(), to(&org, "audit")] {
        let log = admin.get(&format!("{log}?action=org.renamed")).await.ok();
        let entries = log["entries"].as_array().unwrap();
        assert_eq!((entries.len(), &entries[0]["detail"]), (1, &detail));
    }
}

#[tokio::test]
async fn a_name_that_is_taken_or_cannot_be_one_is_refused() {
    let server = TestServer::start().await;
    let (acme, _bread) = (server.org("acme").await, server.org("bread").await);
    let admin = server.admin();
    admin.post(&to(&acme, "name"), json!({"slug": "bread", "name": "Acme"})).await.fails(409);
    admin.post(&to(&acme, "name"), json!({"slug": "Not One", "name": "Acme"})).await.fails(422);
    admin.post(&to(&acme, "name"), json!({"slug": acme.me_id, "name": "An id"})).await.fails(422);
    admin.post(&to(&acme, "name"), json!({"slug": "acme", "name": "  "})).await.fails(422);
    assert_eq!(acme.me.get("/v1/me").await.ok()["org_slug"], "acme");
    // Nobody in the org may, not even its admin.
    for who in [&acme.me, &acme.runner, &Client::new(server.url(), "")] {
        who.post(&to(&acme, "name"), json!({"slug": "mine", "name": "Mine"})).await.fails(401);
        who.post(&to(&acme, "delete"), json!({})).await.fails(401);
    }
    let nobody = format!("/v1/admin/orgs/{}/name", acme.me_id);
    admin.post(&nobody, json!({"slug": "mine", "name": "Mine"})).await.fails(404);
}

#[tokio::test]
async fn a_deleted_org_leaves_nothing_but_its_audit_log() {
    let server = TestServer::start().await;
    let (org, other) = (server.org("acme").await, server.org("bread").await);
    lived_in(&org).await;
    lived_in(&other).await;
    let before = rows(&other).await;
    for (table, n) in rows(&org).await {
        assert!(n > 0, "the test puts nothing in {table}, so it does not show that it is emptied");
    }

    close(&org).await;
    let admin = server.admin();
    let gone = admin.post(&to(&org, "delete"), json!({})).await.ok();
    assert_eq!(gone, json!({"id": org.id, "deleted": true}));
    for (table, n) in rows(&org).await {
        assert_eq!(n, 0, "{table}");
    }
    assert_eq!(rows(&other).await, before, "another space lost something");
    other.me.get("/v1/directory").await.ok();

    // Its tokens are nobody's, and its name is free.
    org.me.get("/v1/me").await.fails(401);
    org.runner.get("/v1/me").await.fails(401);
    admin.post(&to(&org, "delete"), json!({})).await.fails(404);
    for log in ["/v1/admin/audit".to_owned(), to(&org, "audit")] {
        let log = admin.get(&format!("{log}?action=org.deleted")).await.ok();
        assert_eq!(log["entries"][0]["target"]["name"], "acme");
    }
    server.org("acme").await;
}

#[tokio::test]
async fn an_open_org_is_not_deleted() {
    let org = Org::new().await;
    let admin = org.server.admin();
    admin.post(&to(&org, "delete"), json!({})).await.fails(409);
    // Closed later than now is open.
    admin.post(&to(&org, "limits"), json!({"ends_at": "2100-01-01T00:00:00Z"})).await.ok();
    admin.post(&to(&org, "delete"), json!({})).await.fails(409);
    admin.post(&format!("/v1/admin/orgs/{}/delete", org.me_id), json!({})).await.fails(404);
    admin.post(&to(&org, "limits"), json!({"ends_at": null})).await.ok();
    org.me.get("/v1/directory").await.ok();
}

/// The issuer lets everyone in to the org of one name, so that name is no other org's to have. Set by its id, it is
/// that org whatever it is called.
#[tokio::test]
async fn the_org_everyone_joins_is_never_another() {
    let issuer = Issuer::start();
    let set_to = |org: &str| switchboard::OidcConfig {
        issuer: issuer.url.clone(),
        audience: AUDIENCE.into(),
        amr: None,
        email_assumed: false,
        everyone_joins: Some(org.into()),
        sessions: None,
    };
    let server = TestServer::trusting(set_to("acme"), &[]).await;
    let (acme, bread) = (server.org("acme").await, server.org("bread").await);
    let admin = server.admin();
    let why = admin.post(&to(&acme, "name"), json!({"slug": "cake", "name": "Cake"})).await.fails(409);
    assert!(why.contains("SB_OIDC_JOIN"), "{why}");
    admin.post(&to(&bread, "name"), json!({"slug": "acme", "name": "Bread"})).await.fails(409);
    close(&acme).await;
    admin.post(&to(&acme, "delete"), json!({})).await.fails(409);
    // What it is shown as is not what it is found by.
    admin.post(&to(&acme, "name"), json!({"slug": "acme", "name": "Everyone"})).await.ok();

    let id = "0199f0aa-0000-7000-8000-000000000001";
    let server = TestServer::trusting(set_to(id), &[]).await;
    let mut c = server.pool().get().await.unwrap();
    let made = "INSERT INTO organization (id, slug, name) VALUES ($1::uuid, 'acme', 'Acme')";
    diesel::sql_query(made).bind::<Text, _>(id).execute(&mut c).await.unwrap();
    let at = |what: &str| format!("/v1/admin/orgs/{id}/{what}");
    server.admin().post(&at("name"), json!({"slug": "cake", "name": "Cake"})).await.ok();
    server.org("acme").await;
    let eve = json!({"id_token": issuer.token("eve@example.test"), "handle": "eve"});
    assert_eq!(Client::new(server.url(), "").post("/v1/sign-in", eve).await.ok()["org"], id);
    server.admin().post(&at("limits"), json!({"ends_at": PAST})).await.ok();
    server.admin().post(&at("delete"), json!({})).await.fails(409);
}

/// When the issuer last vouched for someone goes with the last org they were in.
#[tokio::test]
async fn a_deleted_org_takes_what_was_known_of_its_people() {
    let issuer = Issuer::start();
    let server = TestServer::with_oidc(&issuer.url, AUDIENCE, None, &[]).await;
    let (acme, bread) = (server.org("acme").await, server.org("bread").await);
    let join = async |org: &Org, who: &str| {
        let email = format!("{who}@example.test");
        org.me.post("/v1/invites", json!({"email": email})).await.ok();
        let asked = json!({"id_token": issuer.token(&email), "handle": who, "org": org.id});
        Client::new(server.url(), "").post("/v1/sign-in", asked).await.ok();
    };
    join(&acme, "ann").await;
    join(&acme, "bob").await;
    join(&bread, "bob").await;
    let proofs = async || {
        let mut c = server.pool().get().await.unwrap();
        let n: Count =
            diesel::sql_query("SELECT '' AS called, count(*) AS n FROM proof").get_result(&mut c).await.unwrap();
        n.n
    };
    assert_eq!(proofs().await, 2);
    for (org, left) in [(&acme, 1), (&bread, 0)] {
        close(org).await;
        server.admin().post(&to(org, "delete"), json!({})).await.ok();
        assert_eq!(proofs().await, left);
    }
}

/// A service that makes someone before they have said what to be called gives them their handle later. It knows them by
/// their account at the issuer, whatever their email is.
#[tokio::test]
async fn a_person_is_given_another_handle_and_found_by_their_account() {
    let issuer = Issuer::start();
    let server = TestServer::with_oidc(&issuer.url, AUDIENCE, None, &[]).await;
    let (acme, bread) = (server.org("acme").await, server.org("bread").await);
    acme.agent("fox").await;
    let admin = server.admin();
    acme.me.post("/v1/invites", json!({"email": "ann@example.test"})).await.ok();
    let asked = json!({"id_token": issuer.token("ann@example.test"), "handle": "guest-1", "org": acme.id});
    let entered = Client::new(server.url(), "").post("/v1/sign-in", asked).await.ok();
    let ann = Client::new(server.url(), entered["token"].as_str().unwrap());
    let id = entered["person"]["id"].as_str().unwrap();

    let mut stream = acme.me.stream(None).await;
    let at = |org: &Org| to(org, &format!("people/{id}/name"));
    let named = admin.post(&at(&acme), json!({"handle": "ann", "name": "Ann Lee"})).await.ok();
    assert_eq!((&named["id"], &named["handle"], &named["name"]), (&json!(id), &json!("ann"), &json!("Ann Lee")));
    assert_eq!(stream.until(|e| e["kind"] == "actor.changed").await["body"]["handle"], "ann");
    let me = ann.get("/v1/me").await.ok();
    assert_eq!(me["person"]["handle"], "ann");
    // Asked again, nothing more is written.
    let last = async || acme.me.get("/v1/events?limit=1000").await.ok()["events"].as_array().unwrap().len();
    let before = last().await;
    admin.post(&at(&acme), json!({"handle": "ann", "name": "Ann Lee"})).await.ok();
    assert_eq!(last().await, before);
    admin.post(&at(&acme), json!({"handle": "fox", "name": "Ann"})).await.fails(409);
    admin.post(&at(&bread), json!({"handle": "ann", "name": "Ann"})).await.fails(404);
    acme.me.post(&at(&acme), json!({"handle": "mine", "name": "Ann"})).await.fails(401);

    let known = async |more: &str| {
        let path = format!("/v1/admin/organizations?email=ann@new.test{more}");
        admin.get(&path).await.ok()["organizations"].as_array().unwrap().len()
    };
    // What the issuer calls them in its tokens, and nothing more: a service has it from there too.
    let subject = issuer.claims("ann@example.test")["sub"].as_str().unwrap().to_owned();
    assert_eq!(me["subject"], json!(subject));
    assert_eq!((known("").await, known(&format!("&subject={subject}")).await), (0, 1));
    assert_eq!(known("&subject=another").await, 0);
    // Someone else's account that has Ann's email now is not in what is hers.
    let path = "/v1/admin/organizations?email=ann@example.test&subject=another";
    assert_eq!(admin.get(path).await.ok()["organizations"], json!([]));

    // Who made them gave an email, and they sign in later: the directory was read before it was known who they are.
    let people = to(&acme, "people");
    let made = json!({"handle": "bob", "name": "Bob", "email": "bob@example.test"});
    let bob = Client::new(server.url(), admin.post(&people, made).await.ok()["token"].as_str().unwrap());
    assert!(bob.get("/v1/me").await.ok()["subject"].is_null());
    let proof = json!({"id_token": issuer.token("bob@example.test")});
    Client::new(server.url(), "").post("/v1/sign-in/proof", proof).await.ok();
    assert!(bob.get("/v1/me").await.ok()["subject"].is_string());
}
