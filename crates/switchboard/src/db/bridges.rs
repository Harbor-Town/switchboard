//! Bridges and links (migrations/0008_bridge.sql): which program may carry a person's direct messages with their own
//! agents to and from another app, and which account there is which person here.

use chrono::{DateTime, Utc};
use diesel::dsl::IntervalDsl;
use diesel::prelude::*;
use diesel::sql_types as st;
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::{Event, Pool, Stop, Who, bridge, bridge_link, hold, organization, pool_error};

/// A bridge as its org sees it. Its token is never stored, so it is never shown again.
#[derive(Queryable, Selectable, Serialize, Clone, Debug)]
#[diesel(table_name = bridge)]
pub struct Bridge {
    pub id: Uuid,
    #[serde(skip)]
    pub organization_id: Uuid,
    pub name: String,
    pub created_by: Uuid,
    pub created_at: DateTime<Utc>,
}

/// Make a bridge called `name`, whose token has this hash, unless the org has `at_most` already: None then. A name
/// another bridge of the org has is a unique violation.
pub async fn create_bridge(
    pool: &Pool,
    org: Uuid,
    name: &str,
    token_hash: &[u8],
    by: Uuid,
    at_most: i64,
) -> Result<Option<Bridge>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        // The org's row is held, so that the count holds for all that its admins ask for at once.
        organization::table.find(org).select(organization::id).for_update().first::<Uuid>(c).await?;
        let there: i64 = bridge::table
            .filter(bridge::organization_id.eq(org))
            .filter(bridge::removed_at.is_null())
            .count()
            .get_result(c)
            .await?;
        if there >= at_most {
            return Ok(None);
        }
        diesel::insert_into(bridge::table)
            .values((
                bridge::id.eq(Uuid::now_v7()),
                bridge::organization_id.eq(org),
                bridge::name.eq(name),
                bridge::token_hash.eq(token_hash),
                bridge::created_by.eq(by),
            ))
            .returning(Bridge::as_returning())
            .get_result(c)
            .await
            .map(Some)
    })
    .await
}

/// The org's bridges, oldest first.
pub async fn bridges(pool: &Pool, org: Uuid) -> Result<Vec<Bridge>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    bridge::table
        .filter(bridge::organization_id.eq(org))
        .filter(bridge::removed_at.is_null())
        .order(bridge::id)
        .select(Bridge::as_select())
        .load(&mut c)
        .await
}

/// The bridge whose token has this hash, unless it was removed.
pub async fn bridge_by_hash(pool: &Pool, token_hash: &[u8]) -> Result<Option<Bridge>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    bridge::table
        .filter(bridge::token_hash.eq(token_hash))
        .filter(bridge::removed_at.is_null())
        .select(Bridge::as_select())
        .first(&mut c)
        .await
        .optional()
}

/// Remove a bridge for good: its token stops working, its links end and its codes are withdrawn. False if the org
/// has no such bridge.
pub async fn remove_bridge(pool: &Pool, org: Uuid, id: Uuid) -> Result<bool, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        let it = bridge::table
            .filter(bridge::organization_id.eq(org))
            .filter(bridge::id.eq(id))
            .filter(bridge::removed_at.is_null());
        if diesel::update(it).set(bridge::removed_at.eq(diesel::dsl::now)).execute(c).await? == 0 {
            return Ok(false);
        }
        let of_it =
            bridge_link::table.filter(bridge_link::organization_id.eq(org)).filter(bridge_link::bridge_id.eq(id));
        diesel::delete(of_it.filter(bridge_link::linked_at.is_null())).execute(c).await?;
        diesel::update(of_it.filter(bridge_link::unlinked_at.is_null()))
            .set(bridge_link::unlinked_at.eq(diesel::dsl::now))
            .execute(c)
            .await?;
        Ok(true)
    })
    .await
}

/// A link that holds: which account in the bridge's app is which person.
#[derive(Queryable, Selectable, Serialize, Clone, Debug)]
#[diesel(table_name = bridge_link)]
pub struct Link {
    #[serde(rename = "bridge")]
    pub bridge_id: Uuid,
    #[serde(rename = "person")]
    pub person_id: Uuid,
    /// The app's own id for the account. Only a link that holds is ever read, and it has one.
    pub outside: Option<String>,
    pub linked_at: Option<DateTime<Utc>>,
}

/// Keep a code with which `person` links an account on this bridge, good for `minutes`. It takes the place of any
/// code of theirs for the bridge that is still waiting. Gives when it runs out, or None if the org has no such bridge.
///
/// The person's row is held, and the code is kept only while they are in the org: `end_links_of` runs with the same
/// row held, so no code is made beside a removal and left working after it.
pub async fn create_link_code(
    pool: &Pool,
    org: Uuid,
    bridge: Uuid,
    person: Uuid,
    code_hash: &[u8],
    minutes: i32,
) -> Result<Option<DateTime<Utc>>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    c.transaction(async |c| {
        if hold(c, org, Who::Person(person)).await? != Some(None) {
            return Ok(None);
        }
        let there = bridge::table
            .filter(bridge::organization_id.eq(org))
            .filter(bridge::id.eq(bridge))
            .filter(bridge::removed_at.is_null())
            .select(bridge::id)
            .for_key_share()
            .first::<Uuid>(c)
            .await
            .optional()?;
        if there.is_none() {
            return Ok(None);
        }
        // Codes of the org that ran out a day ago or more are of no use to anyone.
        let old = bridge_link::table
            .filter(bridge_link::organization_id.eq(org))
            .filter(bridge_link::linked_at.is_null())
            .filter(bridge_link::expires_at.lt(Utc::now() - chrono::Duration::days(1)));
        diesel::delete(old).execute(c).await?;
        let earlier = bridge_link::table
            .filter(bridge_link::bridge_id.eq(bridge))
            .filter(bridge_link::person_id.eq(person))
            .filter(bridge_link::linked_at.is_null());
        diesel::delete(earlier).execute(c).await?;
        diesel::insert_into(bridge_link::table)
            .values((
                bridge_link::id.eq(Uuid::now_v7()),
                bridge_link::organization_id.eq(org),
                bridge_link::bridge_id.eq(bridge),
                bridge_link::person_id.eq(person),
                bridge_link::code_hash.eq(code_hash),
                // By the database's clock, which is the one that says when it has run out.
                bridge_link::expires_at
                    .eq(diesel::dsl::sql::<st::Timestamptz>("now() + ").bind::<st::Interval, _>(minutes.minutes())),
            ))
            .returning(bridge_link::expires_at)
            .get_result(c)
            .await
            .map(Some)
    })
    .await
}

/// Swap a code for a link between the account `outside` and the person who asked for the code. None if no code of
/// this bridge with this hash is waiting: it was never one, was used, ran out or was withdrawn.
///
/// The newest link wins, both ways: a link the account had to someone else ends here, and so does one the person
/// had to another account. All of it happens or none, and a code is used by exactly one request.
pub async fn link(
    pool: &Pool,
    org: Uuid,
    bridge: Uuid,
    code_hash: &[u8],
    outside: &str,
) -> Result<Option<Link>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let done = c
        .transaction(async |c| {
            let waiting = || {
                bridge_link::table
                    .filter(bridge_link::organization_id.eq(org))
                    .filter(bridge_link::bridge_id.eq(bridge))
                    .filter(bridge_link::code_hash.eq(code_hash))
                    .filter(bridge_link::linked_at.is_null())
                    .filter(bridge_link::expires_at.gt(diesel::dsl::now))
            };
            let found: Option<Uuid> = waiting().select(bridge_link::person_id).first(c).await.optional()?;
            let Some(person) = found else { return Err(Stop::With(())) };
            // Whether it is still waiting is asked only with the person's row held: of two requests with one code
            // the second waits here and then finds it used, and a person removed meanwhile has no code left.
            if hold(c, org, Who::Person(person)).await? != Some(None) {
                return Err(Stop::With(()));
            }
            let id: Option<Uuid> = waiting().select(bridge_link::id).for_update().first(c).await.optional()?;
            let Some(id) = id else { return Err(Stop::With(())) };
            let before = bridge_link::table
                .filter(bridge_link::bridge_id.eq(bridge))
                .filter(bridge_link::linked_at.is_not_null())
                .filter(bridge_link::unlinked_at.is_null())
                .filter(bridge_link::outside.eq(outside).or(bridge_link::person_id.eq(person)));
            diesel::update(before).set(bridge_link::unlinked_at.eq(diesel::dsl::now)).execute(c).await?;
            // Where the log is, with the org's row held as an event's writer holds it: every event above this is
            // stored after the link is, and every one up to it was stored before.
            let seq: i64 = organization::table.find(org).select(organization::last_seq).for_update().first(c).await?;
            let made = diesel::update(bridge_link::table.filter(bridge_link::id.eq(id)))
                .set((
                    bridge_link::outside.eq(outside),
                    bridge_link::linked_at.eq(diesel::dsl::now),
                    bridge_link::linked_seq.eq(seq),
                ))
                .returning(Link::as_returning())
                .get_result(c)
                .await?;
            Ok(made)
        })
        .await;
    match done {
        Ok(made) => Ok(Some(made)),
        Err(Stop::With(())) => Ok(None),
        Err(Stop::Db(e)) => Err(e),
    }
}

/// Whose link to end: the person's own, or the one an account has.
pub enum Linked<'a> {
    Person(Uuid),
    Outside(&'a str),
}

/// End a link on this bridge, and withdraw a code of the person's that is waiting for it. False if there was
/// neither.
pub async fn unlink(pool: &Pool, org: Uuid, bridge: Uuid, whose: Linked<'_>) -> Result<bool, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    let of_it =
        || bridge_link::table.filter(bridge_link::organization_id.eq(org)).filter(bridge_link::bridge_id.eq(bridge));
    let holds = || of_it().filter(bridge_link::linked_at.is_not_null()).filter(bridge_link::unlinked_at.is_null());
    let ended = match whose {
        Linked::Person(person) => {
            let waiting = of_it().filter(bridge_link::person_id.eq(person)).filter(bridge_link::linked_at.is_null());
            let withdrawn = diesel::delete(waiting).execute(&mut c).await?;
            withdrawn
                + diesel::update(holds().filter(bridge_link::person_id.eq(person)))
                    .set(bridge_link::unlinked_at.eq(diesel::dsl::now))
                    .execute(&mut c)
                    .await?
        }
        Linked::Outside(outside) => {
            diesel::update(holds().filter(bridge_link::outside.eq(outside)))
                .set(bridge_link::unlinked_at.eq(diesel::dsl::now))
                .execute(&mut c)
                .await?
        }
    };
    Ok(ended > 0)
}

/// End every link of a person's and withdraw the codes they have waiting: a link lets a bridge post as them, so it
/// ends when their tokens all do, and when they are removed. Called with their row held.
pub(super) async fn end_links_of(
    c: &mut AsyncPgConnection,
    org: Uuid,
    person: Uuid,
) -> Result<(), diesel::result::Error> {
    let theirs =
        || bridge_link::table.filter(bridge_link::organization_id.eq(org)).filter(bridge_link::person_id.eq(person));
    diesel::delete(theirs().filter(bridge_link::linked_at.is_null())).execute(c).await?;
    diesel::update(theirs().filter(bridge_link::unlinked_at.is_null()))
        .set(bridge_link::unlinked_at.eq(diesel::dsl::now))
        .execute(c)
        .await?;
    Ok(())
}

/// The person this account is on this bridge, if a link says so.
pub async fn linked_person(pool: &Pool, bridge: Uuid, outside: &str) -> Result<Option<Uuid>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    bridge_link::table
        .filter(bridge_link::bridge_id.eq(bridge))
        .filter(bridge_link::outside.eq(outside))
        .filter(bridge_link::unlinked_at.is_null())
        .select(bridge_link::person_id)
        .first(&mut c)
        .await
        .optional()
}

/// The links this person has that hold, one for each bridge at most.
pub async fn links_of(pool: &Pool, org: Uuid, person: Uuid) -> Result<Vec<Link>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    bridge_link::table
        .filter(bridge_link::organization_id.eq(org))
        .filter(bridge_link::person_id.eq(person))
        .filter(bridge_link::linked_at.is_not_null())
        .filter(bridge_link::unlinked_at.is_null())
        .select(Link::as_select())
        .load(&mut c)
        .await
}

/// An event as a bridge reads it: the event, and whose direct conversation it is in.
#[derive(QueryableByName, Debug)]
pub struct Carried {
    #[diesel(sql_type = st::BigInt)]
    pub seq: i64,
    #[diesel(sql_type = st::Text)]
    pub kind: String,
    #[diesel(sql_type = st::Uuid)]
    pub conversation_id: Uuid,
    #[diesel(sql_type = st::Uuid)]
    pub actor_id: Uuid,
    #[diesel(sql_type = st::Nullable<st::Uuid>)]
    pub task_id: Option<Uuid>,
    #[diesel(sql_type = st::Jsonb)]
    pub body: Value,
    #[diesel(sql_type = st::Timestamptz)]
    pub created_at: DateTime<Utc>,
    /// The account the person is in the bridge's app, the person, and the agent of theirs it is with.
    #[diesel(sql_type = st::Text)]
    pub outside: String,
    #[diesel(sql_type = st::Uuid)]
    pub person: Uuid,
    #[diesel(sql_type = st::Uuid)]
    pub agent: Uuid,
    #[diesel(sql_type = st::Text)]
    pub agent_handle: String,
    #[diesel(sql_type = st::Text)]
    pub agent_name: String,
}

impl Carried {
    pub fn event(&self) -> Event {
        Event {
            seq: self.seq,
            kind: self.kind.clone(),
            conversation_id: Some(self.conversation_id),
            actor_id: self.actor_id,
            task_id: self.task_id,
            body: self.body.clone(),
            created_at: self.created_at,
        }
    }
}

/// The one rule for what a bridge reads: up to `limit` events after `after` and up to `upto`, in order, that are a
/// message or the start of a turn, in the direct conversation between a person a link of this bridge holds for and an
/// agent that person owns, and stored since the link was made.
///
/// Nothing of a group is here, nothing between a person and an agent of someone else's, and nothing said before the
/// account was linked or after it was unlinked.
pub async fn bridge_events(
    pool: &Pool,
    org: Uuid,
    bridge: Uuid,
    after: i64,
    upto: i64,
    limit: i64,
) -> Result<Vec<Carried>, diesel::result::Error> {
    let mut c = pool.get().await.map_err(pool_error)?;
    diesel::sql_query(
        "SELECT e.seq, e.kind, e.conversation_id, e.actor_id, e.task_id, e.body, e.created_at,
                l.outside, l.person_id AS person, a.id AS agent, a.handle AS agent_handle, a.name AS agent_name
         FROM event e
         JOIN conversation c ON c.id = e.conversation_id AND c.kind = 'dm'
         JOIN bridge_link l ON l.bridge_id = $2 AND l.linked_at IS NOT NULL AND l.unlinked_at IS NULL
              AND l.person_id IN (c.dm_low_id, c.dm_high_id) AND l.linked_seq < e.seq
         JOIN actor p ON p.id = l.person_id AND p.removed_at IS NULL
         JOIN actor a ON a.id = CASE WHEN c.dm_low_id = l.person_id THEN c.dm_high_id ELSE c.dm_low_id END
              AND a.kind = 'agent' AND a.owner_id = l.person_id
         WHERE e.organization_id = $1 AND e.seq > $3 AND e.seq <= $4 AND e.kind IN ('message', 'task.started')
         ORDER BY e.seq LIMIT $5",
    )
    .bind::<st::Uuid, _>(org)
    .bind::<st::Uuid, _>(bridge)
    .bind::<st::BigInt, _>(after)
    .bind::<st::BigInt, _>(upto)
    .bind::<st::BigInt, _>(limit)
    .load(&mut c)
    .await
}
