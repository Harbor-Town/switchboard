//! The audit log: who changed who can get in and what they may do, when, from where, and whether it was let
//! (migrations/0009_audit.sql says what a row holds, and PROTOCOL.md lists the actions).
//!
//! An entry is written by `record`, inside the transaction that makes the change and as the last thing it does, so
//! there is no change without its entry. What was refused has no transaction of its own, so `refused` writes it
//! alone.
//!
//! Who is asking and from where is the same for everything one request does, so it is kept for the request
//! (`scope`) and read here, where an entry is written. Nothing that changes the database has to be handed it. What
//! runs outside any request, such as a command on the server's machine, is the operator's doing.

use std::future::Future;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use diesel::QueryableByName;
use diesel::sql_types as st;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use serde_json::{Value, json};
use tracing::Instrument as _;
use uuid::Uuid;

use crate::db::{Pool, Who};

/// Who an entry says did it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// A command run on the server's machine: no request was made.
    Operator,
    /// A request with no token that was checked, as at sign-in.
    Nobody,
    /// Whoever holds the server's admin token.
    ServerAdmin,
    /// A person or a runner of the org, and the token they came with.
    Holder(Who, Uuid),
}

/// What is the same for everything one request does.
struct Cause {
    from: IpAddr,
    client: String,
    request: Uuid,
    by: Mutex<By>,
}

tokio::task_local! {
    static CAUSE: Arc<Cause>;
}

/// Run a request's work so that what it records says where it came from, what sent it and the id it is answered
/// with. Who it is from is said by `by`, once its token has been checked.
pub async fn scope<F: Future>(from: IpAddr, client: &str, request: Uuid, work: F) -> F::Output {
    let client = client.chars().filter(|c| !c.is_control()).take(200).collect();
    CAUSE.scope(Arc::new(Cause { from, client, request, by: Mutex::new(By::Nobody) }), work).await
}

/// `tokio::spawn`, for work a request starts and that must end even if the caller hangs up: what it records and
/// what it logs still say whose request it was.
pub fn spawn<F>(work: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match CAUSE.try_with(Arc::clone) {
        Ok(cause) => tokio::spawn(CAUSE.scope(cause, work).in_current_span()),
        Err(_) => tokio::spawn(work.in_current_span()),
    }
}

/// This request is from them. Outside a request this does nothing.
pub fn by(who: By) {
    let _ = CAUSE.try_with(|c| *c.by.lock().unwrap() = who);
}

/// One thing that happened. `detail` is what is particular to the action: never a secret, never what was said.
pub struct Entry<'a> {
    /// The org it happened in. None for what happened to the server itself.
    pub org: Option<Uuid>,
    pub action: &'a str,
    /// What it was done to: its kind, its id if it has one, and what it is called now. For a person, an agent, a
    /// runner or an org, an empty name is filled in with its handle, name or slug.
    pub target: Option<(&'a str, Option<Uuid>, &'a str)>,
    pub detail: Value,
}

const INSERT: &str = "
WITH head AS (
    INSERT INTO audit_head (id, seq) VALUES ($1, 1)
    ON CONFLICT (id) DO UPDATE SET seq = audit_head.seq + 1
    RETURNING seq
)
INSERT INTO audit (organization_id, seq, action, outcome, actor_kind, actor_id, actor_name, token_id,
                   target_kind, target_id, target_name, ip, client, request_id, detail)
SELECT $1, head.seq, $2, $3, $4, $5,
       coalesce(CASE $4 WHEN 'person' THEN (SELECT handle FROM actor WHERE id = $5)
                        WHEN 'runner' THEN (SELECT name FROM runner WHERE id = $5) END, ''),
       $6, $7, $8,
       coalesce(nullif($9, ''),
                CASE WHEN $7 IN ('person', 'agent', 'actor') THEN (SELECT handle FROM actor WHERE id = $8)
                     WHEN $7 = 'runner' THEN (SELECT name FROM runner WHERE id = $8)
                     WHEN $7 = 'org' THEN (SELECT slug FROM organization WHERE id = $8) END, ''),
       $10::inet, $11, $12, $13
FROM head";

async fn write(c: &mut AsyncPgConnection, e: Entry<'_>, outcome: &str) -> Result<(), diesel::result::Error> {
    let (by, from, client, request) = CAUSE
        .try_with(|c| (*c.by.lock().unwrap(), Some(c.from.to_string()), c.client.clone(), Some(c.request)))
        .unwrap_or((By::Operator, None, String::new(), None));
    let (kind, id, token) = match by {
        By::Operator => ("operator", None, None),
        By::Nobody => ("nobody", None, None),
        By::ServerAdmin => ("server_admin", None, None),
        By::Holder(Who::Person(id), token) => ("person", Some(id), Some(token)),
        By::Holder(Who::Runner(id), token) => ("runner", Some(id), Some(token)),
    };
    let (target_kind, target_id, target_name) = match e.target {
        Some((kind, id, name)) => (Some(kind), id, name),
        None => (None, None, ""),
    };
    diesel::sql_query(INSERT)
        .bind::<st::Uuid, _>(e.org.unwrap_or(Uuid::nil()))
        .bind::<st::Text, _>(e.action)
        .bind::<st::Text, _>(outcome)
        .bind::<st::Text, _>(kind)
        .bind::<st::Nullable<st::Uuid>, _>(id)
        .bind::<st::Nullable<st::Uuid>, _>(token)
        .bind::<st::Nullable<st::Text>, _>(target_kind)
        .bind::<st::Nullable<st::Uuid>, _>(target_id)
        .bind::<st::Text, _>(target_name)
        .bind::<st::Nullable<st::Text>, _>(from)
        .bind::<st::Text, _>(client)
        .bind::<st::Nullable<st::Uuid>, _>(request)
        .bind::<st::Jsonb, _>(e.detail)
        .execute(c)
        .await?;
    Ok(())
}

/// Write what was done. Call it in the transaction that did it, as the last thing: the org's place in the log is
/// held from here until the transaction ends, and nothing else should be waited for while it is.
pub async fn record(c: &mut AsyncPgConnection, e: Entry<'_>) -> Result<(), diesel::result::Error> {
    write(c, e, "ok").await
}

/// Write what was asked for and not done. A log that cannot be written does not turn a refusal into an error: the
/// caller is still refused, and the server's own log says the entry is missing.
pub async fn refused(pool: &Pool, e: Entry<'_>) {
    let action = e.action.to_owned();
    let wrote = async {
        let mut c = pool.get().await.map_err(|e| e.to_string())?;
        write(&mut c, e, "refused").await.map_err(|e| e.to_string())
    };
    if let Err(e) = wrote.await {
        tracing::error!("the audit log has no entry for a refused {action}: {e}");
    }
}

/// An entry as it is read.
#[derive(QueryableByName)]
struct Row {
    #[diesel(sql_type = st::Uuid)]
    id: Uuid,
    #[diesel(sql_type = st::Uuid)]
    organization_id: Uuid,
    #[diesel(sql_type = st::BigInt)]
    seq: i64,
    #[diesel(sql_type = st::Timestamptz)]
    at: DateTime<Utc>,
    #[diesel(sql_type = st::Text)]
    action: String,
    #[diesel(sql_type = st::Text)]
    outcome: String,
    #[diesel(sql_type = st::Text)]
    actor_kind: String,
    #[diesel(sql_type = st::Nullable<st::Uuid>)]
    actor_id: Option<Uuid>,
    #[diesel(sql_type = st::Text)]
    actor_name: String,
    #[diesel(sql_type = st::Nullable<st::Uuid>)]
    token_id: Option<Uuid>,
    #[diesel(sql_type = st::Nullable<st::Text>)]
    target_kind: Option<String>,
    #[diesel(sql_type = st::Nullable<st::Uuid>)]
    target_id: Option<Uuid>,
    #[diesel(sql_type = st::Text)]
    target_name: String,
    #[diesel(sql_type = st::Nullable<st::Text>)]
    ip: Option<String>,
    #[diesel(sql_type = st::Text)]
    client: String,
    #[diesel(sql_type = st::Nullable<st::Uuid>)]
    request_id: Option<Uuid>,
    #[diesel(sql_type = st::Jsonb)]
    detail: Value,
}

impl Row {
    fn json(self) -> Value {
        json!({
            "seq": self.seq,
            "at": self.at,
            "action": self.action,
            "outcome": self.outcome,
            "by": {"kind": self.actor_kind, "id": self.actor_id, "name": self.actor_name, "token": self.token_id},
            "target": self.target_kind.map(|kind| json!({"kind": kind, "id": self.target_id, "name": self.target_name})),
            "from": self.ip,
            "client": self.client,
            "request": self.request_id,
            "detail": self.detail,
        })
    }
}

impl Row {
    /// An entry as it is sent out of the server (src/audit_out.rs): a line shaped as the server's JSON log lines
    /// are, so whatever reads those reads this, with the entry under `audit`. There it also has its own id, which
    /// is the same however often it is sent, and its org, null for the server's own.
    fn line(self) -> (i64, Value) {
        let (id, org, seq) = (self.id, self.organization_id, self.seq);
        let (at, action) = (self.at, self.action.clone());
        let mut entry = self.json();
        entry["id"] = json!(id);
        entry["org"] = if org.is_nil() { Value::Null } else { json!(org) };
        let line = json!({
            "timestamp": at,
            "level": "INFO",
            "target": "audit",
            "service": "switchboard",
            "message": action,
            "audit": entry,
        });
        (seq, line)
    }
}

const COLUMNS: &str = "id, organization_id, seq, at, action, outcome, actor_kind, actor_id, actor_name, token_id, \
                       target_kind, target_id, target_name, host(ip) AS ip, client, request_id, detail";

/// An org's entries after `seq`, oldest first, each with its number and as the line it is sent out as.
pub async fn lines_after(
    c: &mut AsyncPgConnection,
    org: Uuid,
    seq: i64,
    limit: i64,
) -> Result<Vec<(i64, Value)>, diesel::result::Error> {
    let rows: Vec<Row> = diesel::sql_query(format!(
        "SELECT {COLUMNS} FROM audit WHERE organization_id = $1 AND seq > $2 ORDER BY seq LIMIT $3"
    ))
    .bind::<st::Uuid, _>(org)
    .bind::<st::BigInt, _>(seq)
    .bind::<st::BigInt, _>(limit)
    .load(c)
    .await?;
    Ok(rows.into_iter().map(Row::line).collect())
}

/// How many entries an export reads at a time.
const EXPORT_PAGE: i64 = 1000;

/// Every org's entries and the server's own, as the lines they are sent out as: all that are kept, or those of one
/// day (UTC). In each org's order, one org after another. Each is handed to `each` as it is read, a page at a time,
/// so that a long log is never held whole.
pub async fn export(
    pool: &Pool,
    day: Option<chrono::NaiveDate>,
    mut each: impl FnMut(Value),
) -> Result<(), diesel::result::Error> {
    let mut c = pool.get().await.map_err(crate::db::pool_error)?;
    let mut after: Option<(Uuid, i64)> = None;
    loop {
        let rows: Vec<Row> = diesel::sql_query(format!(
            "SELECT {COLUMNS} FROM audit WHERE ($1::date IS NULL OR (at >= $1::date::timestamp AT TIME ZONE 'UTC' \
             AND at < ($1::date + 1)::timestamp AT TIME ZONE 'UTC')) \
             AND ($2::uuid IS NULL OR (organization_id, seq) > ($2, $3)) ORDER BY organization_id, seq LIMIT $4"
        ))
        .bind::<st::Nullable<st::Date>, _>(day)
        .bind::<st::Nullable<st::Uuid>, _>(after.map(|(org, _)| org))
        .bind::<st::Nullable<st::BigInt>, _>(after.map(|(_, seq)| seq))
        .bind::<st::BigInt, _>(EXPORT_PAGE)
        .load(&mut c)
        .await?;
        let Some(last) = rows.last() else { return Ok(()) };
        after = Some((last.organization_id, last.seq));
        let full = rows.len() as i64 == EXPORT_PAGE;
        rows.into_iter().for_each(|row| each(row.line().1));
        if !full {
            return Ok(());
        }
    }
}

/// Which entries to read.
pub enum Page {
    /// The newest, or the newest before this one: for reading back through the log.
    Before(Option<i64>),
    /// Those after this one, oldest first: for following the log from where a reader left off.
    After(i64),
}

/// An org's entries, or the server's own for None, at most `limit` of them, and only this `action` if one is named.
pub async fn read(
    pool: &Pool,
    org: Option<Uuid>,
    page: Page,
    action: Option<&str>,
    limit: i64,
) -> Result<Vec<Value>, diesel::result::Error> {
    let (which, from) = match page {
        Page::Before(seq) => ("seq < $2 ORDER BY seq DESC", seq.unwrap_or(i64::MAX)),
        Page::After(seq) => ("seq > $2 ORDER BY seq", seq),
    };
    let sql = format!(
        "SELECT {COLUMNS} FROM audit WHERE organization_id = $1 AND ($3::text IS NULL OR action = $3) AND {which} LIMIT $4"
    );
    let mut c = pool.get().await.map_err(crate::db::pool_error)?;
    let rows: Vec<Row> = diesel::sql_query(sql)
        .bind::<st::Uuid, _>(org.unwrap_or(Uuid::nil()))
        .bind::<st::BigInt, _>(from)
        .bind::<st::Nullable<st::Text>, _>(action)
        .bind::<st::BigInt, _>(limit)
        .load(&mut c)
        .await?;
    Ok(rows.into_iter().map(Row::json).collect())
}
