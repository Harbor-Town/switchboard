//! Bridges: a person's direct messages with the agents they own, carried to and from another app.
//!
//! A bridge is a program that is in the other app as a bot. The switchboard knows nothing of that app: it knows the
//! bridge by a token of its own, and each account there by whatever id the bridge gives for it (`outside`).
//!
//! For the org's people, with their own token:
//!
//!   POST /v1/bridges               make a bridge and get its token, once (an org admin)
//!   GET  /v1/bridges               the org's bridges, and the account I have linked on each
//!   POST /v1/bridges/{id}/remove   remove one for good: its token stops and its links end (an org admin)
//!   POST /v1/bridges/{id}/links    a code that links an account of mine, which works once and for minutes
//!   POST /v1/bridges/{id}/unlink   end my link, and withdraw a code of mine that is waiting
//!
//! For a bridge, with its token:
//!
//!   POST /v1/bridge/links          swap a code someone sent it for a link to the account that sent it
//!   POST /v1/bridge/unlink         end an account's link, when the account asks
//!   GET  /v1/bridge/agents?for=    who an account is, and the agents they own
//!   POST /v1/bridge/messages       say something as a linked person to an agent they own
//!   GET  /v1/bridge/events?after=N what was said between linked people and their own agents after N; `wait=S`
//!                                  holds the request open for up to S seconds until there is something
//!
//! A bridge reads and writes one kind of conversation: the direct one between a person linked on it and an agent
//! that person owns. Nothing of a group, and nothing between a person and someone else's agent, reaches it by any
//! of these, whatever it asks for. Nothing here waits on a bridge either: it reads the log after the fact, as any
//! client does, so a bridge that is slow or gone holds up no one.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use super::{Ctx, Reply, append, header_token, id, is_org_admin, key, may_ask, name};
use crate::{ApiError, App, Principal, Who, body, db, hash_token};

/// How many bridges an org can have at once.
const BRIDGES_EACH: i64 = 10;

/// How many minutes a code for linking an account works for, unless asked otherwise, and the most it can be asked to.
const LINK_MINUTES: i64 = 10;
const LINK_MINUTES_MAX: i64 = 60;

/// The longest a read of the events is held open, in seconds.
const WAIT_MAX: u64 = 30;

/// A bridge's token: 256 random bits after a prefix that says what it is, as a person's and a runner's have.
fn new_bridge_token() -> String {
    format!("harbor_b_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// A code for linking an account: 128 random bits, since a person may have to type it, after its own prefix.
fn new_link_code() -> String {
    format!("harbor_l_{}", Uuid::new_v4().simple())
}

/// The person calling, for a route that only a person uses.
fn person(p: Principal) -> Result<Uuid, ApiError> {
    match p.who {
        Who::Person(id) => Ok(id),
        Who::Runner(_) => Err(ApiError::new(403, "bridges are for the org's people, not its runners")),
    }
}

fn no_bridge(bridge: Uuid) -> ApiError {
    ApiError::new(404, format!("no bridge here has the id {bridge}"))
}

#[derive(Deserialize)]
pub(super) struct NewBridge {
    /// What the org calls it, such as the app it is for.
    name: String,
}

/// Make a bridge. Its token is in the answer, once: whoever runs the bridge program is given it.
pub(super) async fn make(State(app): Ctx, p: Principal, Json(b): Json<NewBridge>) -> Reply {
    let by = person(p)?;
    if !is_org_admin(&app, p).await? {
        return Err(ApiError::new(
            403,
            "a bridge is made by an admin of the org: it can post as anyone who links to it",
        ));
    }
    let bridge_name = name("name", &b.name)?;
    let token = new_bridge_token();
    let made = db::create_bridge(&app.pool, p.org, bridge_name, &hash_token(&token), by, BRIDGES_EACH).await;
    let made = match made {
        Ok(Some(made)) => made,
        Ok(None) => {
            return Err(ApiError::new(
                409,
                format!("this org already has {BRIDGES_EACH} bridges: remove one that is not used"),
            ));
        }
        Err(diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::UniqueViolation, _)) => {
            return Err(ApiError::new(
                409,
                format!("a bridge here is already called {bridge_name}: choose another name"),
            ));
        }
        Err(e) => return Err(e.into()),
    };
    let mut answer = json!(made);
    answer["token"] = json!(token);
    Ok(Json(answer))
}

/// The org's bridges, each with the caller's own link to it if they have one. Nobody is shown anyone else's.
pub(super) async fn list(State(app): Ctx, p: Principal) -> Reply {
    let me = person(p)?;
    let links = db::links_of(&app.pool, p.org, me).await?;
    let bridges: Vec<Value> = db::bridges(&app.pool, p.org)
        .await?
        .into_iter()
        .map(|b| {
            let mut listed = json!(b);
            if let Some(l) = links.iter().find(|l| l.bridge_id == b.id) {
                listed["link"] = json!({"outside": l.outside, "linked_at": l.linked_at});
            }
            listed
        })
        .collect();
    Ok(Json(json!({"bridges": bridges})))
}

pub(super) async fn remove(State(app): Ctx, p: Principal, Path(bridge): Path<String>) -> Reply {
    let bridge = id(&bridge)?;
    person(p)?;
    if !is_org_admin(&app, p).await? {
        return Err(ApiError::new(403, "a bridge is removed by an admin of the org"));
    }
    if !db::remove_bridge(&app.pool, p.org, bridge).await? {
        return Err(no_bridge(bridge));
    }
    Ok(Json(json!({"id": bridge, "removed": true})))
}

#[derive(Deserialize)]
pub(super) struct NewCode {
    /// How many minutes the code works for.
    minutes: Option<i64>,
}

/// Ask to link an account in the bridge's app to the caller. The code is in the answer, once: the caller sends it
/// to the bridge from the account they mean, and whichever account sends it first within its minutes is linked.
pub(super) async fn new_code(
    State(app): Ctx,
    p: Principal,
    Path(bridge): Path<String>,
    b: Option<Json<NewCode>>,
) -> Reply {
    let bridge = id(&bridge)?;
    let me = person(p)?;
    let minutes = match b.and_then(|b| b.minutes).unwrap_or(LINK_MINUTES) {
        m @ 1..=LINK_MINUTES_MAX => m as i32,
        m => return Err(ApiError::new(422, format!("a code lasts 1 to {LINK_MINUTES_MAX} minutes, not {m}"))),
    };
    let code = new_link_code();
    let expires_at = db::create_link_code(&app.pool, p.org, bridge, me, &hash_token(&code), minutes)
        .await?
        .ok_or(no_bridge(bridge))?;
    Ok(Json(json!({"bridge": bridge, "code": code, "expires_at": expires_at})))
}

/// End the caller's own link on a bridge, and withdraw a code of theirs that is waiting for it.
pub(super) async fn unlink(State(app): Ctx, p: Principal, Path(bridge): Path<String>) -> Reply {
    let bridge = id(&bridge)?;
    let me = person(p)?;
    if !db::unlink(&app.pool, p.org, bridge, db::Linked::Person(me)).await? {
        return Err(ApiError::new(404, format!("you have no link and no code waiting on the bridge {bridge}")));
    }
    Ok(Json(json!({"bridge": bridge, "unlinked": true})))
}

/// The bridge calling, by its token.
pub(super) struct Caller(db::Bridge);

impl FromRequestParts<Arc<App>> for Caller {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, ApiError> {
        let token =
            header_token(parts).ok_or(ApiError::new(401, "send a bridge's token: Authorization: Bearer <token>"))?;
        app.bridge(&token).await.map(Caller)
    }
}

/// An account's id as a bridge gave it: 1 to 200 bytes, and the bridge's own business otherwise. The database holds
/// the same rule.
fn outside(s: &str) -> Result<&str, ApiError> {
    if s.is_empty() || s.len() > 200 {
        return Err(ApiError::new(422, "an account's id is 1 to 200 bytes"));
    }
    Ok(s)
}

fn not_linked() -> ApiError {
    ApiError::new(404, "that account is linked to no one here")
}

/// Who an account is, and the agents they own, by handle: what a bridge shows them, and what they may address.
async fn linked(app: &App, bridge: &db::Bridge, outside: &str) -> Result<Option<(Arc<db::Actor>, Value)>, ApiError> {
    let org = bridge.organization_id;
    let Some(person) = db::linked_person(&app.pool, bridge.id, outside).await? else { return Ok(None) };
    let Some(person) = app.actor(org, person).await?.filter(|a| a.removed_at.is_none()) else { return Ok(None) };
    let directory = app.directory(org).await?;
    let mut agents: Vec<&Arc<db::Actor>> =
        directory.by_id.values().filter(|a| a.kind == "agent" && a.owner_id == Some(person.id)).collect();
    agents.sort_by(|a, b| a.handle.cmp(&b.handle));
    let agents: Vec<Value> =
        agents.into_iter().map(|a| json!({"id": a.id, "handle": a.handle, "name": a.name})).collect();
    let said = json!({
        "outside": outside,
        "person": {"id": person.id, "handle": person.handle, "name": person.name},
        "agents": agents,
    });
    Ok(Some((person, said)))
}

#[derive(Deserialize)]
pub(super) struct Swap {
    code: String,
    /// The account the code came from, by the app's own id for it.
    outside: String,
}

/// Swap a code that an account sent the bridge for a link between that account and whoever asked for the code. It
/// works once. The newest link wins: one the account had to someone else ends, and one the person had to another
/// account.
pub(super) async fn link(State(app): Ctx, Caller(bridge): Caller, Json(b): Json<Swap>) -> Reply {
    let account = outside(&b.outside)?;
    let no = || {
        ApiError::new(
            404,
            "no link is waiting with that code on this bridge: it was used, withdrawn or ran out; ask for a new one in Harbor",
        )
    };
    let shaped = b
        .code
        .strip_prefix("harbor_l_")
        .is_some_and(|hex| hex.len() == 32 && hex.bytes().all(|c| c.is_ascii_hexdigit()));
    if !shaped {
        return Err(no());
    }
    let org = bridge.organization_id;
    let made = {
        let (app, bridge, code, account) = (app.clone(), bridge.id, hash_token(&b.code), account.to_owned());
        // Runs to the end even if the caller hangs up, so that a code is never used and the link left half made.
        tokio::spawn(async move { db::link(&app.pool, org, bridge, &code, &account).await })
            .await
            .map_err(|e| ApiError::new(500, format!("linking stopped: {e}")))?
    };
    match made {
        Ok(Some(_)) => {}
        Ok(None) => return Err(no()),
        // Two codes swapped at once for one account, or by one person: one of them made its link, and this one's
        // code is still waiting.
        Err(diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::UniqueViolation, _)) => {
            return Err(ApiError::new(409, "another link was being made for that account: send the code again"));
        }
        Err(e) => return Err(e.into()),
    }
    let (_, said) = linked(&app, &bridge, account).await?.ok_or_else(not_linked)?;
    Ok(Json(said))
}

#[derive(Deserialize)]
pub(super) struct Account {
    #[serde(rename = "for")]
    for_: String,
}

/// End an account's link because the account asked the bridge to.
pub(super) async fn unlink_account(State(app): Ctx, Caller(bridge): Caller, Json(b): Json<Account>) -> Reply {
    let account = outside(&b.for_)?;
    if !db::unlink(&app.pool, bridge.organization_id, bridge.id, db::Linked::Outside(account)).await? {
        return Err(not_linked());
    }
    Ok(Json(json!({"outside": account, "unlinked": true})))
}

/// Who an account is and which agents they own. 404 for an account that is not linked.
pub(super) async fn agents(State(app): Ctx, Caller(bridge): Caller, Query(q): Query<Account>) -> Reply {
    let (_, said) = linked(&app, &bridge, outside(&q.for_)?).await?.ok_or_else(not_linked)?;
    Ok(Json(said))
}

#[derive(Deserialize)]
pub(super) struct Post {
    /// The account that said it, which must be linked.
    #[serde(rename = "for")]
    for_: String,
    /// The agent it is to, by id: one the linked person owns.
    to: String,
    text: String,
    /// The app's own id for the message, or any key the bridge sends again with every retry of it: it is stored once.
    key: String,
}

/// Say something as a linked person to an agent they own, in the direct conversation between the two. It is the
/// person's message in every way, opens a task on the agent as theirs would, and is marked with the bridge that
/// carried it (`via`).
///
/// Refused with 403 unless the account is linked on this bridge and the agent is the linked person's own: a bridge
/// posts in no group, to no person and to no one else's agent. The refusal is the same whichever of those it was.
pub(super) async fn post(State(app): Ctx, Caller(bridge): Caller, Json(m): Json<Post>) -> Reply {
    let org = bridge.organization_id;
    let account = outside(&m.for_)?;
    let to = id(&m.to)?;
    if m.key.is_empty() || m.key.len() > 150 {
        return Err(ApiError::new(422, "a key is 1 to 150 bytes"));
    }
    // Under the bridge's own name, so it can never be a key the person's own client made up.
    let idempotency_key = key("a key", Some(format!("bridge:{}:{}", bridge.id, m.key)))?;
    let refused =
        || ApiError::new(403, "a bridge posts only for an account linked on it, and only to an agent that person owns");
    let Some((from, _)) = linked(&app, &bridge, account).await? else { return Err(refused()) };
    let agent = app.actor(org, to).await?.filter(|a| a.kind == "agent" && a.owner_id == Some(from.id));
    let Some(agent) = agent else { return Err(refused()) };
    let first = async |app: &App| match &idempotency_key {
        Some(k) => db::event_by_idempotency_key(&app.pool, org, from.id, k).await.map_err(ApiError::from),
        None => Ok(None),
    };
    if let Err(no) = may_ask(&app, org, &from, None, std::iter::once(&agent)).await {
        return first(&app).await?.map(|e| Json(json!(e))).ok_or(no);
    }
    let conversation = app.dm(org, from.id, agent.id).await?;
    let task = Uuid::now_v7();
    let body = body::json(body::Message {
        text: m.text,
        to: vec![agent.id],
        opens: vec![body::Opens { task, assignee: agent.id }],
        closes: None,
        stopped: false,
        failed: false,
        via: Some(body::Via { bridge: bridge.id }),
    });
    let a = db::Append {
        org,
        actor: from.id,
        kind: "message",
        conversation: Some(conversation),
        task: None,
        mv: None,
        open: vec![(task, agent.id)],
        idempotency_key: idempotency_key.clone(),
        body,
    };
    match append(&app, org, a).await {
        Ok(e) => Ok(Json(json!(e))),
        // The app delivered the message again, or the first answer was lost: give the first answer.
        Err(e) => first(&app).await?.map(|e| Json(json!(e))).ok_or(e),
    }
}

#[derive(Deserialize)]
pub(super) struct EventsQuery {
    /// Without it nothing is read: the answer is only where the log is now, to start from.
    after: Option<i64>,
    limit: Option<i64>,
    /// Seconds to hold the request open while there is nothing to give.
    wait: Option<u64>,
}

/// What a bridge reads of the log (see `db::bridge_events` for the rule), each event with the account it is for and
/// the agent it is with. `seq` in the answer is how far this read: the `after` of the next.
///
/// With `wait`, an answer that would be empty is held until there is something to give or the seconds are up. It
/// is how a bridge follows the log without a stream of its own.
pub(super) async fn events(State(app): Ctx, Caller(bridge): Caller, Query(q): Query<EventsQuery>) -> Reply {
    let org = bridge.organization_id;
    let Some(mut after) = q.after else {
        return Ok(Json(json!({"events": [], "seq": db::org_seq(&app.pool, org).await?})));
    };
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(q.wait.unwrap_or(0).min(WAIT_MAX));
    // Listened to from before the first read, so that what is stored after it is heard of.
    let mut live = match q.wait {
        Some(1..) => Some(app.hub.org(org).await?.tx.subscribe()),
        _ => None,
    };
    loop {
        // An org's events commit in seq order, so everything up to the org's seq as it is now can be read now.
        let upto = db::org_seq(&app.pool, org).await?.max(after);
        let rows = db::bridge_events(&app.pool, org, bridge.id, after, upto, limit).await?;
        let seq = if rows.len() as i64 == limit { rows.last().map_or(upto, |r| r.seq) } else { upto };
        let Some(live) = live.as_mut().filter(|_| rows.is_empty()) else {
            let events: Vec<Value> = rows
                .iter()
                .map(|r| {
                    let mut e = json!(r.event());
                    e["for"] = json!(r.outside);
                    e["person"] = json!(r.person);
                    e["agent"] = json!({"id": r.agent, "handle": r.agent_handle, "name": r.agent_name});
                    e
                })
                .collect();
            return Ok(Json(json!({"events": events, "seq": seq})));
        };
        // Nothing up to here is for this bridge, so the next read starts from here.
        after = seq;
        loop {
            match tokio::time::timeout_at(deadline, live.recv()).await {
                Err(_) | Ok(Err(RecvError::Closed)) => return Ok(Json(json!({"events": [], "seq": after}))),
                // Something was stored in a conversation, or more went by than was kept: read again.
                Ok(Ok(frame)) if frame.seq > after && frame.conversation.is_some() => break,
                Ok(Err(RecvError::Lagged(_))) => break,
                Ok(Ok(_)) => {}
            }
        }
        // One read covers everything stored by now, however many frames said so.
        *live = live.resubscribe();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bridges_token_and_a_links_code_say_what_they_are() {
        let (token, code) = (new_bridge_token(), new_link_code());
        assert!(token.starts_with("harbor_b_") && token.len() == 9 + 64, "{token}");
        assert!(code.starts_with("harbor_l_") && code.len() == 9 + 32, "{code}");
    }

    #[test]
    fn an_accounts_id_is_one_to_two_hundred_bytes() {
        assert!(outside("").is_err());
        assert!(outside("U024BE7LH").is_ok());
        assert!(outside(&"x".repeat(200)).is_ok());
        assert!(outside(&"x".repeat(201)).is_err());
    }
}
