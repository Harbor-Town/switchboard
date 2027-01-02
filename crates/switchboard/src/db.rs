//! Everything that touches Postgres: the pool, the migrations, the table definitions and the queries.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use diesel::dsl::IntervalDsl;
use diesel::prelude::*;
use diesel::sql_types as st;
use diesel_async::pooled_connection::deadpool::Pool as DeadPool;
use diesel_async::pooled_connection::{AsyncDieselConnectionManager, ManagerConfig, RecyclingMethod};
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::audit::{Entry, record};
use crate::postgres::{self, Tls};

pub type Pool = DeadPool<AsyncPgConnection>;

/// The tables, generated from the migrations by `just schema`.
pub use crate::schema::*;

diesel::define_sql_function! {
    /// The single write path for the log; see migrations/0001_init.sql, and 0002_audit.sql for it as it is now. Calling it through the query builder (rather
    /// than as SQL text) lets Diesel keep one prepared statement for it per connection.
    #[allow(clippy::too_many_arguments)]
    fn sb_append(org: st::Uuid, actor: st::Uuid, kind: st::Text, conversation: st::Nullable<st::Uuid>, task: st::Nullable<st::Uuid>,
        mv: st::Nullable<st::Text>, open_ids: st::Array<st::Uuid>, open_assignees: st::Array<st::Uuid>,
        idempotency_key: st::Nullable<st::Text>, body: st::Jsonb)
        -> st::Record<(st::BigInt, st::Timestamptz, st::Uuid)>;
}

diesel::define_sql_function! {
    /// Store the answer to what a turn asked; see migrations/0018_task_answer.sql.
    fn sb_answer(org: st::Uuid, actor: st::Uuid, task: st::Uuid, body: st::Jsonb) -> st::Record<(st::BigInt, st::Timestamptz, st::Uuid)>;
}

diesel::define_sql_function! {
    /// Add someone to a group or remove them; see migrations/0001_init.sql.
    fn sb_member(org: st::Uuid, by: st::Uuid, conversation: st::Uuid, actor: st::Uuid, add: st::Bool) -> st::Record<(st::BigInt, st::Timestamptz)>;
}

pub fn pool(url: &str, tls: &Tls, size: usize) -> Result<Pool> {
    // `Fast` skips the test query on every checkout. A dead connection then shows up as an error on first use.
    let mut cfg = ManagerConfig::default();
    cfg.recycling_method = RecyclingMethod::Fast;
    let tls = tls.clone();
    cfg.custom_setup = Box::new(move |url| {
        let (url, tls) = (url.to_owned(), tls.clone());
        async move { postgres::connect(&url, &tls).await }.boxed()
    });
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new_with_config(url, cfg);
    Ok(Pool::builder(manager).max_size(size).build()?)
}

/// The schema, in the order it is applied. A migration is never changed once committed: a change to the schema is a
/// new one at the end. `migrations/sha256sums` holds each one's hash, and a test fails when a file no longer matches.
pub(crate) const MIGRATIONS: &[(&str, &str)] = &[
    ("0001_init", include_str!("../../../migrations/0001_init.sql")),
    ("0002_spent_sign_in", include_str!("../../../migrations/0002_spent_sign_in.sql")),
    ("0003_no_start_after_stop", include_str!("../../../migrations/0003_no_start_after_stop.sql")),
    ("0004_enrolment", include_str!("../../../migrations/0004_enrolment.sql")),
    ("0005_runner_open_to_org", include_str!("../../../migrations/0005_runner_open_to_org.sql")),
    ("0006_one_persons_runner", include_str!("../../../migrations/0006_one_persons_runner.sql")),
    ("0007_runner_keys_only", include_str!("../../../migrations/0007_runner_keys_only.sql")),
    ("0008_allowed_email", include_str!("../../../migrations/0008_allowed_email.sql")),
    ("0009_audit", include_str!("../../../migrations/0009_audit.sql")),
    ("0010_proof", include_str!("../../../migrations/0010_proof.sql")),
    ("0011_audit_sent", include_str!("../../../migrations/0011_audit_sent.sql")),
    ("0012_telemetry", include_str!("../../../migrations/0012_telemetry.sql")),
    ("0013_organization_limits", include_str!("../../../migrations/0013_organization_limits.sql")),
    ("0014_events_by_task", include_str!("../../../migrations/0014_events_by_task.sql")),
    ("0015_tasks_by_parent", include_str!("../../../migrations/0015_tasks_by_parent.sql")),
    ("0016_only_own_computers", include_str!("../../../migrations/0016_only_own_computers.sql")),
    ("0017_only_own_gaps", include_str!("../../../migrations/0017_only_own_gaps.sql")),
    ("0018_task_answer", include_str!("../../../migrations/0018_task_answer.sql")),
    ("0019_runner_lock", include_str!("../../../migrations/0019_runner_lock.sql")),
    ("0020_connections", include_str!("../../../migrations/0020_connections.sql")),
    ("0021_connection_instructions", include_str!("../../../migrations/0021_connection_instructions.sql")),
];

fn sha256(sql: &str) -> Vec<u8> {
    use sha2::Digest;
    sha2::Sha256::digest(sql.as_bytes()).to_vec()
}

/// The table that records which migrations a database has had. Test templates are keyed on it as well as on the
/// migrations, so a change here makes them again.
pub const MIGRATION_TABLE: &str = "CREATE TABLE IF NOT EXISTS _migration (id uuid PRIMARY KEY DEFAULT uuidv7(), \
    name text NOT NULL UNIQUE, sha256 bytea NOT NULL CHECK (octet_length(sha256) = 32), applied_at timestamptz NOT NULL DEFAULT now())";

/// Apply any migration not yet recorded. An advisory lock keeps two instances that start together from racing.
///
/// Each one is recorded with the SHA-256 of what was applied. A database that holds a migration this switchboard does
/// not have, or one whose file has changed since, is refused: the schema it has is not the one the code expects, and
/// running on it would fail later, at some query, instead of now.
pub async fn migrate(url: &str, tls: &Tls) -> Result<()> {
    let mut c = postgres::connect(url, tls).await.context("connecting to Postgres")?;
    c.batch_execute(&format!("SELECT pg_advisory_lock(7306001); {MIGRATION_TABLE}")).await?;
    let hashed: i64 = diesel::sql_query("SELECT count(*) AS n FROM information_schema.columns WHERE table_name = '_migration' AND column_name = 'sha256' AND table_schema = current_schema()")
        .get_result::<Count>(&mut c)
        .await?
        .n;
    if hashed == 0 {
        anyhow::bail!("this database was made by a switchboard from before migrations were checked: make it again");
    }
    let applied =
        diesel::sql_query("SELECT name, sha256 FROM _migration ORDER BY name").load::<Applied>(&mut c).await?;
    for a in &applied {
        match MIGRATIONS.iter().find(|(name, _)| *name == a.name) {
            None => anyhow::bail!(
                "this database has migration {}, which this switchboard does not: it was made by another schema; make it again",
                a.name
            ),
            Some((name, sql)) if sha256(sql) != a.sha256 => {
                anyhow::bail!(
                    "migrations/{name}.sql has changed since it was applied to this database. A migration is never edited once committed: put it back, and make the change a new migration"
                )
            }
            Some(_) => {}
        }
    }
    for (name, sql) in MIGRATIONS {
        if applied.iter().any(|a| a.name == *name) {
            continue;
        }
        let hash: String = sha256(sql).iter().map(|b| format!("{b:02x}")).collect();
        c.batch_execute(&format!(
            "BEGIN; {sql}; INSERT INTO _migration (name, sha256) VALUES ('{name}', '\\x{hash}'); COMMIT"
        ))
        .await
        .with_context(|| format!("migration {name}"))?;
        tracing::info!("applied migration {name}");
    }
    c.batch_execute("SELECT pg_advisory_unlock(7306001)").await?;
    Ok(())
}

#[derive(QueryableByName)]
struct Applied {
    #[diesel(sql_type = st::Text)]
    name: String,
    #[diesel(sql_type = st::Bytea)]
    sha256: Vec<u8>,
}

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = st::BigInt)]
    n: i64,
}

/// One row of the log, in the shape clients are sent.
#[derive(Queryable, Selectable, Serialize, Clone, Debug)]
#[diesel(table_name = event)]
pub struct Event {
    pub seq: i64,
    pub kind: String,
    #[serde(rename = "conversation")]
    pub conversation_id: Option<Uuid>,
    #[serde(rename = "actor")]
    pub actor_id: Uuid,
    #[serde(rename = "task")]
    pub task_id: Option<Uuid>,
    pub body: Value,
    #[serde(rename = "at")]
    pub created_at: DateTime<Utc>,
}

#[derive(Queryable, Selectable, Serialize, Clone, Debug)]
#[diesel(table_name = actor)]
pub struct Actor {
    pub id: Uuid,
    #[serde(skip)]
    pub organization_id: Uuid,
    pub kind: String,
    pub handle: String,
    pub name: String,
    #[serde(rename = "owner")]
    pub owner_id: Option<Uuid>,
    #[serde(rename = "runner")]
    pub runner_id: Option<Uuid>,
    #[serde(skip)]
    pub instructions: String,
    /// For an agent: the harness and the model it asks its runner for. None leaves the choice to the runner.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A person's, if they have one. It is never in the directory or the log: only the person and their org's admins
    /// are shown it.
    #[serde(skip)]
    pub email: Option<String>,
    /// Who a person is at the issuer: the `sub` of the ID token they first signed in with. Shown to them alone.
    #[serde(skip)]
    pub subject: Option<String>,
    /// A person's: `admin` or `member`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// When a person was removed from the org. They are kept, since what they said is still in the log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<DateTime<Utc>>,
}

impl Actor {
    /// A person who may invite and remove people.
    pub fn is_admin(&self) -> bool {
        self.role.as_deref() == Some("admin") && self.removed_at.is_none()
    }
}

#[derive(Queryable, Selectable, Serialize, Clone, Debug)]
#[diesel(table_name = task)]
pub struct Task {
    pub id: Uuid,
    #[serde(rename = "conversation")]
    pub conversation_id: Uuid,
    #[serde(rename = "waiter")]
    pub waiter_id: Uuid,
    /// Who was addressed and owes the reply.
    #[serde(rename = "assignee")]
    pub assignee_id: Uuid,
    #[serde(rename = "parent")]
    pub parent_id: Option<Uuid>,
    pub state: String,
    pub opened_seq: i64,
    pub closed_seq: Option<i64>,
    /// The seq of the `task.stop` event, once someone has asked the assignee to stop.
    pub stop_seq: Option<i64>,
}

/// Why `sb_append` or `sb_member` refused a write. It names the reason in the error's constraint field, as one of these in snake case,
/// and that field is all the server reads of the error.
#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    NoSuchOrg,
    NoSuchTask,
    NotTheAssignee,
    TaskClosed,
    TaskStarted,
    StoppedBeforeStart,
    StopAsked,
    StopWhichTask,
    AsksPaused,
    OnlyOwn,
    OrgFull,
    SenderNotInConversation,
    AddresseeNotInConversation,
    UnknownMove,
    KindDoesNotFit,
    OpenListsDiffer,
    NotTheTasksConversation,
    NoSuchConversation,
    NotAGroup,
    AlreadyAMember,
    NotAMember,
}

impl Refusal {
    /// The reason an error from `sb_append` names, if it names one.
    /// What the schema added to a refusal, such as the reason asks are paused, if anything.
    pub fn detail(e: &diesel::result::Error) -> Option<&str> {
        match e {
            diesel::result::Error::DatabaseError(_, info) => info.details().filter(|d| !d.is_empty()),
            _ => None,
        }
    }

    pub fn of(e: &diesel::result::Error) -> Option<Refusal> {
        match e {
            diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::Unknown, info) => {
                serde_json::from_value(Value::String(info.constraint_name()?.into())).ok()
            }
            _ => None,
        }
    }

    /// The status and the reason the caller is given.
    pub fn answer(self) -> (u16, &'static str) {
        match self {
            Refusal::NoSuchOrg => (404, "no such org"),
            Refusal::NoSuchTask => (404, "no such task"),
            Refusal::NotTheAssignee => (403, "only the task's assignee can act on it"),
            Refusal::TaskClosed => (409, "the task is already closed"),
            Refusal::TaskStarted => (409, "the task was already started"),
            Refusal::StoppedBeforeStart => (409, "the task was asked to stop before it started: close it with stopped"),
            Refusal::StopAsked => (409, "the task was already asked to stop"),
            Refusal::StopWhichTask => (422, "say which task to stop"),
            Refusal::AsksPaused => {
                (423, "asking agents is paused in this space, so no agent can be asked anything until it resumes")
            }
            Refusal::OnlyOwn => (423, "this space is paused, except for you and the agents on your own computers"),
            Refusal::OrgFull => (403, "this space has no room for more people"),
            Refusal::SenderNotInConversation => (403, "the sender is not in that conversation"),
            Refusal::AddresseeNotInConversation => {
                (422, "everyone a message is addressed to must be in the conversation")
            }
            Refusal::UnknownMove => (422, "a task can be started, closed or asked to stop, and nothing else"),
            Refusal::KindDoesNotFit => (422, "that kind of event does not make that move"),
            Refusal::OpenListsDiffer => (422, "each task a message opens needs its assignee"),
            Refusal::NotTheTasksConversation => (422, "a task moves in its own conversation"),
            Refusal::NoSuchConversation => (404, "no such conversation"),
            Refusal::NotAGroup => (422, "a direct conversation is its two members; make a group to have more"),
            Refusal::AlreadyAMember => (409, "they are already in that conversation"),
            Refusal::NotAMember => (404, "they are not in that conversation"),
        }
    }
}

/// What one call to `sb_append` writes.
pub struct Append {
    pub org: Uuid,
    pub actor: Uuid,
    pub kind: &'static str,
    pub conversation: Option<Uuid>,
    pub task: Option<Uuid>,
    pub mv: Option<&'static str>,
    pub open: Vec<(Uuid, Uuid)>,
    pub idempotency_key: Option<String>,
    pub body: Value,
}

/// When a task was opened and when its turn started, if it has.
pub type TaskTimes = (DateTime<Utc>, Option<DateTime<Utc>>);

/// Stores an event. With it come the times of the task it started or closed, for the metrics: read on the same
/// connection, so counting never waits for another, and left out if they cannot be read.
pub async fn append(pool: &Pool, a: Append) -> Result<(Event, Option<TaskTimes>), diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let (ids, owners): (Vec<Uuid>, Vec<Uuid>) = a.open.iter().copied().unzip();
    let call = sb_append(
        a.org,
        a.actor,
        a.kind,
        a.conversation,
        a.task,
        a.mv,
        ids,
        owners,
        a.idempotency_key.as_deref(),
        &a.body,
    );
    let (seq, created_at, conversation): (i64, DateTime<Utc>, Uuid) = diesel::select(call).get_result(&mut c).await?;
    let times = match (a.mv, a.task) {
        (Some("running" | "closed"), Some(task)) => task_times(&mut c, a.org, task).await.ok().flatten(),
        _ => None,
    };
    let event = Event {
        seq,
        kind: a.kind.into(),
        conversation_id: Some(conversation),
        actor_id: a.actor,
        task_id: a.task,
        body: a.body,
        created_at,
    };
    Ok((event, times))
}

/// Store an answer to what this task's turn asked.
pub async fn answer(
    pool: &Pool,
    org: Uuid,
    actor: Uuid,
    task: Uuid,
    body: Value,
) -> Result<Event, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let (seq, created_at, conversation): (i64, DateTime<Utc>, Uuid) =
        diesel::select(sb_answer(org, actor, task, &body)).get_result(&mut c).await?;
    Ok(Event {
        seq,
        kind: "task.answer".into(),
        conversation_id: Some(conversation),
        actor_id: actor,
        task_id: Some(task),
        body,
        created_at,
    })
}

/// When a task was opened and when its turn started, if it has: for saying how long it waited and ran. The start is
/// looked for among the events of the task's own conversation since it was opened, which are few.
async fn task_times(
    c: &mut AsyncPgConnection,
    org: Uuid,
    id: Uuid,
) -> Result<Option<TaskTimes>, diesel::result::Error> {
    #[derive(QueryableByName)]
    struct Times {
        #[diesel(sql_type = st::Timestamptz)]
        opened: DateTime<Utc>,
        #[diesel(sql_type = st::Nullable<st::Timestamptz>)]
        started: Option<DateTime<Utc>>,
    }
    let found: Option<Times> = diesel::sql_query(
        "SELECT t.created_at AS opened, (SELECT e.created_at FROM event e WHERE e.organization_id = t.organization_id \
         AND e.conversation_id = t.conversation_id AND e.seq > t.opened_seq AND e.seq <= COALESCE(t.closed_seq, e.seq) \
         AND e.task_id = t.id AND e.kind = 'task.started' ORDER BY e.seq LIMIT 1) AS started \
         FROM task t WHERE t.organization_id = $1 AND t.id = $2",
    )
    .bind::<st::Uuid, _>(org)
    .bind::<st::Uuid, _>(id)
    .get_result(c)
    .await
    .optional()?;
    Ok(found.map(|t| (t.opened, t.started)))
}

/// An event as the org's tail reads it, with what a connection needs to decide whether it may send it on.
pub struct Tailed {
    pub event: Event,
    /// Who owns the event's task, if it has one.
    pub task_owner: Option<Uuid>,
}

impl Tailed {
    /// Whose place in the org the event changes: the actor made or changed, or whoever was added or removed.
    pub fn about(&self) -> Option<Uuid> {
        let b = &self.event.body;
        let id = match self.event.kind.as_str() {
            "actor.changed" => &b["id"],
            "member.changed" if b["added"].is_string() => &b["added"],
            "member.changed" => &b["removed"],
            _ => return None,
        };
        id.as_str()?.parse().ok()
    }
}

/// Up to `limit` events of an org after `after`, in order, whoever may read them: for the org's tail.
pub async fn events_after(
    pool: &Pool,
    org: Uuid,
    after: i64,
    limit: i64,
) -> Result<Vec<Tailed>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let rows: Vec<(Event, Option<Uuid>)> = event::table
        .left_join(task::table.on(task::id.nullable().eq(event::task_id)))
        .filter(event::organization_id.eq(org))
        .filter(event::seq.gt(after))
        .order(event::seq)
        .limit(limit)
        .select((Event::as_select(), task::assignee_id.nullable()))
        .load(&mut c)
        .await?;
    Ok(rows.into_iter().map(|(event, task_owner)| Tailed { event, task_owner }).collect())
}

/// The one rule for reading, as a filter on `event`: these actors may read an event that is in no conversation, or
/// in one that a stay of theirs covers, or that is on a task one of them owns. A person reads as themself and a runner
/// as the agents it hosts. A removed agent is still the assignee of the task it was working on, which is how its runner hears the
/// turn was asked to stop.
fn readable(actors: &[Uuid]) -> Box<dyn BoxableExpression<event::table, diesel::pg::Pg, SqlType = st::Bool>> {
    let rule = diesel::dsl::sql::<st::Bool>("(event.conversation_id IS NULL OR EXISTS (SELECT 1 FROM conversation_member m WHERE m.conversation_id = event.conversation_id AND m.actor_id = ANY(")
        .bind::<st::Array<st::Uuid>, _>(actors.to_vec())
        .sql(") AND m.joined_seq <= event.seq AND (m.left_seq IS NULL OR event.seq <= m.left_seq)) OR EXISTS (SELECT 1 FROM task t WHERE t.id = event.task_id AND t.assignee_id = ANY(")
        .bind::<st::Array<st::Uuid>, _>(actors.to_vec())
        .sql(")))");
    Box::new(rule)
}

/// Up to `limit` events after `after` that `actors` may read, in order, and none past `upto` if it is given.
pub async fn events_for(
    pool: &Pool,
    org: Uuid,
    actors: &[Uuid],
    after: i64,
    upto: Option<i64>,
    limit: i64,
) -> Result<Vec<Event>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    event::table
        .filter(event::organization_id.eq(org))
        .filter(event::seq.gt(after))
        .filter(event::seq.le(upto.unwrap_or(i64::MAX)))
        .filter(readable(actors))
        .order(event::seq)
        .limit(limit)
        .select(Event::as_select())
        .load(&mut c)
        .await
}

/// One conversation's events that `actors` may read, in order: up to `limit` after `after`, or with `before` the
/// newest `limit` below it, which is how a client reads a conversation backwards without reading the org's whole log.
pub async fn conversation_events(
    pool: &Pool,
    org: Uuid,
    actors: &[Uuid],
    conversation: Uuid,
    after: i64,
    before: Option<i64>,
    limit: i64,
) -> Result<Vec<Event>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let q = event::table
        .filter(event::organization_id.eq(org))
        .filter(event::conversation_id.eq(conversation))
        .filter(readable(actors))
        .select(Event::as_select())
        .limit(limit);
    match before {
        Some(before) => {
            let mut rows: Vec<Event> = q.filter(event::seq.lt(before)).order(event::seq.desc()).load(&mut c).await?;
            rows.reverse();
            Ok(rows)
        }
        None => q.filter(event::seq.gt(after)).order(event::seq).load(&mut c).await,
    }
}

/// The stays of some actors in the org's conversations: what a connection keeps to apply the reading rule to what
/// passes, without asking the database about each frame.
#[derive(Default)]
pub struct Scope {
    pub actors: Vec<Uuid>,
    stays: std::collections::HashMap<Uuid, Vec<(i64, Option<i64>)>>,
}

impl Scope {
    /// Whether any of the actors was ever in this conversation.
    pub fn knows(&self, conversation: Uuid) -> bool {
        self.stays.contains_key(&conversation)
    }

    /// Whether any of these actors was ever in a conversation at the same time as any of those.
    pub fn meets(&self, others: &Self) -> bool {
        let before = |joined: i64, left: Option<i64>| left.is_none_or(|left| joined < left);
        self.stays.iter().any(|(c, mine)| {
            let theirs = others.stays.get(c).into_iter().flatten();
            theirs.into_iter().any(|(j, l)| mine.iter().any(|(mj, ml)| before(*j, *ml) && before(*mj, *l)))
        })
    }

    /// The reading rule. Something passing has no seq (0) and is read by whoever is in the conversation now.
    pub fn reads(&self, conversation: Option<Uuid>, seq: i64, task_owner: Option<Uuid>) -> bool {
        let Some(conversation) = conversation else { return true };
        let at = if seq == 0 { i64::MAX } else { seq };
        task_owner.is_some_and(|o| self.actors.contains(&o))
            || self.stays.get(&conversation).is_some_and(|stays| {
                stays.iter().any(|(joined, left)| *joined <= at && left.is_none_or(|left| at <= left))
            })
    }
}

pub async fn scope(pool: &Pool, org: Uuid, actors: Vec<Uuid>) -> Result<Scope, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let rows: Vec<(Uuid, i64, Option<i64>)> = conversation_member::table
        .filter(conversation_member::organization_id.eq(org))
        .filter(conversation_member::actor_id.eq_any(&actors))
        .select((conversation_member::conversation_id, conversation_member::joined_seq, conversation_member::left_seq))
        .load(&mut c)
        .await?;
    let mut stays: std::collections::HashMap<Uuid, Vec<(i64, Option<i64>)>> = Default::default();
    for (conversation, joined, left) in rows {
        stays.entry(conversation).or_default().push((joined, left));
    }
    Ok(Scope { actors, stays })
}

/// The event a sender already posted under this idempotency key, for answering a retry.
pub async fn event_by_idempotency_key(
    pool: &Pool,
    org: Uuid,
    actor: Uuid,
    key: &str,
) -> Result<Option<Event>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    event::table
        .filter(event::organization_id.eq(org))
        .filter(event::actor_id.eq(actor))
        .filter(event::idempotency_key.eq(key))
        .select(Event::as_select())
        .first(&mut c)
        .await
        .optional()
}

pub async fn org_seq(pool: &Pool, org: Uuid) -> Result<i64, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    organization::table.find(org).select(organization::last_seq).first(&mut c).await
}

pub async fn actors(pool: &Pool, org: Uuid) -> Result<Vec<Actor>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    actor::table
        .filter(actor::organization_id.eq(org))
        .order(actor::handle)
        .select(Actor::as_select())
        .load(&mut c)
        .await
}

/// The agents a runner hosts now, as the database has them.
pub async fn hosted(pool: &Pool, org: Uuid, runner: Uuid) -> Result<Vec<Uuid>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    actor::table
        .filter(actor::organization_id.eq(org))
        .filter(actor::runner_id.eq(runner))
        .select(actor::id)
        .load(&mut c)
        .await
}

/// What an org's agents can be given from outside: an extension, which is an MCP server, or a module, which is a
/// service that works with the org through this API. The server knows nothing of what either does.
#[derive(Queryable, Selectable, Serialize, Clone, Debug)]
#[diesel(table_name = connection)]
pub struct Connection {
    pub id: Uuid,
    #[serde(skip)]
    pub organization_id: Uuid,
    pub kind: String,
    pub name: String,
    pub title: String,
    /// Where it is asked, if it is (src/outside.rs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// What goes with each question. A module's is shown once, to the admin who set the address; an extension's is
    /// the key it was added with, and is never shown.
    #[serde(skip)]
    pub secret: Option<String>,
    /// What a module asked for and an admin agreed to: `speak`, `read`, `rest`.
    pub asks: Vec<String>,
    /// Its tools, each `{"name", "description", "inputSchema"}`.
    pub tools: Value,
    pub added_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<DateTime<Utc>>,
}

impl Connection {
    pub fn is_module(&self) -> bool {
        self.kind == "module"
    }
}

/// A connection to be made.
pub struct NewConnection<'a> {
    pub kind: &'a str,
    pub name: &'a str,
    pub title: &'a str,
    pub url: Option<&'a str>,
    pub secret: Option<&'a str>,
    pub asks: &'a [String],
    pub tools: &'a Value,
    pub by: Uuid,
}

/// Keep the tools a connection has now. None if the org has no such connection that is not removed.
pub async fn set_connection_tools(
    pool: &Pool,
    org: Uuid,
    id: Uuid,
    tools: &Value,
) -> Result<Option<Connection>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let set: Option<Connection> = diesel::update(connection::table)
            .filter(connection::organization_id.eq(org))
            .filter(connection::id.eq(id))
            .filter(connection::removed_at.is_null())
            .set(connection::tools.eq(tools))
            .returning(Connection::as_returning())
            .get_result(c)
            .await
            .optional()?;
        if let Some(x) = &set {
            let target = Some((x.kind.as_str(), Some(x.id), x.name.as_str()));
            let detail = json!({"tools": x.tools.as_array().map_or(0, Vec::len)});
            record(c, Entry { org: Some(org), action: "connection.tools_read", target, detail }).await?;
        }
        Ok(set)
    })
    .await
}

/// Say where a connection is asked, with the secret its questions carry, or with None that it is not asked. None if
/// the org has no such connection that is not removed.
pub async fn set_connection_address(
    pool: &Pool,
    org: Uuid,
    id: Uuid,
    address: Option<(&str, &str)>,
) -> Result<Option<Connection>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let set: Option<Connection> = diesel::update(connection::table)
            .filter(connection::organization_id.eq(org))
            .filter(connection::id.eq(id))
            .filter(connection::kind.eq("module"))
            .filter(connection::removed_at.is_null())
            .set((connection::url.eq(address.map(|a| a.0)), connection::secret.eq(address.map(|a| a.1))))
            .returning(Connection::as_returning())
            .get_result(c)
            .await
            .optional()?;
        if let Some(x) = &set {
            let target = Some((x.kind.as_str(), Some(x.id), x.name.as_str()));
            let detail = json!({"url": x.url});
            record(c, Entry { org: Some(org), action: "connection.address_set", target, detail }).await?;
        }
        Ok(set)
    })
    .await
}

/// The connections that are on for an agent, by name.
pub async fn connections_on(pool: &Pool, org: Uuid, agent: Uuid) -> Result<Vec<Connection>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    agent_connection::table
        .inner_join(connection::table.on(connection::id.eq(agent_connection::connection_id)))
        .inner_join(actor::table.on(actor::id.eq(agent_connection::actor_id)))
        .filter(agent_connection::organization_id.eq(org))
        .filter(agent_connection::actor_id.eq(agent))
        .filter(agent_connection::enabled.eq(true))
        .filter(connection::removed_at.is_null())
        .filter(actor::removed_at.is_null())
        .filter(diesel::dsl::sql::<diesel::sql_types::Bool>(OWNER_IS_HERE))
        .select(Connection::as_select())
        .order(connection::name)
        .load(&mut c)
        .await
}

/// Which agents each of an org's connections is on for.
pub async fn on_for(pool: &Pool, org: Uuid) -> Result<Vec<(Uuid, Uuid)>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    agent_connection::table
        .inner_join(actor::table.on(actor::id.eq(agent_connection::actor_id)))
        .filter(agent_connection::organization_id.eq(org))
        .filter(agent_connection::enabled.eq(true))
        .filter(actor::removed_at.is_null())
        .filter(diesel::dsl::sql::<diesel::sql_types::Bool>(OWNER_IS_HERE))
        .select((agent_connection::connection_id, agent_connection::actor_id))
        .order(agent_connection::actor_id)
        .load(&mut c)
        .await
}

/// Add a connection to an org. None if one that is not removed already has the name.
pub async fn create_connection(
    pool: &Pool,
    org: Uuid,
    new: NewConnection<'_>,
) -> Result<Option<Connection>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let made: Option<Connection> = diesel::insert_into(connection::table)
            .values((
                connection::id.eq(Uuid::now_v7()),
                connection::organization_id.eq(org),
                connection::kind.eq(new.kind),
                connection::name.eq(new.name),
                connection::title.eq(new.title),
                connection::url.eq(new.url),
                connection::secret.eq(new.secret),
                connection::asks.eq(new.asks),
                connection::tools.eq(new.tools),
                connection::added_by.eq(new.by),
            ))
            .on_conflict_do_nothing()
            .returning(Connection::as_returning())
            .get_result(c)
            .await
            .optional()?;
        if let Some(x) = &made {
            let target = Some((x.kind.as_str(), Some(x.id), x.name.as_str()));
            record(
                c,
                Entry {
                    org: Some(org),
                    action: "connection.made",
                    target,
                    detail: json!({"url": x.url, "asks": x.asks}),
                },
            )
            .await?;
        }
        Ok(made)
    })
    .await
}

/// An org's connections that are not removed, by name.
pub async fn connections(pool: &Pool, org: Uuid) -> Result<Vec<Connection>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    connection::table
        .filter(connection::organization_id.eq(org))
        .filter(connection::removed_at.is_null())
        .order(connection::name)
        .select(Connection::as_select())
        .load(&mut c)
        .await
}

pub async fn connection_by_id(pool: &Pool, org: Uuid, id: Uuid) -> Result<Option<Connection>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    connection::table
        .filter(connection::organization_id.eq(org))
        .filter(connection::id.eq(id))
        .select(Connection::as_select())
        .first(&mut c)
        .await
        .optional()
}

/// Remove a connection: every token of its is revoked, and it reads nothing more. Gives it and the tokens revoked,
/// or None if the org has no such connection that is not already removed.
///
/// Its row is held first, as `store_token` holds it, so no token is made beside the removal and left working.
pub async fn remove_connection(
    pool: &Pool,
    org: Uuid,
    id: Uuid,
) -> Result<Option<(Connection, Vec<Uuid>)>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        if hold(c, org, Who::Service(id)).await? != Some(None) {
            return Ok(None);
        }
        let gone: Connection = diesel::update(connection::table.filter(connection::id.eq(id)))
            .set(connection::removed_at.eq(diesel::dsl::now))
            .returning(Connection::as_returning())
            .get_result(c)
            .await?;
        // What it was asked with goes now: nothing sends it again, and an extension's is a key to somewhere else. A
        // module has an address and a secret, or neither.
        let row = diesel::update(connection::table.filter(connection::id.eq(id)));
        if gone.is_module() {
            row.set((connection::url.eq(None::<String>), connection::secret.eq(None::<String>))).execute(c).await?;
        } else {
            row.set(connection::secret.eq(None::<String>)).execute(c).await?;
        }
        let revoked = revoke_tokens_of(c, org, Who::Service(id)).await?;
        let target = Some((gone.kind.as_str(), Some(id), gone.name.as_str()));
        let detail = json!({"tokens_revoked": revoked.len()});
        record(c, Entry { org: Some(org), action: "connection.removed", target, detail }).await?;
        Ok(Some((gone, revoked)))
    })
    .await
}

/// An agent whose owner was removed from the org is one no connection works for: its owner switched the connection
/// on, and is no longer there to switch it off.
const OWNER_IS_HERE: &str =
    "EXISTS (SELECT 1 FROM actor owner WHERE owner.id = actor.owner_id AND owner.removed_at IS NULL)";

/// What was posted at these seqs of an org: the conversation, and the owner of the task it was part of, if any.
/// These are what the reading rule is asked about.
pub async fn posted_at(
    pool: &Pool,
    org: Uuid,
    seqs: &[i64],
) -> Result<std::collections::HashMap<i64, (Option<Uuid>, Option<Uuid>)>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let rows: Vec<(i64, Option<Uuid>, Option<Uuid>)> = event::table
        .left_join(task::table.on(task::id.nullable().eq(event::task_id)))
        .filter(event::organization_id.eq(org))
        .filter(event::seq.eq_any(seqs))
        .select((event::seq, event::conversation_id, task::assignee_id.nullable()))
        .load(&mut c)
        .await?;
    Ok(rows.into_iter().map(|(seq, conversation, owner)| (seq, (conversation, owner))).collect())
}

/// The agents a module is on for: whose eyes it reads with. None if it was not given leave to read, or once it is removed, and never an agent that
/// was, or whose owner was.
pub async fn served(pool: &Pool, org: Uuid, id: Uuid) -> Result<Vec<Uuid>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    agent_connection::table
        .inner_join(connection::table.on(connection::id.eq(agent_connection::connection_id)))
        .inner_join(actor::table.on(actor::id.eq(agent_connection::actor_id)))
        .filter(agent_connection::organization_id.eq(org))
        .filter(agent_connection::connection_id.eq(id))
        .filter(agent_connection::enabled.eq(true))
        .filter(connection::removed_at.is_null())
        .filter(actor::removed_at.is_null())
        .filter(diesel::dsl::sql::<diesel::sql_types::Bool>(OWNER_IS_HERE))
        .filter(connection::asks.contains(vec!["read"]))
        .select(agent_connection::actor_id)
        .order(agent_connection::actor_id)
        .load(&mut c)
        .await
}

/// One agent's switch for one connection, as its owner and the connection see it.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Switch {
    pub agent: Uuid,
    pub connection: String,
    pub on: bool,
    pub settings: Value,
    pub updated_at: DateTime<Utc>,
}

type SwitchRow = (Uuid, String, bool, Value, DateTime<Utc>);

fn switch((agent, connection, on, settings, updated_at): SwitchRow) -> Switch {
    Switch { agent, connection, on, settings, updated_at }
}

/// The switches of one agent, or with `of` those of one connection that are on: the agents it works for.
pub async fn switches(
    pool: &Pool,
    org: Uuid,
    agent: Option<Uuid>,
    of: Option<Uuid>,
) -> Result<Vec<Switch>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let mut q = agent_connection::table
        .inner_join(connection::table.on(connection::id.eq(agent_connection::connection_id)))
        .inner_join(actor::table.on(actor::id.eq(agent_connection::actor_id)))
        .filter(agent_connection::organization_id.eq(org))
        .filter(connection::removed_at.is_null())
        .filter(actor::removed_at.is_null())
        .select((
            agent_connection::actor_id,
            connection::name,
            agent_connection::enabled,
            agent_connection::settings,
            agent_connection::updated_at,
        ))
        .order((connection::name, agent_connection::actor_id))
        .into_boxed();
    if let Some(agent) = agent {
        q = q.filter(agent_connection::actor_id.eq(agent));
    }
    if let Some(of) = of {
        q = q
            .filter(agent_connection::connection_id.eq(of))
            .filter(agent_connection::enabled.eq(true))
            .filter(diesel::dsl::sql::<diesel::sql_types::Bool>(OWNER_IS_HERE));
    }
    Ok(q.load::<SwitchRow>(&mut c).await?.into_iter().map(switch).collect())
}

/// What became of a switch that was to be set.
pub enum Switched {
    Set(Switch),
    /// The org has no agent with that id that this person owns.
    NotTheirs,
    /// The org has no connection of that name.
    NoConnection,
}

/// What `set_switch` is asked: the agent, the person asking, its owner if it has to be theirs (an admin switching
/// another's agent off names none), the connection's name, and the switch.
pub struct SetSwitch<'a> {
    pub agent: Uuid,
    pub by: Uuid,
    pub owner: Option<Uuid>,
    pub name: &'a str,
    pub on: bool,
    pub settings: Option<&'a Value>,
}

/// Switch a connection on or off for an agent, by its owner. Without `settings` they stay as they were. The agent is
/// logged as changed, so its runner starts its next turn in a new session and the connection's stream reads its
/// stays again.
pub async fn set_switch(pool: &Pool, org: Uuid, set: SetSwitch<'_>) -> Result<Switched, diesel::result::Error> {
    let SetSwitch { agent, by, owner, name, on, settings } = set;
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let seq = next_seq(c, org).await?;
        let theirs: Option<Actor> = actor::table
            .filter(actor::organization_id.eq(org))
            .filter(actor::id.eq(agent))
            .filter(actor::kind.eq("agent"))
            .filter(actor::removed_at.is_null())
            .select(Actor::as_select())
            .for_no_key_update()
            .first(c)
            .await
            .optional()?;
        // With an owner named, the agent has to be that person's still: it can be handed on between the check that
        // let the caller in and here.
        let Some(theirs) = theirs.filter(|a| owner.is_none() || a.owner_id == owner) else {
            return Ok(Switched::NotTheirs);
        };
        let found: Option<Uuid> = connection::table
            .filter(connection::organization_id.eq(org))
            .filter(connection::name.eq(name))
            .filter(connection::removed_at.is_null())
            .select(connection::id)
            .for_key_share()
            .first(c)
            .await
            .optional()?;
        let Some(found) = found else { return Ok(Switched::NoConnection) };
        let (enabled, kept, updated_at): (bool, Value, DateTime<Utc>) = diesel::insert_into(agent_connection::table)
            .values((
                agent_connection::id.eq(Uuid::now_v7()),
                agent_connection::organization_id.eq(org),
                agent_connection::connection_id.eq(found),
                agent_connection::actor_id.eq(agent),
                agent_connection::enabled.eq(on),
                agent_connection::settings.eq(settings.cloned().unwrap_or_else(|| json!({}))),
            ))
            .on_conflict((agent_connection::connection_id, agent_connection::actor_id))
            .do_update()
            .set((
                agent_connection::enabled.eq(on),
                settings.map(|s| agent_connection::settings.eq(s.clone())),
                agent_connection::updated_at.eq(diesel::dsl::now),
            ))
            .returning((agent_connection::enabled, agent_connection::settings, agent_connection::updated_at))
            .get_result(c)
            .await?;
        logged(c, seq, by, &theirs).await?;
        let target = Some(("agent", Some(agent), theirs.handle.as_str()));
        let detail = json!({"connection": name, "on": on});
        record(c, Entry { org: Some(org), action: "agent.connection_set", target, detail }).await?;
        Ok(Switched::Set(Switch { agent, connection: name.to_owned(), on: enabled, settings: kept, updated_at }))
    })
    .await
}

/// Tasks that are not closed, oldest first, that `actors` may know of: those one of them owns, and those in a
/// conversation one of them is in now. With `assignee`, only that actor's: its inbox.
pub async fn inbox(
    pool: &Pool,
    org: Uuid,
    actors: &[Uuid],
    assignee: Option<Uuid>,
) -> Result<Vec<Task>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let known = diesel::dsl::sql::<st::Bool>("(task.assignee_id = ANY(")
        .bind::<st::Array<st::Uuid>, _>(actors.to_vec())
        .sql(") OR EXISTS (SELECT 1 FROM conversation_member m WHERE m.conversation_id = task.conversation_id AND m.left_seq IS NULL AND m.actor_id = ANY(")
        .bind::<st::Array<st::Uuid>, _>(actors.to_vec())
        .sql(")))");
    let mut q = task::table
        .filter(task::organization_id.eq(org))
        .filter(task::state.ne("closed"))
        .filter(known)
        .order(task::opened_seq)
        .select(Task::as_select())
        .into_boxed();
    if let Some(assignee) = assignee {
        q = q.filter(task::assignee_id.eq(assignee));
    }
    q.load(&mut c).await
}

pub async fn task_by_id(pool: &Pool, org: Uuid, id: Uuid) -> Result<Option<Task>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    task::table
        .filter(task::organization_id.eq(org))
        .filter(task::id.eq(id))
        .select(Task::as_select())
        .first(&mut c)
        .await
        .optional()
}

/// A conversation as the one listing it sees it.
#[derive(QueryableByName, Serialize, Clone, Debug)]
pub struct Conversation {
    #[diesel(sql_type = st::Uuid)]
    pub id: Uuid,
    #[diesel(sql_type = st::Text)]
    pub kind: String,
    #[diesel(sql_type = st::Nullable<st::Text>)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Who is in it now.
    #[diesel(sql_type = st::Array<st::Uuid>)]
    pub members: Vec<Uuid>,
    /// The newest event of it the caller may read, and when that was: 0 and nothing if there is none.
    #[diesel(sql_type = st::BigInt)]
    pub last_seq: i64,
    #[diesel(sql_type = st::Nullable<st::Timestamptz>)]
    pub last_at: Option<DateTime<Utc>>,
    /// How far the caller has read, and how many messages from others they may read past that.
    #[diesel(sql_type = st::BigInt)]
    pub last_read_seq: i64,
    #[diesel(sql_type = st::BigInt)]
    pub unread: i64,
    /// The caller was in it and no longer is. They can read what they could, and nothing new.
    #[diesel(sql_type = st::Bool)]
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub left: bool,
}

/// The conversations `actors` are or were in, oldest first (a conversation's id is a uuidv7, so id order is made
/// order). Everything counted is counted by the reading rule, so someone who left sees the conversation as they left it.
pub async fn conversations(
    pool: &Pool,
    org: Uuid,
    actors: &[Uuid],
) -> Result<Vec<Conversation>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    const MAY_READ: &str = "EXISTS (SELECT 1 FROM conversation_member m WHERE m.conversation_id = c.id AND m.actor_id = ANY($2) AND m.joined_seq <= e.seq AND (m.left_seq IS NULL OR e.seq <= m.left_seq))";
    diesel::sql_query(format!(
        "SELECT c.id, c.kind, c.title,
                coalesce((SELECT array_agg(m.actor_id ORDER BY m.id) FROM conversation_member m WHERE m.conversation_id = c.id AND m.left_seq IS NULL), '{{}}') AS members,
                coalesce(latest.seq, 0) AS last_seq, latest.created_at AS last_at, mine.last_read_seq, NOT mine.here AS \"left\",
                (SELECT count(*) FROM event e WHERE e.organization_id = c.organization_id AND e.conversation_id = c.id AND e.kind = 'message'
                    AND e.seq > mine.last_read_seq AND e.actor_id <> ALL($2) AND {MAY_READ}) AS unread
         FROM conversation c
         JOIN LATERAL (SELECT bool_or(m.left_seq IS NULL) AS here, max(m.last_read_seq) AS last_read_seq FROM conversation_member m
                       WHERE m.conversation_id = c.id AND m.actor_id = ANY($2) HAVING count(*) > 0) mine ON true
         LEFT JOIN LATERAL (SELECT e.seq, e.created_at FROM event e WHERE e.organization_id = c.organization_id AND e.conversation_id = c.id AND {MAY_READ}
                            ORDER BY e.seq DESC LIMIT 1) latest ON true
         WHERE c.organization_id = $1 ORDER BY c.id"
    ))
    .bind::<st::Uuid, _>(org)
    .bind::<st::Array<st::Uuid>, _>(actors)
    .load(&mut c)
    .await
}

/// Add `actor` to a group or remove them from it, as `by`, who must be in it now. Gives the `member.changed` event.
pub async fn change_member(
    pool: &Pool,
    org: Uuid,
    by: Uuid,
    conversation: Uuid,
    actor: Uuid,
    add: bool,
) -> Result<Event, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let (seq, created_at): (i64, DateTime<Utc>) = c
        .transaction(async |c| {
            let changed = diesel::select(sb_member(org, by, conversation, actor, add)).get_result(c).await?;
            let action = if add { "conversation.member_added" } else { "conversation.member_removed" };
            let detail = json!({"conversation": conversation});
            record(c, Entry { org: Some(org), action, target: Some(("actor", Some(actor), "")), detail }).await?;
            Ok::<_, diesel::result::Error>(changed)
        })
        .await?;
    let body = crate::body::json(if add {
        crate::body::MemberChanged::Added(actor)
    } else {
        crate::body::MemberChanged::Removed(actor)
    });
    Ok(Event {
        seq,
        kind: "member.changed".into(),
        conversation_id: Some(conversation),
        actor_id: by,
        task_id: None,
        body,
        created_at,
    })
}

/// `actor` has read their conversation up to `seq`. It only moves forward, and never past the org's newest event.
/// None if they are not in that conversation now.
pub async fn mark_read(
    pool: &Pool,
    org: Uuid,
    conversation: Uuid,
    actor: Uuid,
    seq: i64,
) -> Result<Option<i64>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let mine = conversation_member::table
        .filter(conversation_member::organization_id.eq(org))
        .filter(conversation_member::conversation_id.eq(conversation))
        .filter(conversation_member::actor_id.eq(actor))
        .filter(conversation_member::left_seq.is_null());
    let to = diesel::dsl::sql::<st::BigInt>("greatest(last_read_seq, least(")
        .bind::<st::BigInt, _>(seq)
        .sql(", (SELECT last_seq FROM organization WHERE id = conversation_member.organization_id)))");
    diesel::update(mine)
        .set(conversation_member::last_read_seq.eq(to))
        .returning(conversation_member::last_read_seq)
        .get_result(&mut c)
        .await
        .optional()
}

/// The direct-message conversation between two actors, made on first use.
pub async fn dm_conversation(pool: &Pool, org: Uuid, a: Uuid, b: Uuid) -> Result<Uuid, diesel::result::Error> {
    let (low, high) = if a < b { (a, b) } else { (b, a) };
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let made: Option<Uuid> = diesel::insert_into(conversation::table)
            .values((
                conversation::id.eq(Uuid::now_v7()),
                conversation::organization_id.eq(org),
                conversation::kind.eq("dm"),
                conversation::dm_low_id.eq(low),
                conversation::dm_high_id.eq(high),
            ))
            .on_conflict((conversation::organization_id, conversation::dm_low_id, conversation::dm_high_id))
            .do_nothing()
            .returning(conversation::id)
            .get_result(c)
            .await
            .optional()?;
        match made {
            Some(id) => {
                let members: Vec<_> = if a == b { vec![a] } else { vec![a, b] };
                let rows: Vec<_> = members
                    .iter()
                    .map(|m| {
                        (
                            conversation_member::organization_id.eq(org),
                            conversation_member::conversation_id.eq(id),
                            conversation_member::actor_id.eq(*m),
                        )
                    })
                    .collect();
                diesel::insert_into(conversation_member::table).values(rows).execute(c).await?;
                // It is made for what `a` is about to say in it: refused that, they leave no empty one.
                only_own(c, org, id, a, Some(b)).await?;
                Ok(id)
            }
            None => {
                conversation::table
                    .filter(conversation::organization_id.eq(org))
                    .filter(conversation::dm_low_id.eq(low))
                    .filter(conversation::dm_high_id.eq(high))
                    .select(conversation::id)
                    .first(c)
                    .await
            }
        }
    })
    .await
}

/// Refuse with `Refusal::OnlyOwn` what this person or agent would say in a conversation, to `to` if it names one
/// other: see `sb_only_own` in the migration.
async fn only_own(
    c: &mut AsyncPgConnection,
    org: Uuid,
    conversation: Uuid,
    from: Uuid,
    to: Option<Uuid>,
) -> Result<(), diesel::result::Error> {
    // Only an agent is asked anything, and not by itself.
    let asked = "ARRAY(SELECT id FROM actor WHERE id = $4 AND kind = 'agent' AND id <> $2)";
    diesel::sql_query(format!("SELECT sb_only_own($1, $2, $3, {asked})"))
        .bind::<st::Uuid, _>(org)
        .bind::<st::Uuid, _>(from)
        .bind::<st::Uuid, _>(conversation)
        .bind::<st::Nullable<st::Uuid>, _>(to)
        .execute(c)
        .await?;
    Ok(())
}

/// Make a group for `by`, who is one of its members.
pub async fn group_conversation(
    pool: &Pool,
    org: Uuid,
    by: Uuid,
    title: &str,
    members: &[Uuid],
) -> Result<Uuid, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let id = Uuid::now_v7();
    c.transaction(async |c| {
        diesel::insert_into(conversation::table)
            .values((
                conversation::id.eq(id),
                conversation::organization_id.eq(org),
                conversation::kind.eq("group"),
                conversation::title.eq(title),
            ))
            .execute(c)
            .await?;
        let rows: Vec<_> = members
            .iter()
            .map(|m| {
                (
                    conversation_member::organization_id.eq(org),
                    conversation_member::conversation_id.eq(id),
                    conversation_member::actor_id.eq(*m),
                )
            })
            .collect();
        diesel::insert_into(conversation_member::table).values(rows).execute(c).await?;
        // Nobody else is brought in while each is left only their own.
        only_own(c, org, id, by, None).await?;
        Ok(id)
    })
    .await
}

/// An org's slug and name, for showing which org a client is signed in to.
pub async fn org_info(pool: &Pool, org: Uuid) -> Result<(String, String), diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    organization::table.find(org).select((organization::slug, organization::name)).first(&mut c).await
}

pub async fn create_org(pool: &Pool, slug: &str, name: &str) -> Result<Uuid, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let id = Uuid::now_v7();
    c.transaction(async |c| {
        diesel::insert_into(organization::table)
            .values((organization::id.eq(id), organization::slug.eq(slug), organization::name.eq(name)))
            .execute(c)
            .await?;
        // In the server's own log, as it is the server's admin who makes one, and in the org's, where it is first.
        let made = |org| Entry {
            org,
            action: "org.made",
            target: Some(("org", Some(id), slug)),
            detail: json!({"name": name}),
        };
        record(c, made(None)).await?;
        record(c, made(Some(id))).await
    })
    .await?;
    Ok(id)
}

/// Take the org's next seq. This locks the org's row until the transaction ends, as `sb_append` does, so whatever is
/// written under it has its place in the org's one order. `NotFound` if there is no such org.
async fn next_seq(c: &mut AsyncPgConnection, org: Uuid) -> Result<i64, diesel::result::Error> {
    diesel::update(organization::table.find(org))
        .set(organization::last_seq.eq(organization::last_seq + 1))
        .returning(organization::last_seq)
        .get_result(c)
        .await
}

/// Who is in an org is part of its log. Store an actor, new or changed, as an `actor.changed` event at `seq`, and
/// tell every instance to drop the directory it was keeping. `by` is whoever made the change. Call this in the
/// transaction that changed the actor, after `next_seq`: the org's row is locked before the actor's, which is the
/// order a post takes them in, so a change and a post cannot deadlock.
async fn logged(c: &mut AsyncPgConnection, seq: i64, by: Uuid, a: &Actor) -> Result<(), diesel::result::Error> {
    let body = serde_json::to_value(a).expect("an actor is always JSON");
    diesel::insert_into(event::table)
        .values((
            event::organization_id.eq(a.organization_id),
            event::seq.eq(seq),
            event::kind.eq("actor.changed"),
            event::actor_id.eq(by),
            event::body.eq(body),
        ))
        .execute(c)
        .await?;
    diesel::sql_query("SELECT pg_notify('sb_directory', $1)")
        .bind::<st::Text, _>(a.organization_id.to_string())
        .execute(c)
        .await?;
    Ok(())
}

pub struct NewActor<'a> {
    pub org: Uuid,
    pub kind: &'a str,
    pub handle: &'a str,
    pub name: &'a str,
    pub owner: Option<Uuid>,
    pub runner: Option<Uuid>,
    pub instructions: &'a str,
    pub harness: Option<&'a str>,
    pub model: Option<&'a str>,
    /// For a person: their email, if they have one, and their role.
    pub email: Option<&'a str>,
    pub role: Option<&'a str>,
}

/// Make an actor, and log it. An agent is logged as made by its owner, a person as made by themself.
pub async fn create_actor(pool: &Pool, n: NewActor<'_>) -> Result<Actor, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let id = Uuid::now_v7();
    c.transaction(async |c| {
        let seq = next_seq(c, n.org).await?;
        if n.kind == "person" {
            // A place held for them is theirs, but not one more than there is room for.
            room(c, n.org, n.email, false).await?;
            room(c, n.org, n.email, true).await?;
        }
        let made: Actor = diesel::insert_into(actor::table)
            .values((
                actor::id.eq(id),
                actor::organization_id.eq(n.org),
                actor::kind.eq(n.kind),
                actor::handle.eq(n.handle),
                actor::name.eq(n.name),
                actor::owner_id.eq(n.owner),
                actor::runner_id.eq(n.runner),
                actor::instructions.eq(n.instructions),
                actor::harness.eq(n.harness),
                actor::model.eq(n.model),
                actor::email.eq(n.email),
                actor::role.eq(n.role),
            ))
            .returning(Actor::as_returning())
            .get_result(c)
            .await?;
        logged(c, seq, n.owner.unwrap_or(id), &made).await?;
        let (action, detail) = match n.kind {
            "person" => ("person.added", json!({"role": n.role, "email": n.email})),
            _ => ("agent.made", json!({"owner": n.owner, "runner": n.runner, "harness": n.harness, "model": n.model})),
        };
        record(c, Entry { org: Some(n.org), action, target: Some((n.kind, Some(id), n.handle)), detail }).await?;
        Ok(made)
    })
    .await
}

/// An invite as the org's admins see it. Its code is never stored, so it is never shown again.
#[derive(Queryable, Selectable, Serialize, Clone, Debug)]
#[diesel(table_name = invite)]
pub struct Invite {
    pub id: Uuid,
    #[serde(skip)]
    pub organization_id: Uuid,
    pub email: String,
    pub role: String,
    pub invited_by: Uuid,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub accepted_at: Option<DateTime<Utc>>,
    pub accepted_by: Option<Uuid>,
    pub revoked_at: Option<DateTime<Utc>>,
}

impl Invite {
    /// `open`, `accepted`, `revoked` or `expired`.
    pub fn state(&self) -> &'static str {
        if self.accepted_at.is_some() {
            "accepted"
        } else if self.revoked_at.is_some() {
            "revoked"
        } else if self.expires_at <= Utc::now() {
            "expired"
        } else {
            "open"
        }
    }
}

/// Invite an email to the org, as `by`. An invite to it that was still waiting is revoked, so only the new code works.
pub async fn create_invite(
    pool: &Pool,
    org: Uuid,
    by: Uuid,
    email: &str,
    role: &str,
    code_hash: &[u8],
    expires_at: DateTime<Utc>,
) -> Result<Invite, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        room(c, org, Some(email), false).await?;
        let waiting = invite::table
            .filter(invite::organization_id.eq(org))
            .filter(invite::email.eq(email))
            .filter(invite::accepted_at.is_null())
            .filter(invite::revoked_at.is_null());
        let replaced = diesel::update(waiting).set(invite::revoked_at.eq(diesel::dsl::now)).execute(c).await?;
        let made: Invite = diesel::insert_into(invite::table)
            .values((
                invite::id.eq(Uuid::now_v7()),
                invite::organization_id.eq(org),
                invite::email.eq(email),
                invite::role.eq(role),
                invite::invited_by.eq(by),
                invite::code_hash.eq(code_hash),
                invite::expires_at.eq(expires_at),
            ))
            .returning(Invite::as_returning())
            .get_result(c)
            .await?;
        let detail = json!({"role": role, "expires_at": expires_at, "replaced_one_waiting": replaced > 0});
        let entry =
            Entry { org: Some(org), action: "invite.made", target: Some(("invite", Some(made.id), email)), detail };
        record(c, entry).await?;
        Ok(made)
    })
    .await
}

/// The org's invites, newest first.
pub async fn invites(pool: &Pool, org: Uuid) -> Result<Vec<Invite>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    invite::table
        .filter(invite::organization_id.eq(org))
        .order(invite::id.desc())
        .select(Invite::as_select())
        .load(&mut c)
        .await
}

/// Revoke an invite that is neither accepted nor revoked yet. None if there is none to revoke.
pub async fn revoke_invite(pool: &Pool, org: Uuid, id: Uuid) -> Result<Option<Invite>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let revoked: Option<Invite> = diesel::update(
            invite::table
                .filter(invite::organization_id.eq(org))
                .filter(invite::id.eq(id))
                .filter(invite::accepted_at.is_null())
                .filter(invite::revoked_at.is_null()),
        )
        .set(invite::revoked_at.eq(diesel::dsl::now))
        .returning(Invite::as_returning())
        .get_result(c)
        .await
        .optional()?;
        if let Some(i) = &revoked {
            let target = Some(("invite", Some(i.id), i.email.as_str()));
            record(c, Entry { org: Some(org), action: "invite.revoked", target, detail: json!({}) }).await?;
        }
        Ok(revoked)
    })
    .await
}

/// The invite with this code, whatever state it is in.
pub async fn invite_by_hash(pool: &Pool, code_hash: &[u8]) -> Result<Option<Invite>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    invite::table.filter(invite::code_hash.eq(code_hash)).select(Invite::as_select()).first(&mut c).await.optional()
}

/// The orgs an email can sign in to: those where it is a person who was not removed, and those with an open invite
/// to it, or that allow it. `everyone` is the org that anyone the issuer signs in may join, if the server
/// is set to have one: it is there too, unless they were removed from it. Each with its slug and name, by slug.
///
/// `subject` is who the issuer says they are, where an ID token proved the email: an org they are in as that
/// account is theirs to sign in to even if their email has changed since. An org where someone else has the email, as
/// another account, is there too, so that signing in to it can say why not. With `only_theirs` it is not.
pub async fn orgs_of(
    pool: &Pool,
    email: &str,
    subject: Option<&str>,
    only_theirs: bool,
    everyone: Option<Said<'_>>,
) -> Result<Vec<(Uuid, String, String)>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let known = diesel::dsl::sql::<st::Bool>("(EXISTS (SELECT 1 FROM actor a WHERE a.organization_id = organization.id AND a.removed_at IS NULL AND ((a.email = ")
        .bind::<st::Text, _>(email)
        .sql(" AND COALESCE(a.subject = ")
        .bind::<st::Nullable<st::Text>, _>(subject.filter(|_| only_theirs))
        .sql(", true)) OR a.subject = ")
        .bind::<st::Nullable<st::Text>, _>(subject)
        .sql(")) OR EXISTS (SELECT 1 FROM invite i WHERE i.organization_id = organization.id AND i.accepted_at IS NULL AND i.revoked_at IS NULL AND i.expires_at > now() AND i.email = ")
        .bind::<st::Text, _>(email)
        .sql(") OR EXISTS (SELECT 1 FROM allowed_email l WHERE l.organization_id = organization.id AND l.email = ")
        .bind::<st::Text, _>(email)
        .sql(") OR ((organization.slug = ")
        .bind::<st::Nullable<st::Text>, _>(everyone.and_then(Said::slug))
        .sql(" OR organization.id = ")
        .bind::<st::Nullable<st::Uuid>, _>(everyone.and_then(Said::id))
        .sql(")")
        .sql(" AND NOT EXISTS (SELECT 1 FROM actor r WHERE r.organization_id = organization.id AND r.removed_at IS NOT NULL AND r.email = ")
        .bind::<st::Text, _>(email)
        .sql(")))");
    organization::table
        .filter(known)
        .order(organization::slug)
        .select((organization::id, organization::slug, organization::name))
        .load(&mut c)
        .await
}

/// Who the issuer says this person is, by its `sub`, or none if they never signed in through it.
pub async fn subject_of(pool: &Pool, person: Uuid) -> Result<Option<String>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    actor::table.find(person).select(actor::subject).first(&mut c).await
}

/// An email that may join an org by signing in at the issuer (migrations/0008_allowed_email.sql).
#[derive(Queryable, Selectable, Serialize)]
#[diesel(table_name = allowed_email)]
pub struct Allowed {
    pub email: String,
    pub role: String,
    pub allowed_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

/// What allowing an email came to.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AllowedAs {
    /// They may join, once, when they first sign in.
    Allowed,
    /// They are in the org already, and were made an admin of it now.
    MadeAdmin,
    /// They are in the org already, with that role or more.
    AlreadyIn,
    /// They were removed from the org, and stay out: whoever asked did not say to bring such people back.
    Removed,
}

/// Let these emails join an org by signing in at the issuer. Someone who is in it already is made an admin if that is
/// the role; nobody is made less than they are, here or in the list, so that the same emails can be sent again and
/// again. For the same reason someone who was removed is not let back in unless `bring_back` says so: a list that a
/// deploy sends would undo every removal. `by` is the admin of the org who asks, or none for the server's admin. None
/// if there is no such org.
pub async fn allow(
    pool: &Pool,
    org: Uuid,
    by: Option<Uuid>,
    emails: &[String],
    role: &str,
    bring_back: bool,
) -> Result<Option<Vec<AllowedAs>>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        // The org's row is locked first, as a sign-in locks it: an email is not allowed while its person joins.
        let there = organization::table.find(org).select(organization::id).for_update().first::<Uuid>(c).await;
        if there.optional()?.is_none() {
            return Ok(None);
        }
        let mut done = Vec::with_capacity(emails.len());
        // What to write in the audit log, once everything else is done.
        let mut entries: Vec<(&str, Option<Uuid>, &str)> = Vec::new();
        for email in emails {
            let known: Option<Actor> = actor::table
                .filter(actor::organization_id.eq(org))
                .filter(actor::email.eq(email))
                .select(Actor::as_select())
                .first(c)
                .await
                .optional()?;
            done.push(match known.filter(|a| a.removed_at.is_none() || !bring_back) {
                Some(a) if a.removed_at.is_some() => AllowedAs::Removed,
                Some(a) if role == "admin" && !a.is_admin() => {
                    let seq = next_seq(c, org).await?;
                    let now: Actor = diesel::update(actor::table.find(a.id))
                        .set(actor::role.eq("admin"))
                        .returning(Actor::as_returning())
                        .get_result(c)
                        .await?;
                    logged(c, seq, by.unwrap_or(now.id), &now).await?;
                    entries.push(("person.role_changed", Some(now.id), email));
                    AllowedAs::MadeAdmin
                }
                Some(_) => AllowedAs::AlreadyIn,
                None => {
                    room(c, org, Some(email), false).await?;
                    let row = (
                        allowed_email::organization_id.eq(org),
                        allowed_email::email.eq(email),
                        allowed_email::role.eq(role),
                        allowed_email::allowed_by.eq(by),
                    );
                    let made = diesel::insert_into(allowed_email::table).values(row);
                    let key = (allowed_email::organization_id, allowed_email::email);
                    let changed = if role == "admin" {
                        let given = (allowed_email::role.eq(role), allowed_email::allowed_by.eq(by));
                        let raised = made.on_conflict(key).do_update().set(given);
                        // Said in full, since a query of a table has a `filter` of this name too.
                        diesel::query_dsl::methods::FilterDsl::filter(raised, allowed_email::role.ne(role))
                            .execute(c)
                            .await?
                    } else {
                        made.on_conflict(key).do_nothing().execute(c).await?
                    };
                    // An email that was on the list as this already is not allowed a second time.
                    if changed > 0 {
                        entries.push(("allowed.added", None, email));
                    }
                    AllowedAs::Allowed
                }
            });
        }
        // Something was logged, and the instances' tails are told of it as they are of a post.
        if done.contains(&AllowedAs::MadeAdmin) {
            diesel::sql_query("SELECT pg_notify('sb_event', $1)")
                .bind::<st::Text, _>(org.to_string())
                .execute(c)
                .await?;
        }
        for (action, id, email) in entries {
            // A person is named by their handle, which the entry looks up; an email that is nobody's yet, by itself.
            let (kind, name, detail) = match id {
                Some(_) => ("person", "", json!({"role": "admin", "by": "allowed"})),
                None => ("email", email, json!({"role": role})),
            };
            record(c, Entry { org: Some(org), action, target: Some((kind, id, name)), detail }).await?;
        }
        Ok(Some(done))
    })
    .await
}

/// The emails an org allows that no one has joined with yet, by email.
pub async fn allowed(pool: &Pool, org: Uuid) -> Result<Vec<Allowed>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    allowed_email::table
        .filter(allowed_email::organization_id.eq(org))
        .order(allowed_email::email)
        .select(Allowed::as_select())
        .load(&mut c)
        .await
}

/// Take these emails off an org's list. Gives those that were on it.
pub async fn disallow(pool: &Pool, org: Uuid, emails: &[String]) -> Result<Vec<String>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let gone: Vec<String> = diesel::delete(
            allowed_email::table
                .filter(allowed_email::organization_id.eq(org))
                .filter(allowed_email::email.eq_any(emails)),
        )
        .returning(allowed_email::email)
        .get_results(c)
        .await?;
        for email in &gone {
            let target = Some(("email", None, email.as_str()));
            record(c, Entry { org: Some(org), action: "allowed.removed", target, detail: json!({}) }).await?;
        }
        Ok(gone)
    })
    .await
}

/// An org as whoever runs the server says which: by its id, or by its slug. What reads as an id is one, and never a slug,
/// so an org that was given another's id for its slug is not taken for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Said<'a> {
    Id(Uuid),
    Slug(&'a str),
}

impl<'a> Said<'a> {
    pub fn of(said: &'a str) -> Self {
        Uuid::parse_str(said).map_or(Self::Slug(said), Self::Id)
    }

    pub fn is(self, id: Uuid, slug: &str) -> bool {
        match self {
            Self::Id(said) => said == id,
            Self::Slug(said) => said == slug,
        }
    }

    fn id(self) -> Option<Uuid> {
        if let Self::Id(id) = self { Some(id) } else { None }
    }

    fn slug(self) -> Option<&'a str> {
        if let Self::Slug(slug) = self { Some(slug) } else { None }
    }
}

/// The org that is meant, if there is one.
pub async fn org_said(pool: &Pool, said: Said<'_>) -> Result<Option<(Uuid, String, String)>, diesel::result::Error> {
    match said {
        Said::Slug(slug) => org_named(pool, slug).await,
        Said::Id(id) => Ok(org_info(pool, id).await.optional()?.map(|(slug, name)| (id, slug, name))),
    }
}

/// The org with this slug, if there is one.
pub async fn org_named(pool: &Pool, slug: &str) -> Result<Option<(Uuid, String, String)>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    organization::table
        .filter(organization::slug.eq(slug))
        .select((organization::id, organization::slug, organization::name))
        .first(&mut c)
        .await
        .optional()
}

/// How signing in to an org as an email went.
pub enum SignedIn {
    /// They are in: someone who already was, someone an invite brought back, or someone an invite just made.
    In(Box<Actor>),
    /// An invite is open for them and they are new, so they need a handle to be known by.
    NeedsHandle,
    /// No one in the org has the email and no invite is open for it.
    NotInvited,
    /// They were removed, or someone who was had the email, and nothing is open to let them in.
    Removed,
    /// Someone in the org has the email, as another account at the issuer, and nothing lets this one in as a person
    /// of its own.
    OtherAccount,
    /// The org's time is up: see `set_limits`.
    Ended,
}

/// Why a change that takes several steps stopped: the database refused, or there was nothing to do and this is the
/// answer. Either way the transaction is undone, so the seq it took is not used up.
enum Stop<T> {
    Db(diesel::result::Error),
    With(T),
}

impl<T> From<diesel::result::Error> for Stop<T> {
    fn from(e: diesel::result::Error) -> Self {
        Stop::Db(e)
    }
}

/// What someone signing in has proved: an email, and either the account an issuer says they are or the invite
/// whose code they had.
#[derive(Clone, Copy)]
pub struct Proven<'a> {
    pub email: &'a str,
    pub subject: Option<&'a str>,
    /// When the issuer made the ID token, if there was one.
    pub at: Option<DateTime<Utc>>,
    pub by_invite: Option<Uuid>,
}

#[derive(QueryableByName)]
struct Followed {
    #[diesel(sql_type = st::Uuid)]
    organization_id: Uuid,
    #[diesel(sql_type = st::Uuid)]
    id: Uuid,
    #[diesel(sql_type = st::Text)]
    handle: String,
    #[diesel(sql_type = st::Nullable<st::Text>)]
    was: Option<String>,
}

/// The email kept for whoever is this account becomes the one the issuer gives now, in `org` or in every org, so
/// that a reset later waits for the address they have and not one they had. Not where someone else in the org has
/// the email, not an address that could not be kept, and not by an ID token older than the newest already shown
/// for the account: an old one moves nothing back. One account's are moved one at a time. Gives who was changed,
/// for `followed` to write down as the last thing the transaction does.
async fn follow_email(
    c: &mut AsyncPgConnection,
    org: Option<Uuid>,
    subject: &str,
    email: &str,
    at: DateTime<Utc>,
) -> Result<Vec<Followed>, diesel::result::Error> {
    diesel::sql_query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind::<st::Text, _>(subject)
        .execute(c)
        .await?;
    let mut moved: Vec<Followed> = diesel::sql_query(
        "UPDATE actor a SET email = $2 \
         FROM (SELECT id, email AS was FROM actor \
               WHERE subject = $1 AND kind = 'person' AND removed_at IS NULL AND email IS DISTINCT FROM $2 \
               AND ($4::uuid IS NULL OR organization_id = $4) ORDER BY id FOR NO KEY UPDATE) o \
         WHERE a.id = o.id \
         AND NOT EXISTS (SELECT 1 FROM actor b WHERE b.organization_id = a.organization_id AND b.email = $2) \
         AND NOT EXISTS (SELECT 1 FROM proof p WHERE p.subject = $1 AND p.at > $3) \
         AND $2 = lower($2) AND $2 ~ '^[^@[:space:]]+@[^@[:space:]]+$' AND char_length($2) <= 254 \
         RETURNING a.organization_id, a.id, a.handle, o.was",
    )
    .bind::<st::Text, _>(subject)
    .bind::<st::Text, _>(email)
    .bind::<st::Timestamptz, _>(at)
    .bind::<st::Nullable<st::Uuid>, _>(org)
    .load(c)
    .await?;
    // Each org's place in its log is taken in one order, so two accounts changed in the same orgs do not wait on
    // each other.
    moved.sort_by_key(|m| m.organization_id);
    Ok(moved)
}

/// Write down what `follow_email` changed: the ID token that moved an email is the newest shown for the account
/// from here, so an older one moves nothing back; every instance is told; and it is in each org's log. Call it
/// after anything else the transaction writes.
async fn followed(
    c: &mut AsyncPgConnection,
    moved: &[Followed],
    subject: &str,
    email: &str,
    at: DateTime<Utc>,
) -> Result<(), diesel::result::Error> {
    if moved.is_empty() {
        return Ok(());
    }
    prove_in(c, subject, at).await?;
    for m in moved {
        diesel::sql_query("SELECT pg_notify('sb_directory', $1)")
            .bind::<st::Text, _>(m.organization_id.to_string())
            .execute(c)
            .await?;
        let target = Some(("person", Some(m.id), m.handle.as_str()));
        let detail = json!({"from": m.was, "to": email, "by": "issuer"});
        record(c, Entry { org: Some(m.organization_id), action: "person.email_changed", target, detail }).await?;
    }
    Ok(())
}

/// What showing a fresh ID token does for whoever it names, in every org: someone here by the email who is no
/// account yet becomes this one, the email kept for the account follows the issuer, and the time it vouched is
/// kept. Gives the newest time kept, or None if nobody here is that account, and the orgs where an email changed.
pub async fn shown(
    pool: &Pool,
    subject: &str,
    email: &str,
    at: DateTime<Utc>,
) -> Result<(Option<DateTime<Utc>>, Vec<Uuid>), diesel::result::Error> {
    bind_by_email(pool, subject, email).await?;
    let mut c = pool.get().await.map_err(pool_error)?;
    let done = c
        .transaction(async |c| {
            let moved = follow_email(c, None, subject, email, at).await?;
            let kept = prove_in(c, subject, at).await?;
            followed(c, &moved, subject, email, at).await?;
            Ok((kept, moved.iter().map(|m| m.organization_id).collect()))
        })
        .await;
    match done {
        // Someone else took the email in one of the orgs at the same moment: it is theirs, and nothing follows.
        Err(diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::UniqueViolation, _)) => {
            Ok((prove_in(&mut c, subject, at).await?, Vec::new()))
        }
        done => done,
    }
}

/// Sign an email in to an org. Whoever calls has already proved the email is theirs: by an ID token, in which case
/// the email's open invite is used if it has one, or by an invite's code, in which case `by_invite` is that invite.
///
/// Someone already in the org is signed in as they are. Someone new, or removed, needs an open invite: it makes
/// them, with `handle` and `name`, or brings them back, with the role the invite gives. An invite is used once.
///
/// An email the org allows (`allow`) is as good as an invite to it, where an ID token proves it. And `everyone` is
/// the slug of the org that whoever has such a token may join as a member, though not come back to once removed.
///
/// `subject` is who the issuer says they are, where an ID token proved the email. Someone in the org as that account
/// is who signs in, whatever email the token has, and only they are: a person is never made another account.
/// Someone with the email who is no account yet becomes this one. The same email under another account is a
/// different person: with an invite they are made as someone new and the email passes to them, and they get nothing
/// of whoever had it before. Someone removed comes back only as the account they were.
pub async fn sign_in(
    pool: &Pool,
    org: Uuid,
    proven: Proven<'_>,
    everyone: Option<Said<'_>>,
    handle: Option<&str>,
    name: Option<&str>,
) -> Result<SignedIn, diesel::result::Error> {
    let Proven { email, subject, at, by_invite } = proven;
    let mut c = pool.get().await.map_err(pool_error)?;
    let done = c
        .transaction(async |c| {
            // The org's row is locked first, as a post locks it, and so two sign-ins with one invite take turns.
            let seq = next_seq(c, org).await?;
            if has_ended(c, org).await? {
                return Err(Stop::With(SignedIn::Ended));
            }
            let here = actor::table.filter(actor::organization_id.eq(org));
            let as_account: Option<Actor> = match subject {
                Some(s) => here.filter(actor::subject.eq(s)).select(Actor::as_select()).first(c).await.optional()?,
                None => None,
            };
            let has_email: Option<Actor> = match as_account {
                Some(_) => None,
                None => here.filter(actor::email.eq(email)).select(Actor::as_select()).first(c).await.optional()?,
            };
            // Whoever is that account is them. Failing that, whoever has the email and is no account yet becomes
            // it; with no account to go by (an invite's code) whoever has the email is them. Anyone else with the
            // email, another account or someone removed, is `past`: a different person, whose email this now is.
            let (known, past) = match (as_account, has_email) {
                (Some(a), _) => (Some(a), None),
                (None, Some(h)) if subject.is_none() || (h.subject.is_none() && h.removed_at.is_none()) => {
                    (Some(h), None)
                }
                (None, h) => (None, h),
            };
            let mut open = invite::table
                .filter(invite::organization_id.eq(org))
                .filter(invite::email.eq(email))
                .filter(invite::accepted_at.is_null())
                .filter(invite::revoked_at.is_null())
                .filter(invite::expires_at.gt(diesel::dsl::now))
                .select(Invite::as_select())
                .into_boxed();
            if let Some(id) = by_invite {
                open = open.filter(invite::id.eq(id));
            }
            let invited: Option<Invite> = open.first(c).await.optional()?;
            let allowed: Option<String> = match by_invite {
                Some(_) => None,
                None => allowed_email::table
                    .filter(allowed_email::organization_id.eq(org))
                    .filter(allowed_email::email.eq(email))
                    .select(allowed_email::role)
                    .first(c)
                    .await
                    .optional()?,
            };
            let made_admin = allowed.as_deref() == Some("admin");
            // Either lets them in, and both are used up by it. Of the two roles, the one that may do more.
            let role = match (&invited, allowed) {
                (Some(i), Some(allowed)) if i.role == "admin" || allowed == "admin" => Some("admin".to_owned()),
                (Some(i), _) => Some(i.role.clone()),
                (None, allowed) => allowed,
            };
            let accept = async |c: &mut AsyncPgConnection, who: Uuid| {
                if let Some(i) = &invited {
                    diesel::update(invite::table.find(i.id))
                        .set((invite::accepted_at.eq(diesel::dsl::now), invite::accepted_by.eq(who)))
                        .execute(c)
                        .await?;
                }
                diesel::delete(
                    allowed_email::table
                        .filter(allowed_email::organization_id.eq(org))
                        .filter(allowed_email::email.eq(email)),
                )
                .execute(c)
                .await
            };
            let place_held = role.is_some();
            // Someone new may join the org that is everyone's. Someone removed from it may not.
            let role = match (&known, role) {
                (None, None) if by_invite.is_none() && everyone.is_some() && past.is_none() => organization::table
                    .find(org)
                    .select(organization::slug)
                    .first::<String>(c)
                    .await
                    .optional()?
                    .filter(|slug| everyone.is_some_and(|e| e.is(org, slug)))
                    .map(|_| "member".to_owned()),
                (_, role) => role,
            };
            // Who they are at the issuer is written the first time it says, and never changed after. Gives whether
            // it was written.
            let account = async |c: &mut AsyncPgConnection, a: &Actor| {
                let Some(s) = subject.filter(|_| a.subject.is_none()) else { return Ok(false) };
                diesel::update(actor::table.find(a.id)).set(actor::subject.eq(s)).execute(c).await?;
                Ok::<_, diesel::result::Error>(true)
            };
            match (known, role) {
                // By a code, the code must be good even for someone who is already in.
                (Some(_), None) if by_invite.is_some() => Err(Stop::With(SignedIn::NotInvited)),
                (Some(mut a), role) if a.removed_at.is_none() => {
                    let bound = account(c, &a).await?;
                    if bound {
                        a.subject = subject.map(str::to_owned);
                    }
                    // Found by their account, their email is the one the issuer gives now.
                    let follow = async |c: &mut AsyncPgConnection| match (subject, at) {
                        (Some(s), Some(at)) if !bound => follow_email(c, Some(org), s, email, at).await,
                        _ => Ok(Vec::new()),
                    };
                    // Written last, as whatever takes the org's place in its log is.
                    let wrote = async |c: &mut AsyncPgConnection, moved: &[Followed]| match (subject, at) {
                        (Some(s), Some(at)) => followed(c, moved, s, email, at).await,
                        _ => Ok(()),
                    };
                    if role.is_none() && !bound {
                        let moved = follow(c).await?;
                        if moved.is_empty() {
                            return Err(Stop::With(SignedIn::In(Box::new(a))));
                        }
                        diesel::update(organization::table.find(org))
                            .set(organization::last_seq.eq(organization::last_seq - 1))
                            .execute(c)
                            .await?;
                        wrote(c, &moved).await?;
                        a.email = Some(email.to_owned());
                        return Ok(a);
                    }
                    accept(c, a.id).await?;
                    let moved = follow(c).await?;
                    if !moved.is_empty() {
                        a.email = Some(email.to_owned());
                    }
                    // Allowed as an admin before the email was theirs, they are made one now that it is.
                    if made_admin && !a.is_admin() {
                        let now: Actor = diesel::update(actor::table.find(a.id))
                            .set(actor::role.eq("admin"))
                            .returning(Actor::as_returning())
                            .get_result(c)
                            .await?;
                        logged(c, seq, now.id, &now).await?;
                        wrote(c, &moved).await?;
                        let target = Some(("person", Some(now.id), now.handle.as_str()));
                        let detail = json!({"role": "admin", "by": "allowed"});
                        record(c, Entry { org: Some(org), action: "person.role_changed", target, detail }).await?;
                        return Ok(now);
                    }
                    // Nothing about them changed, so nothing is logged, and the seq is given back.
                    diesel::update(organization::table.find(org))
                        .set(organization::last_seq.eq(organization::last_seq - 1))
                        .execute(c)
                        .await?;
                    wrote(c, &moved).await?;
                    Ok(a)
                }
                (Some(_), None) => Err(Stop::With(SignedIn::Removed)),
                (Some(a), Some(role)) => {
                    room(c, org, Some(email), place_held).await?;
                    let back: Actor = diesel::update(actor::table.find(a.id))
                        .set((
                            actor::removed_at.eq(None::<DateTime<Utc>>),
                            actor::role.eq(role),
                            // By a code there is no account to go by, and they stay the one they were.
                            actor::subject.eq(subject.or(a.subject.as_deref())),
                        ))
                        .returning(Actor::as_returning())
                        .get_result(c)
                        .await?;
                    accept(c, back.id).await?;
                    let mut back = back;
                    let moved = match (subject, at) {
                        (Some(s), Some(at)) => follow_email(c, Some(org), s, email, at).await?,
                        _ => Vec::new(),
                    };
                    if !moved.is_empty() {
                        back.email = Some(email.to_owned());
                    }
                    logged(c, seq, back.id, &back).await?;
                    if let (Some(s), Some(at)) = (subject, at) {
                        followed(c, &moved, s, email, at).await?;
                    }
                    let target = Some(("person", Some(back.id), back.handle.as_str()));
                    let detail = json!({"role": back.role, "invite": invited.as_ref().map(|i| i.id)});
                    record(c, Entry { org: Some(org), action: "person.came_back", target, detail }).await?;
                    Ok(back)
                }
                // The email is someone else's here, and nothing lets this account in as a person of its own.
                (None, None) => Err(Stop::With(match &past {
                    Some(p) if p.removed_at.is_none() => SignedIn::OtherAccount,
                    Some(_) => SignedIn::Removed,
                    None => SignedIn::NotInvited,
                })),
                (None, Some(role)) => {
                    room(c, org, Some(email), place_held).await?;
                    let Some(handle) = handle else { return Err(Stop::With(SignedIn::NeedsHandle)) };
                    // The issuer says the email is this account's now, so it goes from whoever had it. They keep
                    // everything else that was theirs, and none of it passes to the newcomer.
                    if let Some(p) = &past {
                        diesel::update(actor::table.find(p.id)).set(actor::email.eq(None::<String>)).execute(c).await?;
                    }
                    let made: Actor = diesel::insert_into(actor::table)
                        .values((
                            actor::id.eq(Uuid::now_v7()),
                            actor::organization_id.eq(org),
                            actor::kind.eq("person"),
                            actor::handle.eq(handle),
                            actor::name.eq(name.unwrap_or(handle)),
                            actor::email.eq(email),
                            actor::subject.eq(subject),
                            actor::role.eq(role),
                        ))
                        .returning(Actor::as_returning())
                        .get_result(c)
                        .await?;
                    accept(c, made.id).await?;
                    logged(c, seq, made.id, &made).await?;
                    // Written after the invite is used, as whatever holds the log's row is: see `audit::record`.
                    if let Some(p) = &past {
                        let target = Some(("person", Some(p.id), p.handle.as_str()));
                        let detail = json!({"from": email, "to": null, "by": "another_account"});
                        record(c, Entry { org: Some(org), action: "person.email_changed", target, detail }).await?;
                    }
                    let target = Some(("person", Some(made.id), made.handle.as_str()));
                    let detail = json!({"role": made.role, "invite": invited.as_ref().map(|i| i.id)});
                    record(c, Entry { org: Some(org), action: "person.joined", target, detail }).await?;
                    Ok(made)
                }
            }
        })
        .await;
    match done {
        Ok(a) => Ok(SignedIn::In(Box::new(a))),
        Err(Stop::With(answer)) => Ok(answer),
        Err(Stop::Db(e)) => Err(e),
    }
}

/// What can change about a person: an org's admin removes them or gives them a role, and they delete their own account.
pub enum PersonChange<'a> {
    Remove,
    Role(&'a str),
    /// The person's own doing. They are removed as an admin would remove them, and what says who they are outside
    /// the org goes too: their email, and the invites that were sent to it. What they said stays, under their name.
    Delete,
}

/// How changing a person went.
pub enum PersonChanged {
    /// Changed and logged. With the tokens that were revoked, if they were removed.
    Done(Actor, Vec<Uuid>),
    /// They already had that role. Nothing was logged.
    Same(Actor),
    /// No person of the org who has not been removed has that id.
    NoSuchPerson,
    /// They are the org's only admin, and an org with people in it always has one.
    LastAdmin,
}

/// Remove a person, delete their account or change their role, as `by`, and log it. Removing or deleting revokes
/// every token they hold, and tells every instance, so they are signed out everywhere at once.
pub async fn change_person(
    pool: &Pool,
    org: Uuid,
    by: Uuid,
    id: Uuid,
    change: PersonChange<'_>,
) -> Result<PersonChanged, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let done = c
        .transaction(async |c| {
            // The org's row is locked from here, so two admins demoting each other take turns and one is refused.
            let seq = next_seq(c, org).await?;
            let people = actor::table
                .filter(actor::organization_id.eq(org))
                .filter(actor::kind.eq("person"))
                .filter(actor::removed_at.is_null());
            let Some(them) =
                people.filter(actor::id.eq(id)).select(Actor::as_select()).first::<Actor>(c).await.optional()?
            else {
                return Err(Stop::With(PersonChanged::NoSuchPerson));
            };
            let stays_admin = matches!(change, PersonChange::Role("admin"));
            if matches!(change, PersonChange::Role(role) if them.role.as_deref() == Some(role)) {
                return Err(Stop::With(PersonChanged::Same(them)));
            }
            // The last person of all may delete their account: nobody is left for an admin to be the admin of.
            let alone = matches!(change, PersonChange::Delete)
                && people.filter(actor::id.ne(id)).count().get_result::<i64>(c).await? == 0;
            if them.is_admin() && !stays_admin {
                let others: i64 =
                    people.filter(actor::role.eq("admin")).filter(actor::id.ne(id)).count().get_result(c).await?;
                if others == 0 && !alone {
                    return Err(Stop::With(PersonChanged::LastAdmin));
                }
            }
            // What went with them, for the audit log: their runners, and the codes they had waiting.
            let mut runners_gone: Vec<(Uuid, String)> = Vec::new();
            let mut withdrawn = 0;
            let (changed, revoked): (Actor, Vec<Uuid>) = match change {
                PersonChange::Role(role) => (
                    diesel::update(actor::table.find(id))
                        .set(actor::role.eq(role))
                        .returning(Actor::as_returning())
                        .get_result(c)
                        .await?,
                    Vec::new(),
                ),
                PersonChange::Remove | PersonChange::Delete => {
                    // Who they were at the issuer is kept when an admin removes them: only that account is brought
                    // back as them. Someone who deletes their own account is forgotten, account and all.
                    let forgotten = matches!(change, PersonChange::Delete).then_some(None::<String>);
                    let mut gone: Actor = diesel::update(actor::table.find(id))
                        .set((actor::removed_at.eq(diesel::dsl::now), forgotten.map(|none| actor::subject.eq(none))))
                        .returning(Actor::as_returning())
                        .get_result(c)
                        .await?;
                    if let Some(account) = &them.subject {
                        forget_proof(c, account).await?;
                    }
                    if matches!(change, PersonChange::Delete) {
                        // Their email goes from every invite too: the one they came in by, whatever email it was
                        // to, and any to the email they have now.
                        let theirs = invite::table.filter(invite::organization_id.eq(org));
                        diesel::delete(theirs.filter(invite::accepted_by.eq(id))).execute(c).await?;
                        if let Some(email) = gone.email.take() {
                            diesel::update(actor::table.find(id))
                                .set(actor::email.eq(None::<String>))
                                .execute(c)
                                .await?;
                            diesel::delete(theirs.filter(invite::email.eq(email))).execute(c).await?;
                        }
                        // With nobody left, an invite still open would bring someone into an org with no admin.
                        if alone {
                            diesel::update(
                                theirs.filter(invite::accepted_at.is_null()).filter(invite::revoked_at.is_null()),
                            )
                            .set(invite::revoked_at.eq(diesel::dsl::now))
                            .execute(c)
                            .await?;
                        }
                    }
                    // Nor may an email that was allowed while they were in bring them back.
                    if let Some(email) = &them.email {
                        diesel::delete(
                            allowed_email::table
                                .filter(allowed_email::organization_id.eq(org))
                                .filter(allowed_email::email.eq(email)),
                        )
                        .execute(c)
                        .await?;
                    }
                    if alone {
                        diesel::delete(allowed_email::table.filter(allowed_email::organization_id.eq(org)))
                            .execute(c)
                            .await?;
                    }
                    let theirs = token::table
                        .filter(token::organization_id.eq(org))
                        .filter(token::person_id.eq(id))
                        .filter(token::revoked_at.is_null());
                    let revoked: Vec<Uuid> = diesel::update(theirs)
                        .set(token::revoked_at.eq(diesel::dsl::now))
                        .returning(token::id)
                        .get_results(c)
                        .await?;
                    let mut revoked = revoked;
                    for t in &revoked {
                        diesel::sql_query("SELECT pg_notify('sb_token', $1)")
                            .bind::<st::Text, _>(t.to_string())
                            .execute(c)
                            .await?;
                    }
                    // Their runners go with them: a machine of someone who left runs nothing for the org.
                    let theirs = runner::table
                        .filter(runner::organization_id.eq(org))
                        .filter(runner::owner_id.eq(id))
                        .filter(runner::deleted_at.is_null());
                    runners_gone = diesel::update(theirs)
                        .set((runner::deleted_at.eq(diesel::dsl::now), runner::stream.eq(None::<Uuid>)))
                        .returning((runner::id, runner::name))
                        .get_results(c)
                        .await?;
                    for (r, _) in &runners_gone {
                        revoked.extend(revoke_tokens_of(c, org, Who::Runner(*r)).await?);
                        announce_runner(c, *r).await?;
                    }
                    // And the machines they were adding: a code of theirs is not there to work if they come back.
                    let adding = enrolment::table
                        .filter(enrolment::organization_id.eq(org))
                        .filter(enrolment::owner_id.eq(id))
                        .filter(enrolment::used_at.is_null());
                    withdrawn = diesel::delete(adding).execute(c).await?;
                    (gone, revoked)
                }
            };
            logged(c, seq, by, &changed).await?;
            let went = json!({
                "tokens_revoked": revoked.len(),
                "runners_removed": runners_gone.len(),
                "enrolments_withdrawn": withdrawn,
            });
            let (action, detail) = match change {
                PersonChange::Role(role) => ("person.role_changed", json!({"from": them.role, "to": role})),
                PersonChange::Remove => ("person.removed", went),
                PersonChange::Delete => ("person.deleted_account", went),
            };
            let target = Some(("person", Some(id), them.handle.as_str()));
            record(c, Entry { org: Some(org), action, target, detail }).await?;
            // Each runner that went with them is written as removed, so whoever follows runners sees it go.
            for (r, name) in &runners_gone {
                let target = Some(("runner", Some(*r), name.as_str()));
                let detail = json!({"with_owner": id});
                record(c, Entry { org: Some(org), action: "runner.removed", target, detail }).await?;
            }
            Ok((changed, revoked))
        })
        .await;
    match done {
        Ok((a, revoked)) => Ok(PersonChanged::Done(a, revoked)),
        Err(Stop::With(answer)) => Ok(answer),
        Err(Stop::Db(e)) => Err(e),
    }
}

/// Give a person an email, or take it away. Nothing is logged: an email is not part of what the directory shows.
/// None if no person of the org has that id.
///
/// `subject` is the account at the issuer that proved the email. Someone who is no account yet is that one from
/// here. Someone who is one stays it while they have an email, and an email proved by another account is not theirs
/// to take: `OtherAccount`. With their email taken away they are no account either.
pub async fn set_email(
    pool: &Pool,
    org: Uuid,
    id: Uuid,
    email: Option<&str>,
    subject: Option<&str>,
) -> Result<EmailSet, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let done = c
        .transaction(async |c| {
            let them = actor::table
                .filter(actor::organization_id.eq(org))
                .filter(actor::id.eq(id))
                .filter(actor::kind.eq("person"))
                // Someone removed stays removed: an email given to them afterwards would let an invite bring them back.
                .filter(actor::removed_at.is_null());
            let before: Option<(Option<String>, Option<String>)> =
                them.select((actor::email, actor::subject)).for_no_key_update().first(c).await.optional()?;
            // The account they are is never changed for another: only someone who is none yet is made one. With
            // the email taken away they are no account either, which locks them out and lets no one in.
            let subject = match &before {
                Some((_, Some(account))) if subject.is_some_and(|s| s != account) => {
                    return Err(Stop::With(EmailSet::OtherAccount));
                }
                Some((_, Some(account))) if email.is_some() => Some(account.clone()),
                _ => subject.map(str::to_owned),
            };
            let subject = subject.as_deref();
            let changed: Option<Actor> = diesel::update(them)
                .set((actor::email.eq(email), actor::subject.eq(subject)))
                .returning(Actor::as_returning())
                .get_result(c)
                .await
                .optional()?;
            let dropped = matches!(&before, Some((_, Some(_)))) && subject.is_none();
            if let Some((_, Some(account))) = &before
                && dropped
            {
                forget_proof(c, account).await?;
                // The tokens they hold answer for no account now, so no instance goes on taking one it kept as good.
                diesel::sql_query("SELECT pg_notify('sb_token', $1)")
                    .bind::<st::Text, _>(Uuid::nil().to_string())
                    .execute(c)
                    .await?;
            }
            // Every instance keeps the directory, emails and all, so each must read it again.
            diesel::sql_query("SELECT pg_notify('sb_directory', $1)")
                .bind::<st::Text, _>(org.to_string())
                .execute(c)
                .await?;
            // Given the email they had, nothing changed, and nothing is written.
            if let (Some(a), Some((was, _))) = (&changed, before)
                && was.as_deref() != email
            {
                let target = Some(("person", Some(id), a.handle.as_str()));
                let detail = json!({"from": was, "to": email});
                record(c, Entry { org: Some(org), action: "person.email_changed", target, detail }).await?;
            }
            Ok(EmailSet::Done(changed.map(Box::new), dropped))
        })
        .await;
    match done {
        Ok(set) | Err(Stop::With(set)) => Ok(set),
        Err(Stop::Db(e)) => Err(e),
    }
}

/// Forget which account at the issuer a person is, so that whoever next proves their email is them: for when their
/// account there was made again, or the org moved to another issuer. It is the one way a person becomes another
/// account, and an admin does it for one person at a time. What the old account held stops working: their tokens,
/// their runners', and the codes they had for adding a machine. Someone with no email is not reset: nobody could
/// prove to be them after.
pub async fn reset_account(pool: &Pool, org: Uuid, id: Uuid) -> Result<Reset, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let them = actor::table
            .filter(actor::organization_id.eq(org))
            .filter(actor::id.eq(id))
            .filter(actor::kind.eq("person"))
            .filter(actor::removed_at.is_null());
        let Some(was): Option<Actor> = them.select(Actor::as_select()).for_no_key_update().first(c).await.optional()?
        else {
            return Ok(Reset::NoOne);
        };
        if was.email.is_none() {
            return Ok(Reset::NoEmail);
        }
        let now: Actor = diesel::update(actor::table.find(id))
            .set(actor::subject.eq(None::<String>))
            .returning(Actor::as_returning())
            .get_result(c)
            .await?;
        if let Some(account) = &was.subject {
            forget_proof(c, account).await?;
        }
        let mut revoked = revoke_tokens_of(c, org, Who::Person(id)).await?;
        // Their runners' rows are held as `revoke_all_tokens` holds them, so a token a runner makes itself beside
        // this is either made before, and revoked here, or asked for after, with a token that no longer works.
        let runners: Vec<Uuid> = runner::table
            .filter(runner::organization_id.eq(org))
            .filter(runner::owner_id.eq(id))
            .select(runner::id)
            .order(runner::id)
            .for_no_key_update()
            .load(c)
            .await?;
        for r in runners {
            revoked.extend(revoke_tokens_of(c, org, Who::Runner(r)).await?);
        }
        // A code for adding a machine is as good as a token of theirs until it is used.
        let waiting = enrolment::table
            .filter(enrolment::organization_id.eq(org))
            .filter(enrolment::owner_id.eq(id))
            .filter(enrolment::used_at.is_null());
        let withdrawn = diesel::delete(waiting).execute(c).await?;
        let target = Some(("person", Some(id), now.handle.as_str()));
        let detail = json!({
            "had_account": was.subject.is_some(),
            "tokens_revoked": revoked.len(),
            "enrolments_withdrawn": withdrawn,
        });
        record(c, Entry { org: Some(org), action: "person.account_reset", target, detail }).await?;
        Ok(Reset::Done(Box::new(now), revoked))
    })
    .await
}

/// What came of resetting someone's account.
pub enum Reset {
    /// The person now, and the tokens revoked.
    Done(Box<Actor>, Vec<Uuid>),
    /// They have no email, so nobody could prove to be them.
    NoEmail,
    /// No person of the org has that id.
    NoOne,
}

/// The token just given to someone who signed in as `subject` holds only if they are still that account. An
/// admin's reset between the sign-in and the token would otherwise leave the old account one that works: the
/// person's row is held here as the reset holds it, so the token is either revoked by the reset or revoked here.
/// False if it was revoked.
pub async fn keep_if_account(
    pool: &Pool,
    org: Uuid,
    person: Uuid,
    subject: &str,
    given: Uuid,
) -> Result<bool, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let theirs: Option<Option<String>> = actor::table
            .filter(actor::organization_id.eq(org))
            .filter(actor::id.eq(person))
            .select(actor::subject)
            .for_no_key_update()
            .first(c)
            .await
            .optional()?;
        if theirs.flatten().as_deref() == Some(subject) {
            return Ok(true);
        }
        let live = token::table.find(given).filter(token::revoked_at.is_null());
        let revoked: Option<Token> = diesel::update(live)
            .set(token::revoked_at.eq(diesel::dsl::now))
            .returning(Token::as_returning())
            .get_result(c)
            .await
            .optional()?;
        diesel::sql_query("SELECT pg_notify('sb_token', $1)").bind::<st::Text, _>(given.to_string()).execute(c).await?;
        // The reset had revoked it already, and counted it, unless it was stored after.
        if let Some(t) = revoked {
            let name = token_name(&t);
            let target = Some(("token", Some(given), name.as_str()));
            let detail = json!({"for": token_for(&t), "by": "account_reset"});
            record(c, Entry { org: Some(org), action: "token.revoked", target, detail }).await?;
        }
        Ok(false)
    })
    .await
}

/// What came of saying what someone's email is.
pub enum EmailSet {
    /// It is theirs now, or None if no person of the org has that id. True if they were an account at the issuer
    /// and with the email taken away are none now.
    Done(Option<Box<Actor>>, bool),
    /// They are one account at the issuer and another proved the email, so it is not theirs.
    OtherAccount,
}

/// What to change about an agent; whichever are given. For the harness and the model, an empty text clears it.
#[derive(Default)]
pub struct AgentChange<'a> {
    pub handle: Option<&'a str>,
    pub name: Option<&'a str>,
    pub instructions: Option<&'a str>,
    pub harness: Option<&'a str>,
    pub model: Option<&'a str>,
    /// The runner to move it to. The caller has checked that the owner may put agents on it.
    pub runner: Option<Uuid>,
}

/// Change an agent, and log it. Only its owner's own agent is found; None means nothing was changed or logged.
pub async fn update_agent(
    pool: &Pool,
    org: Uuid,
    id: Uuid,
    owner: Uuid,
    ch: AgentChange<'_>,
) -> Result<Option<Actor>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let clear = |v: &'_ str| (!v.is_empty()).then(|| v.to_owned());
    let done = c
        .transaction(async |c| {
            let seq = next_seq(c, org).await?;
            let mine = actor::table
                .filter(actor::organization_id.eq(org))
                .filter(actor::id.eq(id))
                .filter(actor::kind.eq("agent"))
                .filter(actor::owner_id.eq(owner));
            let was: Actor = mine.select(Actor::as_select()).for_no_key_update().first(c).await?;
            let changed: Actor = diesel::update(mine)
                .set((
                    ch.handle.map(|h| actor::handle.eq(h)),
                    ch.name.map(|n| actor::name.eq(n)),
                    ch.instructions.map(|i| actor::instructions.eq(i)),
                    ch.harness.map(|h| actor::harness.eq(clear(h))),
                    ch.model.map(|m| actor::model.eq(clear(m))),
                    ch.runner.map(|r| actor::runner_id.eq(r)),
                ))
                .returning(Actor::as_returning())
                .get_result(c)
                .await?;
            logged(c, seq, owner, &changed).await?;
            // Which things are different now, and where it runs. What it is told to do is not for this log.
            let what: Vec<&str> = [
                (was.handle != changed.handle).then_some("handle"),
                (was.name != changed.name).then_some("name"),
                (was.instructions != changed.instructions).then_some("instructions"),
                (was.harness != changed.harness).then_some("harness"),
                (was.model != changed.model).then_some("model"),
                (was.runner_id != changed.runner_id).then_some("runner"),
            ]
            .into_iter()
            .flatten()
            .collect();
            if !what.is_empty() {
                let target = Some(("agent", Some(id), changed.handle.as_str()));
                let detail = json!({"changed": what, "runner": changed.runner_id});
                record(c, Entry { org: Some(org), action: "agent.changed", target, detail }).await?;
            }
            Ok(changed)
        })
        .await;
    // No such agent of this owner: the transaction is undone, so the seq it took is not used up.
    match done {
        Err(diesel::result::Error::NotFound) => Ok(None),
        done => done.map(Some),
    }
}

/// A runner as the listing shows it. `here` is whether it holds a stream open and has answered on it lately.
#[derive(Queryable, Serialize, Clone, Debug)]
pub struct Runner {
    #[serde(skip)]
    pub organization_id: Uuid,
    pub id: Uuid,
    pub name: String,
    /// The person whose runner it is. None for one the server's admin made for the org as a whole.
    #[serde(rename = "owner")]
    pub owner_id: Option<Uuid>,
    pub last_seen_at: Option<DateTime<Utc>>,
    /// When it was removed for good.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<DateTime<Utc>>,
    /// Whether anyone in the org may ask the agents it hosts. False keeps that to its owner. It is never true for a
    /// runner with no owner, which everyone may ask whatever this says.
    pub open_to_org: bool,
    /// Whether the runner said, when it last opened its stream, that while it is open to the org it starts a harness
    /// on an API key alone. An open runner that has not said so still takes asks from its owner alone.
    pub keys_only: bool,
    /// What an API key for it is sealed to (`harbor_sdk::sealed`), if it said so when it last opened its stream.
    pub lock: Option<String>,
    pub here: bool,
}

type RunnerColumns = (
    runner::organization_id,
    runner::id,
    runner::name,
    runner::owner_id,
    runner::last_seen_at,
    runner::deleted_at,
    runner::open_to_org,
    runner::keys_only,
    runner::lock,
    diesel::expression::SqlLiteral<st::Bool>,
);

/// The database's clock decides whether a runner is here, so the server's cannot skew it.
fn runner_columns(silent: std::time::Duration) -> RunnerColumns {
    // The number is this server's own setting, never a caller's.
    let here = diesel::dsl::sql::<st::Bool>(&format!(
        "stream IS NOT NULL AND last_seen_at > now() - make_interval(secs => {})",
        silent.as_secs_f64()
    ));
    (
        runner::organization_id,
        runner::id,
        runner::name,
        runner::owner_id,
        runner::last_seen_at,
        runner::deleted_at,
        runner::open_to_org,
        runner::keys_only,
        runner::lock,
        here,
    )
}

/// How making a runner went.
pub enum RunnerMade {
    Made(Uuid),
    /// The owner already has `cap` runners.
    TooMany,
    /// The owner named is not a person of the org who is still in it.
    NoSuchOwner,
}

/// Make a runner. With an owner and a cap, the owner can have at most that many that are not removed. `open_to_org`
/// is whether anyone in the org may ask its agents, which only a runner with an owner can say.
pub async fn create_runner(
    pool: &Pool,
    org: Uuid,
    name: &str,
    owner: Option<Uuid>,
    open_to_org: bool,
    cap: Option<i64>,
) -> Result<RunnerMade, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    match c.transaction(async |c| make_runner(c, org, name, owner, open_to_org, cap).await).await {
        Ok(id) => Ok(RunnerMade::Made(id)),
        Err(Stop::With(answer)) => Ok(answer),
        Err(Stop::Db(e)) => Err(e),
    }
}

/// `create_runner`, inside a transaction of the caller's.
async fn make_runner(
    c: &mut AsyncPgConnection,
    org: Uuid,
    name: &str,
    owner: Option<Uuid>,
    open_to_org: bool,
    cap: Option<i64>,
) -> Result<Uuid, Stop<RunnerMade>> {
    if let Some(owner) = owner {
        // The owner's row is locked, so two requests from one person are counted one after the other.
        let person = actor::table
            .filter(actor::organization_id.eq(org))
            .filter(actor::id.eq(owner))
            .filter(actor::kind.eq("person"))
            .filter(actor::removed_at.is_null());
        if person.select(actor::id).for_no_key_update().first::<Uuid>(c).await.optional()?.is_none() {
            return Err(Stop::With(RunnerMade::NoSuchOwner));
        }
        let theirs: i64 = runner::table
            .filter(runner::organization_id.eq(org))
            .filter(runner::owner_id.eq(owner))
            .filter(runner::deleted_at.is_null())
            .count()
            .get_result(c)
            .await?;
        if cap.is_some_and(|cap| theirs >= cap) {
            return Err(Stop::With(RunnerMade::TooMany));
        }
    }
    let id = Uuid::now_v7();
    // Not announced: a runner is news to the org once it is here, and it says so itself by connecting.
    diesel::insert_into(runner::table)
        .values((
            runner::id.eq(id),
            runner::organization_id.eq(org),
            runner::name.eq(name),
            runner::owner_id.eq(owner),
            runner::open_to_org.eq(open_to_org),
        ))
        .execute(c)
        .await?;
    let detail = json!({"owner": owner, "open_to_org": open_to_org});
    record(c, Entry { org: Some(org), action: "runner.added", target: Some(("runner", Some(id), name)), detail })
        .await?;
    Ok(id)
}

/// A machine a person is adding, as they see it. Its code is never stored, so it is never shown again.
#[derive(Queryable, Selectable, Serialize, Clone, Debug)]
#[diesel(table_name = enrolment)]
pub struct Enrolment {
    pub id: Uuid,
    #[serde(skip)]
    pub organization_id: Uuid,
    #[serde(rename = "owner")]
    pub owner_id: Uuid,
    pub name: String,
    /// Whether the runner it makes takes asks from anyone in the org, and not from its owner alone.
    pub open_to_org: bool,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_at: Option<DateTime<Utc>>,
    #[serde(rename = "runner", skip_serializing_if = "Option::is_none")]
    pub runner_id: Option<Uuid>,
}

/// What asking for an enrolment came to.
pub enum EnrolmentMade {
    Made(Enrolment),
    /// The owner has as many waiting as they can.
    TooMany,
    /// The token the caller came with was revoked, or expired, before this could be made.
    CallerRevoked,
}

/// Keep a code for adding a machine called `name` as `owner`, who came with the token `by`, unless they have
/// `at_most` waiting already, not counting one for that name, which this withdraws. The org's enrolments that ended
/// a day ago or more are removed here.
///
/// The owner's row is held, so the count holds however many are asked for at once, and so that it is made only
/// while the caller's token still works: `revoke_all_tokens` holds the same row while it withdraws their codes, so
/// none is made beside it and left working after.
#[allow(clippy::too_many_arguments)]
pub async fn create_enrolment(
    pool: &Pool,
    org: Uuid,
    owner: Uuid,
    name: &str,
    open_to_org: bool,
    code_hash: &[u8],
    minutes: i32,
    at_most: i64,
    by: Uuid,
) -> Result<EnrolmentMade, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        hold(c, org, Who::Person(owner)).await?;
        let works = token::table
            .filter(token::id.eq(by))
            .filter(token::revoked_at.is_null())
            .filter(token::expires_at.gt(diesel::dsl::now))
            .count()
            .get_result::<i64>(c)
            .await?;
        if works == 0 {
            return Ok(EnrolmentMade::CallerRevoked);
        }
        let old = enrolment::table
            .filter(enrolment::organization_id.eq(org))
            .filter(enrolment::expires_at.lt(Utc::now() - chrono::Duration::days(1)));
        diesel::delete(old).execute(c).await?;
        // A code still waiting for this name is not counted: the new one takes its place.
        let waiting: i64 = enrolment::table
            .filter(enrolment::organization_id.eq(org))
            .filter(enrolment::owner_id.eq(owner))
            .filter(enrolment::name.ne(name))
            .filter(enrolment::used_at.is_null())
            .filter(enrolment::expires_at.gt(diesel::dsl::now))
            .count()
            .get_result(c)
            .await?;
        if waiting >= at_most {
            return Ok(EnrolmentMade::TooMany);
        }
        // A new code for a name withdraws the owner's earlier one that is still waiting for it, as a code shown once
        // and lost would otherwise be: of one person's codes for one machine, only the newest makes it.
        let earlier = enrolment::table
            .filter(enrolment::organization_id.eq(org))
            .filter(enrolment::owner_id.eq(owner))
            .filter(enrolment::name.eq(name))
            .filter(enrolment::used_at.is_null());
        let replaced = diesel::delete(earlier).execute(c).await?;
        let made: Enrolment = diesel::insert_into(enrolment::table)
            .values((
                enrolment::id.eq(Uuid::now_v7()),
                enrolment::organization_id.eq(org),
                enrolment::owner_id.eq(owner),
                enrolment::name.eq(name),
                enrolment::open_to_org.eq(open_to_org),
                enrolment::code_hash.eq(code_hash),
                // By the database's clock, which is the one that says when it has run out.
                enrolment::expires_at
                    .eq(diesel::dsl::sql::<st::Timestamptz>("now() + ").bind::<st::Interval, _>(minutes.minutes())),
            ))
            .returning(Enrolment::as_returning())
            .get_result(c)
            .await?;
        let target = Some(("enrolment", Some(made.id), name));
        let detail =
            json!({"open_to_org": open_to_org, "expires_at": made.expires_at, "replaced_one_waiting": replaced > 0});
        record(c, Entry { org: Some(org), action: "enrolment.made", target, detail }).await?;
        Ok(EnrolmentMade::Made(made))
    })
    .await
}

/// What swapping an enrolment's code came to.
pub enum Enrolled {
    /// The runner it made, and that runner's first token.
    Made(Box<(Enrolment, Token)>),
    /// No enrolment that is still waiting has this code: it was never one, was used, ran out or was withdrawn.
    NoSuchCode,
    /// The runner could not be made. The code was not used, so it works once what is in the way is gone.
    Not(RunnerMade),
    /// The org has closed: see `set_limits`. The code was not used.
    Ended,
}

/// Swap an enrolment's code for a runner of its owner's, with a token whose hash is `token_hash`. All of it happens
/// or none: a code is used by exactly one request, and the runner it makes always has its token.
///
/// The owner's row is held first, as `revoke_all_tokens` holds it: a person who signs out everywhere withdraws the
/// codes they had waiting, and a swap beside that is either done before, and its token revoked with the rest, or
/// finds no code.
#[allow(clippy::too_many_arguments)]
pub async fn enrol(
    pool: &Pool,
    code_hash: &[u8],
    cap: i64,
    token_hash: &[u8],
    token_last_six: &str,
    token_expires_at: DateTime<Utc>,
) -> Result<Enrolled, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let done = c
        .transaction(async |c| {
            let found = enrolment::table
                .filter(enrolment::code_hash.eq(code_hash))
                .select(Enrolment::as_select())
                .first(c)
                .await
                .optional()?;
            let Some(e) = found else { return Err(Stop::With(Enrolled::NoSuchCode)) };
            let org = e.organization_id;
            if has_ended(c, org).await? {
                return Err(Stop::With(Enrolled::Ended));
            }
            // Whether it is still waiting is asked only with the owner's row held: of two requests with one code,
            // the second waits for the first here and then finds the code used.
            hold(c, org, Who::Person(e.owner_id)).await?;
            let waiting = enrolment::table
                .filter(enrolment::id.eq(e.id))
                .filter(enrolment::used_at.is_null())
                .filter(enrolment::expires_at.gt(diesel::dsl::now));
            if waiting.select(enrolment::id).for_update().first::<Uuid>(c).await.optional()?.is_none() {
                return Err(Stop::With(Enrolled::NoSuchCode));
            }
            let runner =
                make_runner(c, org, &e.name, Some(e.owner_id), e.open_to_org, Some(cap)).await.map_err(|stop| {
                    match stop {
                        Stop::With(why) => Stop::With(Enrolled::Not(why)),
                        Stop::Db(e) => Stop::Db(e),
                    }
                })?;
            let used = diesel::update(enrolment::table.filter(enrolment::id.eq(e.id)))
                .set((enrolment::used_at.eq(diesel::dsl::now), enrolment::runner_id.eq(runner)))
                .returning(Enrolment::as_returning())
                .get_result(c)
                .await?;
            let token = diesel::insert_into(token::table)
                .values((
                    token::id.eq(Uuid::now_v7()),
                    token::hash.eq(token_hash),
                    token::organization_id.eq(org),
                    token::runner_id.eq(runner),
                    token::label.eq(""),
                    token::last_six.eq(token_last_six),
                    token::expires_at.eq(token_expires_at),
                ))
                .returning(Token::as_returning())
                .get_result(c)
                .await?;
            let target = Some(("enrolment", Some(used.id), used.name.as_str()));
            let detail = json!({"runner": runner, "owner": used.owner_id});
            record(c, Entry { org: Some(org), action: "enrolment.used", target, detail }).await?;
            token_made(c, &token).await?;
            Ok((used, token))
        })
        .await;
    match done {
        Ok(made) => Ok(Enrolled::Made(Box::new(made))),
        Err(Stop::With(answer)) => Ok(answer),
        Err(Stop::Db(e)) => Err(e),
    }
}

/// The enrolments this person has waiting, newest first.
pub async fn enrolments(pool: &Pool, org: Uuid, owner: Uuid) -> Result<Vec<Enrolment>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    enrolment::table
        .filter(enrolment::organization_id.eq(org))
        .filter(enrolment::owner_id.eq(owner))
        .filter(enrolment::used_at.is_null())
        .filter(enrolment::expires_at.gt(diesel::dsl::now))
        .order(enrolment::id.desc())
        .select(Enrolment::as_select())
        .load(&mut c)
        .await
}

/// Withdraw an enrolment of this person's that is still waiting: false if they have no such one.
pub async fn withdraw_enrolment(pool: &Pool, org: Uuid, owner: Uuid, id: Uuid) -> Result<bool, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let it = enrolment::table
        .filter(enrolment::organization_id.eq(org))
        .filter(enrolment::owner_id.eq(owner))
        .filter(enrolment::id.eq(id))
        .filter(enrolment::used_at.is_null())
        .filter(enrolment::expires_at.gt(diesel::dsl::now));
    c.transaction(async |c| {
        let gone: Option<String> = diesel::delete(it).returning(enrolment::name).get_result(c).await.optional()?;
        if let Some(name) = &gone {
            let target = Some(("enrolment", Some(id), name.as_str()));
            record(c, Entry { org: Some(org), action: "enrolment.withdrawn", target, detail: json!({}) }).await?;
        }
        Ok(gone.is_some())
    })
    .await
}

/// The org's runners that have not been removed, by name.
pub async fn runners(
    pool: &Pool,
    org: Uuid,
    silent: std::time::Duration,
) -> Result<Vec<Runner>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    runner::table
        .filter(runner::organization_id.eq(org))
        .filter(runner::deleted_at.is_null())
        .order((runner::name.asc(), runner::id.asc()))
        .select(runner_columns(silent))
        .load(&mut c)
        .await
}

/// One runner of this org, removed or not.
pub async fn runner_by_id(
    pool: &Pool,
    org: Uuid,
    id: Uuid,
    silent: std::time::Duration,
) -> Result<Option<Runner>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    runner::table
        .filter(runner::organization_id.eq(org))
        .filter(runner::id.eq(id))
        .select(runner_columns(silent))
        .first(&mut c)
        .await
        .optional()
}

/// One runner, whatever its org, for pushing `runner.changed`.
pub async fn runner_row(
    pool: &Pool,
    id: Uuid,
    silent: std::time::Duration,
) -> Result<Option<Runner>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    runner::table.find(id).select(runner_columns(silent)).first(&mut c).await.optional()
}

/// Who may ask the agents each of these runners hosts: the runner, its owner if it has one, whether it is open
/// to the org, and whether it said it keeps to API keys. A runner that was removed is given as it was left.
pub async fn runner_asks(
    pool: &Pool,
    org: Uuid,
    ids: &[Uuid],
) -> Result<Vec<(Uuid, Option<Uuid>, bool, bool)>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    runner::table
        .filter(runner::organization_id.eq(org))
        .filter(runner::id.eq_any(ids))
        .select((runner::id, runner::owner_id, runner::open_to_org, runner::keys_only))
        .load(&mut c)
        .await
}

/// Remove a runner for good, and revoke every token it holds. Every instance is told, so its stream closes wherever
/// it is open. Gives the tokens revoked now. None if the org has no such runner; removing one twice changes nothing.
pub async fn remove_runner(pool: &Pool, org: Uuid, id: Uuid) -> Result<Option<Vec<Uuid>>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let it = runner::table.filter(runner::organization_id.eq(org)).filter(runner::id.eq(id));
        // Whether it was still there: removing one twice is not written twice.
        let here: Option<bool> =
            it.select(runner::deleted_at.is_null()).for_no_key_update().first(c).await.optional()?;
        let removed = diesel::update(it)
            .set((
                runner::deleted_at.eq(diesel::dsl::sql::<st::Nullable<st::Timestamptz>>("coalesce(deleted_at, now())")),
                runner::stream.eq(None::<Uuid>),
            ))
            .returning(runner::name)
            .get_result::<String>(c)
            .await
            .optional()?;
        let Some(name) = removed else { return Ok(None) };
        let revoked = revoke_tokens_of(c, org, Who::Runner(id)).await?;
        announce_runner(c, id).await?;
        if here == Some(true) {
            let target = Some(("runner", Some(id), name.as_str()));
            let detail = json!({"tokens_revoked": revoked.len()});
            record(c, Entry { org: Some(org), action: "runner.removed", target, detail }).await?;
        }
        Ok(Some(revoked))
    })
    .await
}

/// Revoke every token a holder has that still works, and tell every instance of each.
async fn revoke_tokens_of(c: &mut AsyncPgConnection, org: Uuid, who: Who) -> Result<Vec<Uuid>, diesel::result::Error> {
    let mut its = diesel::update(token::table)
        .filter(token::organization_id.eq(org))
        .filter(token::revoked_at.is_null())
        .into_boxed();
    match who {
        Who::Person(a) => its = its.filter(token::person_id.eq(a)),
        Who::Runner(r) => its = its.filter(token::runner_id.eq(r)),
        Who::Service(x) => its = its.filter(token::connection_id.eq(x)),
    }
    let revoked: Vec<Uuid> =
        its.set(token::revoked_at.eq(diesel::dsl::now)).returning(token::id).get_results(c).await?;
    for t in &revoked {
        diesel::sql_query("SELECT pg_notify('sb_token', $1)").bind::<st::Text, _>(t.to_string()).execute(c).await?;
    }
    Ok(revoked)
}

/// Revoke every token of one holder that still works: for when one of them may be in the wrong hands, and whoever
/// has it may have made more. Every instance is told of each. Gives the ids of the ones revoked.
///
/// A person's are theirs and those of every runner they own: a person's token makes runners, each with a token, and
/// makes tokens for the runners they have, so whoever had it may hold any of those.
///
/// The holder's row is held first, and for a person each of their runners' rows: `store_token` holds the same rows
/// while it makes a token and checks that the caller's still works, so no token is made beside this and left
/// working after it. `create_runner` holds the owner's row too, so no runner is made unseen.
pub async fn revoke_all_tokens(pool: &Pool, org: Uuid, who: Who) -> Result<Vec<Uuid>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        hold(c, org, who).await?;
        let mut revoked = revoke_tokens_of(c, org, who).await?;
        let mut withdrawn = 0;
        if let Who::Person(owner) = who {
            let theirs: Vec<Uuid> = runner::table
                .filter(runner::organization_id.eq(org))
                .filter(runner::owner_id.eq(owner))
                .select(runner::id)
                .order(runner::id)
                .for_no_key_update()
                .load(c)
                .await?;
            for r in theirs {
                revoked.extend(revoke_tokens_of(c, org, Who::Runner(r)).await?);
            }
            // A code for adding a machine is as good as a token of theirs until it is used.
            let waiting = enrolment::table
                .filter(enrolment::organization_id.eq(org))
                .filter(enrolment::owner_id.eq(owner))
                .filter(enrolment::used_at.is_null());
            withdrawn = diesel::delete(waiting).execute(c).await?;
        }
        let (kind, id) = who.kind();
        let detail = json!({"tokens_revoked": revoked.len(), "enrolments_withdrawn": withdrawn});
        record(c, Entry { org: Some(org), action: "tokens.revoked_all", target: Some((kind, Some(id), "")), detail })
            .await?;
        Ok(revoked)
    })
    .await
}

/// Record that the ID token with this hash signed someone in to `org`, unless it already has: false if so. It is
/// kept until `good_until`, when the token is too old to be believed anyway. Older records are removed here.
pub async fn spend_sign_in(
    pool: &Pool,
    org: Uuid,
    proof_hash: &[u8],
    good_until: DateTime<Utc>,
) -> Result<bool, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    diesel::delete(spent_sign_in::table.filter(spent_sign_in::good_until.lt(diesel::dsl::now))).execute(&mut c).await?;
    let spent = diesel::insert_into(spent_sign_in::table)
        .values((
            spent_sign_in::id.eq(Uuid::now_v7()),
            spent_sign_in::organization_id.eq(org),
            spent_sign_in::proof_hash.eq(proof_hash),
            spent_sign_in::good_until.eq(good_until),
        ))
        .on_conflict_do_nothing()
        .execute(&mut c)
        .await?;
    Ok(spent == 1)
}

/// Tell every instance a runner's comings and goings changed, so each pushes `runner.changed` to its org's streams.
async fn announce_runner(c: &mut AsyncPgConnection, id: Uuid) -> Result<(), diesel::result::Error> {
    diesel::sql_query("SELECT pg_notify('sb_runner', $1)").bind::<st::Text, _>(id.to_string()).execute(c).await?;
    Ok(())
}

/// The runner opened `stream`, which is now the one that says it is here. `keys_only` is what it said of itself as
/// it did: that open to the org it starts a harness on an API key alone. `lock` is what a key for it is sealed to. Both
/// hold until the runner next connects.
pub async fn runner_opened(
    pool: &Pool,
    id: Uuid,
    stream: Uuid,
    keys_only: bool,
    lock: Option<&str>,
) -> Result<(), diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    diesel::update(runner::table.find(id).filter(runner::deleted_at.is_null()))
        .set((
            runner::stream.eq(stream),
            runner::last_seen_at.eq(diesel::dsl::now),
            runner::keys_only.eq(keys_only),
            runner::lock.eq(lock),
        ))
        .execute(&mut c)
        .await?;
    announce_runner(&mut c, id).await
}

/// Tell every instance of a key on its way to a runner, so that the one its stream is on passes it there. It is sealed, and
/// kept nowhere: what is written down is that it was sent, by whom, and under which name.
pub async fn send_key(pool: &Pool, org: Uuid, runner: &Runner, sent: &KeySent) -> Result<(), diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let action = if sent.sealed.is_some() { "runner.key_set" } else { "runner.key_removed" };
        let target = Some(("runner", Some(runner.id), runner.name.as_str()));
        record(c, Entry { org: Some(org), action, target, detail: json!({"key": sent.name}) }).await?;
        notify(c, "sb_key", sent).await
    })
    .await
}

/// Tell every instance what became of it, for the one where whoever sent it waits.
pub async fn key_done(pool: &Pool, done: &KeyDone) -> Result<(), diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    notify(&mut c, "sb_key_done", done).await
}

async fn notify(c: &mut AsyncPgConnection, channel: &str, what: &impl Serialize) -> Result<(), diesel::result::Error> {
    let said = serde_json::to_string(what).expect("it is always JSON");
    diesel::sql_query("SELECT pg_notify($1, $2)")
        .bind::<st::Text, _>(channel)
        .bind::<st::Text, _>(said)
        .execute(c)
        .await?;
    Ok(())
}

/// A key on its way to a runner. Without `sealed`, the one kept under that name is to go.
#[derive(Serialize, serde::Deserialize, Clone, Debug)]
pub struct KeySent {
    pub id: Uuid,
    pub org: Uuid,
    pub runner: Uuid,
    pub name: String,
    pub sealed: Option<String>,
}

/// What became of it, in the runner's own words if it could not be done.
#[derive(Serialize, serde::Deserialize, Clone, Debug)]
pub struct KeyDone {
    pub id: Uuid,
    pub runner: Uuid,
    /// The name it is kept under there.
    pub name: Option<String>,
    /// The harnesses that go on on what the runner was started with, before any it keeps.
    pub set_there: Vec<String>,
    pub error: Option<String>,
}

/// The runner answered on `stream`. Nothing changes if it has opened a newer one since.
pub async fn runner_seen(pool: &Pool, id: Uuid, stream: Uuid) -> Result<(), diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    diesel::update(runner::table.find(id).filter(runner::stream.eq(stream)))
        .set(runner::last_seen_at.eq(diesel::dsl::now))
        .execute(&mut c)
        .await?;
    Ok(())
}

/// `stream` has ended. The runner is gone, unless it has opened a newer one since.
pub async fn runner_left(pool: &Pool, id: Uuid, stream: Uuid) -> Result<(), diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    diesel::update(runner::table.find(id).filter(runner::stream.eq(stream)))
        .set(runner::stream.eq(None::<Uuid>))
        .execute(&mut c)
        .await?;
    announce_runner(&mut c, id).await
}

/// A pause of an org's asks: since when, why, and whether each person's own computers go on (0016).
#[derive(Queryable, Serialize, Clone, Debug, PartialEq)]
pub struct Pause {
    pub since: DateTime<Utc>,
    pub reason: Option<String>,
    pub only_own: bool,
    /// With `only_own`: the runners told to be on no computer of their owner's. For the server's admin alone.
    #[serde(skip)]
    pub hosted: Vec<Option<Uuid>>,
}

/// How an org's asks are to be paused.
pub struct Pausing<'a> {
    pub reason: Option<&'a str>,
    /// Leave each person their agents on their own computers, and stop the rest of what the org is for.
    pub only_own: bool,
    /// With `only_own`: runners that have an owner and are on no computer of theirs.
    pub hosted: &'a [Uuid],
}

/// The pause an org is in, if it is in one.
pub async fn pause(pool: &Pool, org: Uuid) -> Result<Option<Pause>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    pause_in(&mut c, org).await
}

async fn pause_in(c: &mut AsyncPgConnection, org: Uuid) -> Result<Option<Pause>, diesel::result::Error> {
    use organization::{asks_paused_hosted, asks_paused_only_own, asks_paused_reason, asks_paused_since};
    let (at, reason, only_own, hosted): (Option<DateTime<Utc>>, _, _, _) = organization::table
        .find(org)
        .select((asks_paused_since, asks_paused_reason, asks_paused_only_own, asks_paused_hosted))
        .first(c)
        .await?;
    Ok(at.map(|since| Pause { since, reason, only_own, hosted }))
}

/// Pause asking agents in the org, or resume with `None`. Pausing again keeps when it began and takes the rest anew.
/// Gives the pause it is in now. An org whose agents are all paused stays so when it is asked for `only_own`: a narrower
/// pause is no reason to let go on what somebody stopped. `NotFound` if there is no such org.
pub async fn set_asks_paused(
    pool: &Pool,
    org: Uuid,
    to: Option<Pausing<'_>>,
) -> Result<Option<Pause>, diesel::result::Error> {
    use organization::{
        asks_paused_hosted as hosted, asks_paused_only_own as only_own, asks_paused_reason as why,
        asks_paused_since as since,
    };
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        organization::table.find(org).select(organization::id).for_no_key_update().first::<Uuid>(c).await?;
        let before = pause_in(c, org).await?;
        if to.as_ref().is_some_and(|p| p.only_own) && before.as_ref().is_some_and(|p| !p.only_own) {
            return Ok(before);
        }
        let q = diesel::update(organization::table.find(org));
        match &to {
            Some(p) => {
                q.set((
                    since.eq(diesel::dsl::sql("coalesce(asks_paused_since, now())")),
                    why.eq(p.reason),
                    only_own.eq(p.only_own),
                    hosted.eq(p.hosted.iter().copied().map(Some).collect::<Vec<_>>()),
                ))
                .execute(c)
                .await?
            }
            None => {
                q.set((
                    since.eq(None::<DateTime<Utc>>),
                    why.eq(None::<String>),
                    only_own.eq(false),
                    hosted.eq(Vec::<Option<Uuid>>::new()),
                ))
                .execute(c)
                .await?
            }
        };
        let now = pause_in(c, org).await?;
        // Resumed when not paused, or paused again as it was, nothing changed.
        if before != now {
            let action = if now.is_some() { "org.asks_paused" } else { "org.asks_resumed" };
            let mut detail = json!({"reason": to.as_ref().and_then(|p| p.reason)});
            if let Some(p) = to.filter(|p| p.only_own) {
                detail["only_own"] = json!(true);
                detail["hosted"] = json!(p.hosted);
            }
            record(c, Entry { org: Some(org), action, target: Some(("org", Some(org), "")), detail }).await?;
        }
        Ok(now)
    })
    .await
}

/// What an org is limited to (migrations/0013_organization_limits.sql), and how many places in it are taken.
#[derive(QueryableByName, Serialize, Clone, Debug)]
pub struct Limits {
    #[diesel(sql_type = st::Nullable<st::Int4>)]
    pub most_people: Option<i32>,
    #[diesel(sql_type = st::Nullable<st::Timestamptz>)]
    pub ends_at: Option<DateTime<Utc>>,
    /// Its people, not counting removed ones.
    #[diesel(sql_type = st::Int8)]
    pub people: i64,
    /// Emails that are invited or may join, and have not.
    #[diesel(sql_type = st::Int8)]
    pub places_held: i64,
}

/// `NotFound` if there is no such org.
pub async fn limits(pool: &Pool, org: Uuid) -> Result<Limits, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    limits_in(&mut c, org).await
}

async fn limits_in(c: &mut AsyncPgConnection, org: Uuid) -> Result<Limits, diesel::result::Error> {
    diesel::sql_query(
        "SELECT o.most_people, o.ends_at, p.o_people AS people, p.o_held AS places_held \
         FROM organization o, sb_places(o.id) p WHERE o.id = $1",
    )
    .bind::<st::Uuid, _>(org)
    .get_result(c)
    .await
}

/// Set an org's limits. Of each, `None` leaves it as it is and `Some(None)` takes it away. Every instance is told to
/// read the org's tokens again if when it ends changed, so that open streams keep to the new time. `NotFound` if
/// there is no such org.
pub async fn set_limits(
    pool: &Pool,
    org: Uuid,
    most_people: Option<Option<i32>>,
    ends_at: Option<Option<DateTime<Utc>>>,
) -> Result<Limits, diesel::result::Error> {
    use organization::{ends_at as ends, most_people as most};
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let was: (Option<i32>, Option<DateTime<Utc>>) =
            organization::table.find(org).select((most, ends)).for_no_key_update().first(c).await?;
        let (most_now, ends_now) = (most_people.unwrap_or(was.0), ends_at.unwrap_or(was.1));
        diesel::update(organization::table.find(org)).set((most.eq(most_now), ends.eq(ends_now))).execute(c).await?;
        let now = limits_in(c, org).await?;
        if was.1 != now.ends_at {
            diesel::sql_query(
                "SELECT pg_notify('sb_token', id::text) FROM token \
                 WHERE organization_id = $1 AND revoked_at IS NULL AND expires_at > now()",
            )
            .bind::<st::Uuid, _>(org)
            .execute(c)
            .await?;
        }
        if was != (now.most_people, now.ends_at) {
            let detail = json!({"most_people": now.most_people, "ends_at": now.ends_at});
            let target = Some(("org", Some(org), ""));
            record(c, Entry { org: Some(org), action: "org.limits_changed", target, detail }).await?;
        }
        Ok(now)
    })
    .await
}

/// Give an org another slug and name. Its id stays, and everything in it. `NotFound` if there is no such org, and a
/// unique violation if another has the slug.
pub async fn rename_org(pool: &Pool, org: Uuid, slug: &str, name: &str) -> Result<(), diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let was: (String, String) = organization::table
            .find(org)
            .select((organization::slug, organization::name))
            .for_no_key_update()
            .first(c)
            .await?;
        if (was.0.as_str(), was.1.as_str()) == (slug, name) {
            return Ok(());
        }
        diesel::update(organization::table.find(org))
            .set((organization::slug.eq(slug), organization::name.eq(name)))
            .execute(c)
            .await?;
        // In the server's own log too, as `org.made` is: that is where the old name leads to the new one.
        for log in [None, Some(org)] {
            let detail = json!({"slug_before": was.0, "slug": slug, "name_before": was.1, "name": name});
            let target = Some(("org", Some(org), slug));
            record(c, Entry { org: log, action: "org.renamed", target, detail }).await?;
        }
        Ok(())
    })
    .await
}

/// Give a person of an org another handle and name. They stay who they are. `NotFound` if the org has no such person,
/// and a unique violation if someone or an agent there has the handle.
pub async fn name_person(
    pool: &Pool,
    org: Uuid,
    id: Uuid,
    handle: &str,
    name: &str,
) -> Result<Actor, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        // The org first, as everything that writes to its log does.
        organization::table.find(org).select(organization::id).for_update().first::<Uuid>(c).await?;
        let was: Actor = actor::table
            .filter(actor::organization_id.eq(org))
            .filter(actor::id.eq(id))
            .filter(actor::kind.eq("person"))
            .filter(actor::removed_at.is_null())
            .select(Actor::as_select())
            .first(c)
            .await?;
        // Asked again by someone who did not hear the answer.
        if was.handle == handle && was.name == name {
            return Ok(was);
        }
        let seq = next_seq(c, org).await?;
        let now: Actor = diesel::update(actor::table.find(id))
            .set((actor::handle.eq(handle), actor::name.eq(name)))
            .returning(Actor::as_returning())
            .get_result(c)
            .await?;
        logged(c, seq, id, &now).await?;
        let detail = json!({"handle_before": was.handle, "handle": handle, "name_before": was.name, "name": name});
        let target = Some(("person", Some(id), handle));
        record(c, Entry { org: Some(org), action: "person.renamed", target, detail }).await?;
        Ok(now)
    })
    .await
}

/// How deleting an org went.
#[derive(Debug, PartialEq)]
pub enum Deleted {
    Gone,
    /// It is open: only one whose time is up is deleted.
    Open,
}

/// Delete an org that has closed and everything in it, for good. `NotFound` if there is no such org.
///
/// The audit log stays, as it is made to outlast what it is about: `SB_AUDIT_KEEP` says for how long.
pub async fn delete_org(pool: &Pool, org: Uuid) -> Result<Deleted, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        // Whatever would add a row to the org waits on this lock, and then finds no org.
        let slug: String = organization::table.find(org).select(organization::slug).for_update().first(c).await?;
        if !has_ended(c, org).await? {
            return Ok(Deleted::Open);
        }
        // One statement, as people, runners and agents refer to each other: what refers to what is checked at its end.
        // A table that is added with an org's rows in it is added here; until it is, this fails and deletes nothing.
        diesel::sql_query(
            "WITH a AS (DELETE FROM event WHERE organization_id = $1), \
                  b AS (DELETE FROM task WHERE organization_id = $1), \
                  c AS (DELETE FROM conversation_member WHERE organization_id = $1), \
                  d AS (DELETE FROM conversation WHERE organization_id = $1), \
                  e AS (DELETE FROM token WHERE organization_id = $1), \
                  x AS (DELETE FROM agent_connection WHERE organization_id = $1), \
                  y AS (DELETE FROM connection WHERE organization_id = $1), \
                  f AS (DELETE FROM enrolment WHERE organization_id = $1), \
                  g AS (DELETE FROM invite WHERE organization_id = $1), \
                  h AS (DELETE FROM allowed_email WHERE organization_id = $1), \
                  i AS (DELETE FROM spent_sign_in WHERE organization_id = $1), \
                  j AS (DELETE FROM actor WHERE organization_id = $1), \
                  k AS (DELETE FROM runner WHERE organization_id = $1) \
             DELETE FROM organization WHERE id = $1",
        )
        .bind::<st::Uuid, _>(org)
        .execute(c)
        .await?;
        // Whoever is in no org here any more is forgotten, as `forget_proof` has it.
        diesel::sql_query(
            "DELETE FROM proof p WHERE NOT EXISTS \
             (SELECT 1 FROM actor a WHERE a.subject = p.subject AND a.removed_at IS NULL)",
        )
        .execute(c)
        .await?;
        for log in [None, Some(org)] {
            let target = Some(("org", Some(org), slug.as_str()));
            record(c, Entry { org: log, action: "org.deleted", target, detail: json!({}) }).await?;
        }
        diesel::sql_query("SELECT pg_notify('sb_gone', $1)").bind::<st::Text, _>(org.to_string()).execute(c).await?;
        Ok(Deleted::Gone)
    })
    .await
}

/// Whether the org's time is up.
async fn has_ended(c: &mut AsyncPgConnection, org: Uuid) -> Result<bool, diesel::result::Error> {
    let ends_at: Option<DateTime<Utc>> = organization::table.find(org).select(organization::ends_at).first(c).await?;
    Ok(ends_at.is_some_and(|at| at <= Utc::now()))
}

/// Refuse with `Refusal::OrgFull` if the org has no room for one more: see `sb_room` in the migration.
async fn room(
    c: &mut AsyncPgConnection,
    org: Uuid,
    email: Option<&str>,
    joins: bool,
) -> Result<(), diesel::result::Error> {
    diesel::sql_query("SELECT sb_room($1, $2, $3)")
        .bind::<st::Uuid, _>(org)
        .bind::<st::Nullable<st::Text>, _>(email)
        .bind::<st::Bool, _>(joins)
        .execute(c)
        .await?;
    Ok(())
}

/// Who holds a token, and so who is calling: a person, a runner or a connection, of the token's org.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Who {
    Person(Uuid),
    Runner(Uuid),
    /// An outside service an org's admin named (see `Connection`). It reads as the agents it is on for.
    Service(Uuid),
}

impl Who {
    fn columns(self) -> (Option<Uuid>, Option<Uuid>, Option<Uuid>) {
        match self {
            Who::Person(a) => (Some(a), None, None),
            Who::Runner(r) => (None, Some(r), None),
            Who::Service(x) => (None, None, Some(x)),
        }
    }

    /// What the audit log calls this kind of holder.
    pub fn kind(self) -> (&'static str, Uuid) {
        match self {
            Who::Person(a) => ("person", a),
            Who::Runner(r) => ("runner", r),
            Who::Service(x) => ("module", x),
        }
    }
}

/// A token as its holder and the admin see it. The secret itself is never stored, so it is never shown again.
#[derive(Queryable, Selectable, Serialize, Clone, Debug)]
#[diesel(table_name = token)]
pub struct Token {
    pub id: Uuid,
    #[serde(skip)]
    pub organization_id: Uuid,
    #[serde(rename = "person", skip_serializing_if = "Option::is_none")]
    pub person_id: Option<Uuid>,
    #[serde(rename = "runner", skip_serializing_if = "Option::is_none")]
    pub runner_id: Option<Uuid>,
    #[serde(rename = "connection", skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<Uuid>,
    pub label: String,
    /// How the secret ends, to tell tokens apart. None for one made before this was kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_six: Option<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

impl Token {
    pub fn holder(&self) -> Option<Who> {
        match (self.person_id, self.runner_id, self.connection_id) {
            (Some(a), None, None) => Some(Who::Person(a)),
            (None, Some(r), None) => Some(Who::Runner(r)),
            (None, None, Some(x)) => Some(Who::Service(x)),
            _ => None,
        }
    }
}

/// What became of a token that was to be stored.
pub enum Stored {
    Made(Token),
    /// Whoever it is for was removed.
    Removed,
    /// The holder already has as many working tokens as `at_most` allows.
    Full,
    /// The token the caller came with was revoked, or expired, before this one could be made.
    CallerRevoked,
}

/// Hold a holder's row for the rest of the transaction, against tokens being made or revoked beside it. Gives when
/// the holder was removed, if they were; None if the org has no such holder.
async fn hold(
    c: &mut AsyncPgConnection,
    org: Uuid,
    who: Who,
) -> Result<Option<Option<DateTime<Utc>>>, diesel::result::Error> {
    match who {
        Who::Person(id) => actor::table
            .filter(actor::organization_id.eq(org))
            .filter(actor::id.eq(id))
            .select(actor::removed_at)
            .for_no_key_update()
            .first(c)
            .await
            .optional(),
        Who::Runner(id) => runner::table
            .filter(runner::organization_id.eq(org))
            .filter(runner::id.eq(id))
            .select(runner::deleted_at)
            .for_no_key_update()
            .first(c)
            .await
            .optional(),
        Who::Service(id) => connection::table
            .filter(connection::organization_id.eq(org))
            .filter(connection::id.eq(id))
            .select(connection::removed_at)
            .for_no_key_update()
            .first(c)
            .await
            .optional(),
    }
}

/// Store a new token's hash, and the last six characters of the secret. `NotFound` or a foreign-key error if the holder is not in the org.
///
/// The holder's row is held while the token is written: a removal revokes every token there is and waits for this
/// one, so no token is made beside a removal and left working after it. With `at_most`, the token is made only if
/// the holder has fewer working ones than that; the row is held against other tokens being made too, so the count
/// holds however many are asked for at once.
#[allow(clippy::too_many_arguments)]
pub async fn store_token(
    pool: &Pool,
    hash: &[u8],
    last_six: &str,
    org: Uuid,
    who: Who,
    label: &str,
    expires_at: DateTime<Utc>,
    at_most: Option<i64>,
    by: Option<(Who, Uuid)>,
) -> Result<Stored, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let (person, runner, service) = who.columns();
    c.transaction(async |c| {
        // The caller's row first, then whether the token they came with still works. `revoke_all_tokens` holds the
        // same row while it revokes, so a token asked for beside it is either made before, and revoked with the
        // rest, or asked for after, when the caller's own token no longer works and nothing is made.
        if let Some((caller, theirs)) = by {
            hold(c, org, caller).await?;
            let works = token::table
                .filter(token::id.eq(theirs))
                .filter(token::revoked_at.is_null())
                .filter(token::expires_at.gt(diesel::dsl::now))
                .count()
                .get_result::<i64>(c)
                .await?;
            if works == 0 {
                return Ok(Stored::CallerRevoked);
            }
        }
        // No row at all is left to the insert, which says so by its foreign key.
        let removed = hold(c, org, who).await?;
        if removed.flatten().is_some() {
            return Ok(Stored::Removed);
        }
        if let Some(at_most) = at_most {
            let mut working = token::table
                .filter(token::organization_id.eq(org))
                .filter(token::revoked_at.is_null())
                .filter(token::expires_at.gt(diesel::dsl::now))
                .into_boxed();
            match who {
                Who::Person(a) => working = working.filter(token::person_id.eq(a)),
                Who::Runner(r) => working = working.filter(token::runner_id.eq(r)),
                Who::Service(x) => working = working.filter(token::connection_id.eq(x)),
            }
            if working.count().get_result::<i64>(c).await? >= at_most {
                return Ok(Stored::Full);
            }
        }
        let t: Token = diesel::insert_into(token::table)
            .values((
                token::id.eq(Uuid::now_v7()),
                token::hash.eq(hash),
                token::organization_id.eq(org),
                token::person_id.eq(person),
                token::runner_id.eq(runner),
                token::connection_id.eq(service),
                token::label.eq(label),
                token::last_six.eq(last_six),
                token::expires_at.eq(expires_at),
            ))
            .returning(Token::as_returning())
            .get_result(c)
            .await?;
        token_made(c, &t).await?;
        Ok(Stored::Made(t))
    })
    .await
}

/// What the audit log calls a token: its label, or how it ends where it has none. Never the token.
fn token_name(t: &Token) -> String {
    match (t.label.as_str(), &t.last_six) {
        ("", Some(end)) => format!("…{end}"),
        (label, _) => label.to_owned(),
    }
}

/// Who a token is for, as the audit log says it.
fn token_for(t: &Token) -> Value {
    match t.holder() {
        Some(Who::Person(a)) => json!({"kind": "person", "id": a}),
        Some(Who::Runner(r)) => json!({"kind": "runner", "id": r}),
        Some(Who::Service(x)) => json!({"kind": "module", "id": x}),
        None => Value::Null,
    }
}

/// Write in the audit log that this token was made.
async fn token_made(c: &mut AsyncPgConnection, t: &Token) -> Result<(), diesel::result::Error> {
    let name = token_name(t);
    let target = Some(("token", Some(t.id), name.as_str()));
    let detail = json!({"for": token_for(t), "expires_at": t.expires_at});
    record(c, Entry { org: Some(t.organization_id), action: "token.made", target, detail }).await
}

#[derive(QueryableByName)]
struct ProvedAt {
    #[diesel(sql_type = st::Timestamptz)]
    at: DateTime<Utc>,
}

/// Write that the issuer vouched for this subject at `at`, if someone here is that account. Gives the newest time
/// it was vouched for, which an older proof than the one kept does not change, or None if no one here is.
pub async fn prove(
    pool: &Pool,
    subject: &str,
    at: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    prove_in(&mut c, subject, at).await
}

async fn prove_in(
    c: &mut AsyncPgConnection,
    subject: &str,
    at: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, diesel::result::Error> {
    let kept: Option<ProvedAt> = diesel::sql_query(
        "INSERT INTO proof (subject, at) \
         SELECT $1, $2 WHERE EXISTS (SELECT 1 FROM actor WHERE subject = $1 AND removed_at IS NULL) \
         ON CONFLICT (subject) DO UPDATE SET at = greatest(proof.at, excluded.at) RETURNING at",
    )
    .bind::<st::Text, _>(subject)
    .bind::<st::Timestamptz, _>(at)
    .get_result(c)
    .await
    .optional()?;
    Ok(kept.map(|k| k.at))
}

/// Whoever has this email and is no account at the issuer yet becomes this one, in every org where nobody else is
/// it, as signing in would make them. So someone who signed in before accounts were kept, or by an invite's code,
/// can show a fresh ID token without signing in to each org again. Gives how many they were.
pub async fn bind_by_email(pool: &Pool, subject: &str, email: &str) -> Result<usize, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    diesel::sql_query(
        "UPDATE actor a SET subject = $1 \
         WHERE a.kind = 'person' AND a.email = $2 AND a.subject IS NULL AND a.removed_at IS NULL \
         AND NOT EXISTS (SELECT 1 FROM actor b WHERE b.organization_id = a.organization_id AND b.subject = $1)",
    )
    .bind::<st::Text, _>(subject)
    .bind::<st::Text, _>(email)
    .execute(&mut c)
    .await
}

/// When the issuer last vouched for whoever answers for this holder: the person, or the runner's owner. None if it
/// never did, or there is no such person: one who has not signed in through the issuer, one who was removed, or a
/// runner nobody owns.
pub async fn proved_at(pool: &Pool, who: Who) -> Result<Option<DateTime<Utc>>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let (whose, id) = match who {
        Who::Person(id) => ("$1", id),
        Who::Runner(id) => ("(SELECT owner_id FROM runner WHERE id = $1 AND deleted_at IS NULL)", id),
        // No person answers for a connection: its token is not held to the issuer's word (see `App::check`).
        Who::Service(_) => return Ok(None),
    };
    let found: Option<ProvedAt> = diesel::sql_query(format!(
        "SELECT p.at FROM actor a JOIN proof p ON p.subject = a.subject \
         WHERE a.id = {whose} AND a.kind = 'person' AND a.removed_at IS NULL"
    ))
    .bind::<st::Uuid, _>(id)
    .get_result(&mut c)
    .await
    .optional()?;
    Ok(found.map(|f| f.at))
}

/// Forget when this subject was last vouched for, once nobody still here is that account.
async fn forget_proof(c: &mut AsyncPgConnection, subject: &str) -> Result<(), diesel::result::Error> {
    diesel::sql_query(
        "DELETE FROM proof WHERE subject = $1 \
         AND NOT EXISTS (SELECT 1 FROM actor WHERE subject = $1 AND removed_at IS NULL)",
    )
    .bind::<st::Text, _>(subject)
    .execute(c)
    .await?;
    Ok(())
}

/// The token with this hash, expired and revoked ones too, so the caller can be told which it is.
pub async fn token_by_hash(pool: &Pool, hash: &[u8]) -> Result<Option<Token>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    token::table.filter(token::hash.eq(hash)).select(Token::as_select()).first(&mut c).await.optional()
}

/// When an org closes, if it was given a time: see `set_limits`.
pub async fn ends_at(pool: &Pool, org: Uuid) -> Result<Option<DateTime<Utc>>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    organization::table.find(org).select(organization::ends_at).first(&mut c).await
}

/// The org's tokens, newest first: all of them, or one holder's.
pub async fn tokens(pool: &Pool, org: Uuid, who: Option<Who>) -> Result<Vec<Token>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let mut q = token::table.filter(token::organization_id.eq(org)).into_boxed();
    match who {
        Some(Who::Person(a)) => q = q.filter(token::person_id.eq(a)),
        Some(Who::Runner(r)) => q = q.filter(token::runner_id.eq(r)),
        Some(Who::Service(x)) => q = q.filter(token::connection_id.eq(x)),
        None => {}
    }
    q.order(token::id.desc()).select(Token::as_select()).load(&mut c).await
}

/// Revoke a token of the org, or only if it is this holder's. Revoking one twice keeps the first time. Every
/// instance is told, and stops trusting it. None if there is no such token, or it is not the holder's.
pub async fn revoke_token(
    pool: &Pool,
    org: Uuid,
    id: Uuid,
    who: Option<Who>,
) -> Result<Option<Token>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        // Whether it still worked: revoking one twice is not written twice.
        let live: Option<bool> = token::table
            .filter(token::organization_id.eq(org))
            .filter(token::id.eq(id))
            .select(token::revoked_at.is_null())
            .for_no_key_update()
            .first(c)
            .await
            .optional()?;
        let mut q =
            diesel::update(token::table).filter(token::organization_id.eq(org)).filter(token::id.eq(id)).into_boxed();
        match who {
            Some(Who::Person(a)) => q = q.filter(token::person_id.eq(a)),
            Some(Who::Runner(r)) => q = q.filter(token::runner_id.eq(r)),
            Some(Who::Service(x)) => q = q.filter(token::connection_id.eq(x)),
            None => {}
        }
        let Some(t) = q
            .set(token::revoked_at.eq(diesel::dsl::sql::<st::Nullable<st::Timestamptz>>("coalesce(revoked_at, now())")))
            .returning(Token::as_returning())
            .get_result(c)
            .await
            .optional()?
        else {
            return Ok(None);
        };
        diesel::sql_query("SELECT pg_notify('sb_token', $1)").bind::<st::Text, _>(id.to_string()).execute(c).await?;
        if live == Some(true) {
            let name = token_name(&t);
            let target = Some(("token", Some(id), name.as_str()));
            let detail = json!({"for": token_for(&t)});
            record(c, Entry { org: Some(org), action: "token.revoked", target, detail }).await?;
        }
        Ok(Some(t))
    })
    .await
}

/// What the listen connection heard.
pub enum Heard {
    /// The connection is up. Whatever was announced while it was down was missed.
    Listening,
    /// An event was appended to this org.
    Event(Uuid),
    /// An actor of this org was made or changed. An event was appended for it too.
    Directory(Uuid),
    /// The runner with this id arrived or left: push `runner.changed` to its org's streams.
    Runner(Uuid),
    /// The token with this id was revoked.
    Token(Uuid),
    /// This org was deleted.
    Gone(Uuid),
    /// A key is on its way to a runner, which may have its stream here.
    Key(KeySent),
    /// And what became of it: whoever sent it may wait here.
    KeyDone(KeyDone),
}

/// One connection that only listens for what every instance announces, and reports each announcement.
///
/// `up` is set once it is listening. Whoever calls this clears it when this returns, so that it is set and cleared
/// in one place and in order.
pub async fn listen(
    url: String,
    tls: Tls,
    heard: tokio::sync::mpsc::UnboundedSender<Heard>,
    up: &tokio::sync::watch::Sender<bool>,
    probe: Probe<'_>,
) -> Result<()> {
    use std::sync::atomic::Ordering;

    use futures_util::StreamExt;
    let mut c = postgres::connect(&url, &tls).await?;
    c.batch_execute(
        "LISTEN sb_event; LISTEN sb_directory; LISTEN sb_token; LISTEN sb_runner; LISTEN sb_gone; LISTEN sb_probe; LISTEN sb_key; \
         LISTEN sb_key_done",
    )
    .await?;
    up.send_replace(true);
    (probe.heard)();
    let _ = heard.send(Heard::Listening);
    let mut notes = std::pin::pin!(c.notifications_stream());
    // Set while a probe is announced and nothing has been heard since.
    let waiting = std::sync::atomic::AtomicBool::new(false);
    let waiting = &waiting;
    let reading = async {
        while let Some(note) = notes.next().await {
            let note = note?;
            // Anything heard says the connection is alive, whoever announced it.
            waiting.store(false, Ordering::Relaxed);
            (probe.heard)();
            if note.channel == "sb_probe" {
                continue;
            }
            if note.channel == "sb_key" {
                let _ = serde_json::from_str(&note.payload).map(|it| heard.send(Heard::Key(it)));
                continue;
            }
            if note.channel == "sb_key_done" {
                let _ = serde_json::from_str(&note.payload).map(|it| heard.send(Heard::KeyDone(it)));
                continue;
            }
            if let Ok(id) = note.payload.parse() {
                let _ = heard.send(match note.channel.as_str() {
                    "sb_directory" => Heard::Directory(id),
                    "sb_token" => Heard::Token(id),
                    "sb_runner" => Heard::Runner(id),
                    "sb_gone" => Heard::Gone(id),
                    _ => Heard::Event(id),
                });
            }
        }
        Err::<(), anyhow::Error>(anyhow::anyhow!("the listen connection closed"))
    };
    // Beside the reading, never in its way: while a probe waits for a connection of the pool, what is announced is
    // still heard.
    let probing = async {
        loop {
            let announced = async {
                let mut c = probe.pool.get().await.ok()?;
                // From here on, not from when the connection was asked for: the wait for one is not the listener's.
                waiting.store(true, Ordering::Relaxed);
                diesel::sql_query("SELECT pg_notify('sb_probe', '')").execute(&mut c).await.ok()
            };
            // A probe that could not be announced says nothing about this connection: the database is busy or away,
            // which the pool's own numbers show.
            if tokio::time::timeout(probe.every, announced).await.ok().flatten().is_none() {
                waiting.store(false, Ordering::Relaxed);
            }
            tokio::time::sleep(probe.every).await;
            if waiting.load(Ordering::Relaxed) {
                return Err::<(), anyhow::Error>(anyhow::anyhow!(
                    "the listen connection did not hear what was announced to it {} seconds ago",
                    probe.every.as_secs_f32()
                ));
            }
        }
    };
    tokio::select! {
        ended = reading => ended,
        ended = probing => ended,
    }
}

/// How the listening connection is found out when it dies without a word, as when a load balancer drops it or the
/// database fails over: nothing would ever be read from it again, and nothing would say so. Every `every`, something
/// is announced on another connection, and the listening one is given that long again to have heard anything at
/// all. If it has not, it is dropped, and whoever called `listen` makes it again.
pub struct Probe<'a> {
    pub pool: &'a Pool,
    pub every: std::time::Duration,
    /// Called each time the connection hears anything.
    pub heard: &'a (dyn Fn() + Sync),
}

/// Whether this server's connections to Postgres are over TLS, as Postgres itself counts one of them.
pub async fn over_tls(pool: &Pool) -> QueryResult<bool> {
    #[derive(QueryableByName)]
    struct Ssl {
        #[diesel(sql_type = st::Bool)]
        ssl: bool,
    }
    let mut c = pool.get().await.map_err(pool_error)?;
    let found: Option<Ssl> = diesel::sql_query("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()")
        .get_result(&mut c)
        .await
        .optional()?;
    Ok(found.is_some_and(|s| s.ssl))
}

pub(crate) fn pool_error(e: diesel_async::pooled_connection::deadpool::PoolError) -> diesel::result::Error {
    diesel::result::Error::QueryBuilderError(format!("no database connection: {e}").into())
}

#[cfg(test)]
mod said {
    use super::{Said, Uuid};

    #[test]
    fn what_reads_as_an_id_is_never_a_slug() {
        let (one, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let id = one.to_string();
        assert!(Said::of(&id).is(one, "acme") && !Said::of(&id).is(other, &id));
        assert!(Said::of("acme").is(one, "acme") && !Said::of("acme").is(one, "bread"));
    }
}

#[cfg(test)]
mod migrations {
    use super::{MIGRATIONS, sha256};

    const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations");

    /// Every migration is applied, in the order of its number, and none is left out.
    #[test]
    fn every_file_in_migrations_is_applied_in_order() {
        let mut files: Vec<String> = std::fs::read_dir(DIR)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter_map(|f| f.strip_suffix(".sql").map(str::to_owned))
            .collect();
        files.sort();
        let applied: Vec<&str> = MIGRATIONS.iter().map(|(name, _)| *name).collect();
        assert_eq!(files, applied, "MIGRATIONS in db.rs lists every file in migrations/, in order");
    }

    /// A committed migration is never edited. Databases that applied it would keep the old one, and the switchboard
    /// refuses to start on them. A change to the schema is a new migration, with a new line in `sha256sums`.
    #[test]
    fn no_committed_migration_has_changed() {
        let sums = std::fs::read_to_string(format!("{DIR}/sha256sums")).unwrap();
        let listed: Vec<(&str, &str)> = sums.lines().filter_map(|l| l.split_once("  ")).map(|(h, f)| (f, h)).collect();
        for (name, sql) in MIGRATIONS {
            let file = format!("{name}.sql");
            let hash: String = sha256(sql).iter().map(|b| format!("{b:02x}")).collect();
            match listed.iter().find(|(f, _)| *f == file) {
                None => panic!(
                    "migrations/{file} is new: add its line to migrations/sha256sums (`shasum -a 256 {file} >> sha256sums` in migrations/)"
                ),
                Some((_, h)) => assert_eq!(
                    *h, hash,
                    "migrations/{file} has changed. A committed migration is never edited: put it back (`git checkout migrations/{file}`) \
                     and make the change a new migration. Don't update its line in sha256sums."
                ),
            }
        }
        assert_eq!(
            listed.len(),
            MIGRATIONS.len(),
            "every line in migrations/sha256sums has its migration: none is ever removed"
        );
    }
}
