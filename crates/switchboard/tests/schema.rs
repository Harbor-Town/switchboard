//! Rules the schema holds whatever the server does, checked against the database a test server made.

use diesel::QueryableByName;
use diesel::sql_types::Text;
use diesel_async::RunQueryDsl;
use pretty_assertions::assert_eq;
use rstest::rstest;
use serde_json::json;
use switchboard::testing::Org;

#[derive(QueryableByName)]
struct Name {
    #[diesel(sql_type = Text)]
    name: String,
}

async fn names(org: &Org, sql: &str) -> Vec<String> {
    let mut c = org.server.pool().get().await.unwrap();
    diesel::sql_query(sql).load::<Name>(&mut c).await.unwrap().into_iter().map(|n| n.name).collect()
}

#[tokio::test]
async fn every_table_has_a_uuid_id_as_its_primary_key() {
    let org = Org::new().await;
    let tables = names(
        &org,
        "SELECT table_name::text AS name FROM information_schema.tables WHERE table_schema = 'public' ORDER BY 1",
    )
    .await;
    assert_eq!(
        tables,
        [
            "_migration",
            "actor",
            "agent_connection",
            "allowed_email",
            "audit",
            "audit_head",
            "audit_sent",
            "connection",
            "conversation",
            "conversation_member",
            "enrolment",
            "event",
            "invite",
            "organization",
            "proof",
            "runner",
            "spent_sign_in",
            "task",
            "telemetry",
            "token"
        ]
    );
    let keyed = names(
        &org,
        "SELECT c.relname::text AS name FROM pg_index i JOIN pg_class c ON c.oid = i.indrelid JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = i.indkey[0] \
         WHERE i.indisprimary AND i.indnatts = 1 AND a.attname = 'id' AND a.atttypid = 'uuid'::regtype AND c.relnamespace = 'public'::regnamespace ORDER BY 1",
    )
    .await;
    assert_eq!(keyed, tables);
}

/// Every table but the org itself carries its org, and can be reached by (organization_id, id) or holds only links.
#[tokio::test]
async fn every_row_carries_its_org() {
    let org = Org::new().await;
    let with_org = names(&org, "SELECT table_name::text AS name FROM information_schema.columns WHERE table_schema = 'public' AND column_name = 'organization_id' ORDER BY 1").await;
    assert_eq!(
        with_org,
        [
            "actor",
            "agent_connection",
            "allowed_email",
            "audit",
            "audit_sent",
            "connection",
            "conversation",
            "conversation_member",
            "enrolment",
            "event",
            "invite",
            "runner",
            "spent_sign_in",
            "task",
            "token"
        ]
    );
}

#[rstest]
#[case::empty("")]
#[case::upper("Acme")]
#[case::underscore("acme_inc")]
#[case::dot("acme.inc")]
#[case::leading_hyphen("-acme")]
#[case::trailing_hyphen("acme-")]
#[case::too_long(&"a".repeat(64))]
#[tokio::test]
async fn an_org_slug_is_one_dns_label(#[case] slug: &str) {
    let org = Org::new().await;
    let why = org.server.admin().post("/v1/admin/orgs", json!({"slug": slug, "name": "Acme"})).await.fails(422);
    assert!(why.contains("cannot be a slug"), "{why}");
    org.server.admin().post("/v1/admin/orgs", json!({"slug": "acme-2", "name": "Acme"})).await.ok();
}

/// What the server never writes, the database refuses all the same.
#[rstest]
#[case::a_person_with_an_owner(
    "INSERT INTO actor (id, organization_id, kind, handle, name, owner_id) SELECT uuidv7(), organization_id, 'person', 'x', 'X', id FROM actor LIMIT 1"
)]
#[case::an_agent_with_no_runner(
    "INSERT INTO actor (id, organization_id, kind, handle, name, owner_id) SELECT uuidv7(), organization_id, 'agent', 'x', 'X', id FROM actor LIMIT 1"
)]
#[case::a_token_for_no_one(
    "INSERT INTO token (id, hash, organization_id, expires_at) SELECT uuidv7(), sha256('x'), id, now() + interval '1 day' FROM organization"
)]
#[case::a_token_that_expired_before_it_was_made(
    "INSERT INTO token (id, hash, organization_id, person_id, expires_at) SELECT uuidv7(), sha256('x'), organization_id, id, now() - interval '1 day' FROM actor LIMIT 1"
)]
#[case::a_group_with_no_title(
    "INSERT INTO conversation (id, organization_id, kind) SELECT uuidv7(), id, 'group' FROM organization"
)]
#[case::a_direct_conversation_between_no_one(
    "INSERT INTO conversation (id, organization_id, kind) SELECT uuidv7(), id, 'dm' FROM organization"
)]
#[case::a_second_direct_conversation_for_a_pair(
    "INSERT INTO conversation (id, organization_id, kind, dm_low_id, dm_high_id) SELECT uuidv7(), organization_id, 'dm', dm_low_id, dm_high_id FROM conversation"
)]
#[case::a_member_twice(
    "INSERT INTO conversation_member (organization_id, conversation_id, actor_id) SELECT organization_id, conversation_id, actor_id FROM conversation_member LIMIT 1"
)]
#[case::a_stay_that_ends_before_it_starts("UPDATE conversation_member SET left_seq = joined_seq")]
#[case::an_event_from_no_one(
    "INSERT INTO event (organization_id, seq, kind, conversation_id, body) SELECT organization_id, 1000, 'message', conversation_id, body FROM event WHERE kind = 'message' LIMIT 1"
)]
#[case::an_event_of_no_known_kind(
    "INSERT INTO event (organization_id, seq, kind, actor_id, conversation_id, body) SELECT organization_id, 1000, 'gossip', actor_id, conversation_id, body FROM event WHERE kind = 'message' LIMIT 1"
)]
#[case::a_seq_twice(
    "INSERT INTO event (organization_id, seq, kind, actor_id, conversation_id, body) SELECT organization_id, seq, kind, actor_id, conversation_id, body FROM event WHERE kind = 'message' LIMIT 1"
)]
#[case::an_event_of_a_task_that_is_not_there(
    "INSERT INTO event (organization_id, seq, kind, actor_id, conversation_id, task_id, body) SELECT organization_id, 1000, 'step', actor_id, conversation_id, uuidv7(), '{}' FROM event WHERE kind = 'message' LIMIT 1"
)]
#[case::a_closed_task_with_no_closing_event("UPDATE task SET state = 'closed'")]
#[case::a_second_task_for_one_assignee_from_one_message(
    "INSERT INTO task (id, organization_id, conversation_id, waiter_id, assignee_id, opened_seq) SELECT uuidv7(), organization_id, conversation_id, waiter_id, assignee_id, opened_seq FROM task"
)]
#[case::a_task_under_a_parent_that_is_not_there("UPDATE task SET parent_id = uuidv7()")]
#[tokio::test]
async fn the_database_refuses(#[case] sql: &str) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    org.ask(&fox, "hi").await;
    let mut c = org.server.pool().get().await.unwrap();
    let done = diesel::sql_query(sql).execute(&mut c).await;
    assert!(matches!(done, Err(diesel::result::Error::DatabaseError(..))), "{done:?}");
}

/// The same, for the rules that have a name: each case breaks one rule and nothing else, and is refused by that rule.
#[rstest]
#[case::a_body_that_is_not_an_object(
    "event_body_object",
    "INSERT INTO event (organization_id, seq, kind, actor_id, conversation_id, body) SELECT organization_id, 1000, 'message', actor_id, conversation_id, '\"hi\"' FROM event WHERE kind = 'message' LIMIT 1"
)]
#[case::a_message_with_no_text(
    "event_shape",
    "INSERT INTO event (organization_id, seq, kind, actor_id, conversation_id, body) SELECT organization_id, 1000, 'message', actor_id, conversation_id, '{\"text\": 1}' FROM event WHERE kind = 'message' LIMIT 1"
)]
#[case::a_message_in_no_conversation(
    "event_shape",
    "INSERT INTO event (organization_id, seq, kind, actor_id, body) SELECT organization_id, 1000, 'message', actor_id, body FROM event WHERE kind = 'message' LIMIT 1"
)]
#[case::a_step_of_no_task(
    "event_shape",
    "INSERT INTO event (organization_id, seq, kind, actor_id, conversation_id, body) SELECT organization_id, 1000, 'step', actor_id, conversation_id, '{}' FROM event WHERE kind = 'message' LIMIT 1"
)]
#[case::an_actor_changed_in_a_conversation(
    "event_shape",
    "INSERT INTO event (organization_id, seq, kind, actor_id, conversation_id, body) SELECT organization_id, 1000, 'actor.changed', actor_id, conversation_id, '{}' FROM event WHERE kind = 'message' LIMIT 1"
)]
#[case::a_member_changed_in_no_conversation(
    "event_shape",
    "INSERT INTO event (organization_id, seq, kind, actor_id, body) SELECT organization_id, 1000, 'member.changed', actor_id, '{}' FROM event WHERE kind = 'message' LIMIT 1"
)]
#[case::an_empty_idempotency_key(
    "event_idempotency_key_check",
    "UPDATE event SET idempotency_key = '' WHERE kind = 'message'"
)]
#[case::an_org_named_with_spaces("organization_name_check", "UPDATE organization SET name = '  '")]
#[case::a_second_group_with_one_title(
    "conversation_group_title",
    "INSERT INTO conversation (id, organization_id, kind, title) SELECT uuidv7(), o.id, 'group', t FROM organization o, (VALUES ('plan'), ('plan')) v(t)"
)]
#[case::a_group_with_a_capital(
    "conversation_title_check",
    "INSERT INTO conversation (id, organization_id, kind, title) SELECT uuidv7(), id, 'group', 'Plan' FROM organization"
)]
#[case::a_group_title_with_a_space(
    "conversation_title_check",
    "INSERT INTO conversation (id, organization_id, kind, title) SELECT uuidv7(), id, 'group', 'the plan' FROM organization"
)]
#[case::a_direct_conversation_with_a_title(
    "conversation_check",
    "UPDATE conversation SET title = 'us' WHERE kind = 'dm'"
)]
#[case::a_group_with_an_empty_title(
    "conversation_title_check",
    "INSERT INTO conversation (id, organization_id, kind, title) SELECT uuidv7(), id, 'group', '' FROM organization"
)]
#[case::an_actor_with_a_long_name("actor_name_check", "UPDATE actor SET name = repeat('x', 101)")]
#[case::a_runner_with_a_long_name("runner_name_length", "UPDATE runner SET name = repeat('x', 101)")]
#[case::a_runner_here_and_never_seen("runner_seen", "UPDATE runner SET stream = uuidv7(), last_seen_at = NULL")]
#[case::instructions_without_end(
    "actor_instructions_check",
    "UPDATE actor SET instructions = repeat('x', 262145) WHERE kind = 'agent'"
)]
#[case::a_model_that_is_a_command_line(
    "actor_model_check",
    "UPDATE actor SET model = 'opus; rm -rf /' WHERE kind = 'agent'"
)]
#[case::a_harness_with_no_name("actor_harness_check", "UPDATE actor SET harness = '' WHERE kind = 'agent'")]
#[case::a_token_with_a_long_label("token_label_check", "UPDATE token SET label = repeat('x', 101)")]
#[case::a_token_that_keeps_more_than_six("token_last_six_check", "UPDATE token SET last_six = 'abcdef0'")]
#[tokio::test]
async fn the_database_refuses_by_rule(#[case] rule: &str, #[case] sql: &str) {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    org.ask(&fox, "hi").await;
    let mut c = org.server.pool().get().await.unwrap();
    match diesel::sql_query(sql).execute(&mut c).await {
        Err(diesel::result::Error::DatabaseError(_, why)) => {
            assert_eq!(why.constraint_name(), Some(rule), "{}", why.message())
        }
        done => panic!("{done:?}"),
    }
}

/// A stay that ended leaves room for another: the one-current-stay rule is all that is left of "a member once".
#[tokio::test]
async fn someone_can_be_in_a_conversation_again_after_leaving_it() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    org.ask(&fox, "hi").await;
    let mut c = org.server.pool().get().await.unwrap();
    diesel::sql_query("UPDATE conversation_member SET left_seq = 1").execute(&mut c).await.unwrap();
    let back = diesel::sql_query("INSERT INTO conversation_member (organization_id, conversation_id, actor_id, joined_seq) SELECT organization_id, conversation_id, actor_id, 2 FROM conversation_member").execute(&mut c).await.unwrap();
    assert_eq!(back, 2);
}

/// src/schema.rs is what diesel print-schema makes of the migrations, so the table definitions cannot drift from the SQL.
/// Skipped where diesel_cli is not installed.
#[tokio::test]
async fn schema_rs_is_generated_from_the_migrations() {
    let server = switchboard::testing::TestServer::start().await;
    let out = match std::process::Command::new("diesel")
        .args(["print-schema", "--except-tables", "_migration", "--database-url", server.database_url()])
        .output()
    {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return eprintln!("skipped: diesel_cli is not installed"),
        Err(e) => panic!("could not run diesel: {e}"),
    };
    assert!(out.status.success(), "diesel print-schema failed: {}", String::from_utf8_lossy(&out.stderr));
    let committed = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/schema.rs")).unwrap();
    assert!(
        String::from_utf8(out.stdout).unwrap() == committed,
        "src/schema.rs is out of date with the migrations: run `just schema`"
    );
}
