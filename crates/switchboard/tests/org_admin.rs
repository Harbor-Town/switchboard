//! What only the server's admin does to a whole org: give it another name, and delete it.

use diesel::sql_types::{Int8, Text};
use diesel_async::RunQueryDsl;
use pretty_assertions::assert_eq;
use serde_json::json;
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
    admin.post(&to(&acme, "name"), json!({"slug": "acme", "name": "  "})).await.fails(422);
    assert_eq!(acme.me.get("/v1/me").await.ok()["org_slug"], "acme");
    // Nobody in the org may, not even its admin.
    for who in [&acme.me, &acme.runner, &Client::new(server.url(), "")] {
        who.post(&to(&acme, "name"), json!({"slug": "mine", "name": "Mine"})).await.fails(401);
        who.post(&to(&acme, "delete"), json!({"slug": "acme"})).await.fails(401);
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
    let gone = admin.post(&to(&org, "delete"), json!({"slug": "acme"})).await.ok();
    assert_eq!(gone, json!({"id": org.id, "deleted": true}));
    for (table, n) in rows(&org).await {
        assert_eq!(n, 0, "{table}");
    }
    assert_eq!(rows(&other).await, before, "another org lost something");
    other.me.get("/v1/directory").await.ok();

    // Its tokens are nobody's, and its name is free.
    org.me.get("/v1/me").await.fails(401);
    org.runner.get("/v1/me").await.fails(401);
    admin.post(&to(&org, "delete"), json!({"slug": "acme"})).await.fails(404);
    for log in ["/v1/admin/audit".to_owned(), to(&org, "audit")] {
        let log = admin.get(&format!("{log}?action=org.deleted")).await.ok();
        assert_eq!(log["entries"][0]["target"]["name"], "acme");
    }
    server.org("acme").await;
}

#[tokio::test]
async fn an_open_org_or_a_wrong_name_deletes_nothing() {
    let org = Org::new().await;
    let admin = org.server.admin();
    admin.post(&to(&org, "delete"), json!({"slug": "acme"})).await.fails(409);
    // Closed later than now is open.
    admin.post(&to(&org, "limits"), json!({"ends_at": "2100-01-01T00:00:00Z"})).await.ok();
    admin.post(&to(&org, "delete"), json!({"slug": "acme"})).await.fails(409);
    close(&org).await;
    admin.post(&to(&org, "delete"), json!({"slug": "bread"})).await.fails(409);
    assert_eq!(admin.post(&to(&org, "delete"), json!({})).await.status, 422);
    admin.post(&to(&org, "limits"), json!({"ends_at": null})).await.ok();
    org.me.get("/v1/directory").await.ok();
}

/// Another instance has the tokens in memory, and must not go on taking them.
#[tokio::test]
async fn every_instance_forgets_a_deleted_org() {
    let org = Org::new().await;
    let there = Client::new(&org.server.another().await, &org.me.token);
    there.get("/v1/directory").await.ok();
    close(&org).await;
    org.server.admin().post(&to(&org, "delete"), json!({"slug": "acme"})).await.ok();
    let gone = tokio::time::timeout(switchboard::testing::PATIENCE, async {
        while there.get("/v1/directory").await.status != 401 {
            tokio::task::yield_now().await;
        }
    });
    gone.await.expect("the other instance still answers for it");
}
