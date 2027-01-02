//! The public API. Everything a client, a runner or a closed-source service does goes through these routes.
//!
//!   POST /v1/messages              say something; opens a task for each agent addressed, or closes one as its reply
//!   POST /v1/tasks/{id}/start      the assignee's harness began the turn
//!   POST /v1/tasks/{id}/answer     answer what its turn asks before it goes on (the owner of the computer it runs on)
//!   POST /v1/tasks/{id}/steps      one step of the turn (stored)
//!   POST /v1/tasks/{id}/deltas     a piece of the reply as it is typed (pushed, never stored)
//!   POST /v1/tasks/{id}/stop       ask the assignee to stop the turn; anyone in the org can
//!   GET  /v1/tasks?assignee=id     an actor's open tasks: its inbox; without `assignee`, those in my conversations
//!   GET  /v1/events?after=N        what I may read of the log after N, over plain HTTP; `conversation=id` for one
//!                                  conversation's, and with it `before=N` for the newest before N
//!   GET  /v1/stream?after=N        the same, then live, over a WebSocket
//!   GET  /v1/version               this server's build and the protocol it speaks (no token)
//!   GET  /v1/me, /v1/directory     who am I, who is in my org
//!   GET  /v1/runners               my org's runners, whose each is, and whether each is here now
//!   POST /v1/runners               make a runner of my own, for a machine of mine; gives its first token
//!   POST /v1/runners/{id}/remove   remove a runner for good and revoke its tokens (its owner, or an org admin)
//!   POST /v1/enrolments            a code for adding a machine of mine, which works once and for minutes
//!   GET  /v1/enrolments            my codes that are still waiting
//!   POST /v1/enrolments/{id}/withdraw   withdraw one, so it makes nothing
//!   POST /v1/enrol                 swap such a code for the machine's runner and its token (no token: the code)
//!   GET  /v1/conversations         the conversations I am or was in, who is in each, and what I have not read
//!   POST /v1/conversations, /v1/agents   make a group conversation; make an agent I own
//!   POST /v1/conversations/{id}/members           add someone to a group I am in
//!   DELETE /v1/conversations/{id}/members/{actor} remove someone from it, or leave it
//!   PUT  /v1/conversations/{id}/read              say how far I have read
//!   POST /v1/agents/{id}           change an agent's handle, name, instructions, harness or model (its owner)
//!   GET  /v1/agents/{id}/instructions  an agent's instructions, to change them (its owner)
//!   GET  /v1/agents/{id}/startup   what a runner starts that agent's session with
//!
//!   GET  /v1/tokens                my tokens; POST makes another, for moving to a new one
//!   POST /v1/tokens/{id}/revoke    stop one of my tokens working
//!   POST /v1/tokens/revoke-all     stop all of them at once, or all of a runner I own (an org admin: anyone's)
//!
//!   GET  /v1/tokens?all=1          every token of my org (an org admin), who can also revoke any of them
//!
//!   GET  /v1/audit                 my org's audit log: who changed who can get in, and what they may do (an org admin)
//!
//!   Accounts (see api/accounts.rs): /v1/sign-in, /v1/sign-in/organizations, /v1/invites, /v1/allowed, /v1/people
//!
//!   POST /v1/admin/...             make an org, a person, a runner; list, make and revoke anyone's tokens (admin token)
//!   GET, POST /v1/admin/orgs/{id}/limits   how many people an org has room for, and when it closes (admin token)
//!   POST /v1/admin/orgs/{id}/name, /v1/admin/orgs/{id}/delete   rename an org; delete one that has closed (admin token)
//!   GET  /v1/admin/audit, /v1/admin/orgs/{id}/audit   the server's own audit log, and an org's (admin token)
//!
//! A request names an org, an actor or a runner by its id, never by its slug, handle or name. Those are labels to
//! show, and the directory maps one to the other. Making or changing an actor stores an `actor.changed` event, so
//! whoever follows the stream always knows who is in the org and what they are called.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::broadcast::error::RecvError;
use tracing::Instrument as _;
use uuid::Uuid;

use crate::{
    ApiError, App, Principal, TOKEN_DAYS, TOKEN_DAYS_MAX, Who, audit, body, db, hash_token, new_token, outside,
};

mod accounts;
mod connections;
pub(crate) use accounts::email;

type Ctx = State<Arc<App>>;
type Reply = Result<Json<Value>, ApiError>;

/// Whether this instance can do its work, which `/healthz` does not say: 503 while Postgres does not answer, for a
/// load balancer or a readiness probe to send requests elsewhere until it does. It asks on the connection the
/// metrics keep, not one of the pool's, so a busy instance is not taken for a broken one.
async fn ready(State(app): Ctx) -> (StatusCode, &'static str) {
    if app.metrics.ready().await {
        (StatusCode::OK, "ok")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "the database does not answer")
    }
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(ready))
        .route("/v1/version", get(version))
        .route("/v1/me", get(me))
        .route("/v1/me/delete", post(accounts::delete_me))
        .route("/v1/directory", get(directory))
        .route("/v1/runners", get(runners).post(post_runner))
        .route("/v1/runners/{id}", post(update_runner))
        .route("/v1/runners/{id}/remove", post(remove_runner))
        .route("/v1/runners/{id}/key", post(post_key))
        .route("/v1/runner-keys/{id}", post(post_key_done))
        .route("/v1/enrolments", get(enrolments).post(post_enrolment))
        .route("/v1/enrolments/{id}/withdraw", post(withdraw_enrolment))
        .route("/v1/enrol", post(enrol))
        .route("/v1/messages", post(post_message))
        .route("/v1/conversations", get(conversations).post(post_conversation))
        .route("/v1/conversations/{id}/members", post(add_member))
        .route("/v1/conversations/{id}/members/{actor}", delete(remove_member))
        .route("/v1/conversations/{id}/read", put(mark_read))
        .route("/v1/agents", post(post_agent))
        .route("/v1/agents/{id}", post(update_agent))
        .route("/v1/agents/{id}/instructions", get(agent_instructions))
        .route("/v1/agents/{id}/startup", get(startup))
        .route("/v1/tasks", get(tasks))
        .route("/v1/tasks/{id}", get(task))
        .route("/v1/tasks/{id}/start", post(start_task))
        .route("/v1/readable", post(connections::readable))
        .route("/v1/connections/{id}/address", post(connections::set_address))
        .route("/v1/tasks/{id}/steps", post(post_step))
        .route("/v1/tasks/{id}/deltas", post(post_delta))
        .route("/v1/tasks/{id}/stop", post(stop_task))
        .route("/v1/tasks/{id}/answer", post(answer_task))
        .route("/v1/events", get(events))
        .route("/v1/stream", get(stream))
        .route("/v1/admin/orgs", post(admin_org))
        .route("/v1/admin/organizations", get(admin_organizations))
        .route("/v1/admin/orgs/{id}/asks", post(admin_asks))
        .route("/v1/admin/orgs/{id}/name", post(admin_rename_org))
        .route("/v1/admin/orgs/{id}/delete", post(admin_delete_org))
        .route("/v1/admin/orgs/{id}/limits", get(admin_limits).post(admin_set_limits))
        .route("/v1/admin/orgs/{id}/people", get(admin_people).post(admin_person))
        .route("/v1/admin/orgs/{id}/people/{person}/name", post(admin_name_person))
        .route("/v1/admin/orgs/{id}/runners", post(admin_runner))
        .route("/v1/connections", get(connections::connections).post(connections::new_connection))
        .route("/v1/connections/look", post(connections::look))
        .route("/v1/connections/{id}/refresh", post(connections::refresh))
        .route("/v1/agents/{id}/connections/{name}/call", post(connections::call))
        .route("/v1/agents/{id}/connections/{name}/screen", get(connections::screen).post(connections::act))
        .route("/v1/connections/agents", get(connections::served))
        .route("/v1/connections/{id}/tokens", post(connections::new_module_token))
        .route("/v1/connections/{id}/remove", post(connections::remove_connection))
        .route("/v1/agents/{id}/connections", get(connections::agent_connections))
        .route("/v1/agents/{id}/connections/{name}", post(connections::set_agent_connection))
        .route("/v1/tokens", get(my_tokens).post(new_my_token))
        .route("/v1/tokens/{id}/revoke", post(revoke_my_token))
        .route("/v1/tokens/revoke-all", post(revoke_all_my_tokens))
        .route("/v1/admin/orgs/{id}/tokens", get(admin_tokens).post(admin_new_token))
        .route("/v1/admin/orgs/{id}/tokens/{token}/revoke", post(admin_revoke_token))
        .route("/v1/admin/orgs/{id}/tokens/revoke-all", post(admin_revoke_all_tokens))
        .route("/v1/audit", get(audit_log))
        .route("/v1/admin/audit", get(admin_audit))
        .route("/v1/admin/orgs/{id}/audit", get(admin_org_audit))
        .route("/v1/sign-in", get(accounts::accepts).post(accounts::sign_in))
        .route("/v1/sign-in/organizations", post(accounts::sign_in_organizations))
        .route("/v1/sign-in/proof", post(accounts::prove))
        .route("/v1/allowed", get(accounts::allowed).post(accounts::allow))
        .route("/v1/allowed/remove", post(accounts::disallow))
        .route("/v1/admin/orgs/{id}/allowed", get(accounts::admin_allowed).post(accounts::admin_allow))
        .route("/v1/admin/orgs/{id}/allowed/remove", post(accounts::admin_disallow))
        .route("/v1/invites", get(accounts::invites).post(accounts::new_invite))
        .route("/v1/invites/check", post(accounts::check_invite))
        .route("/v1/invites/{id}/revoke", post(accounts::revoke_invite))
        .route("/v1/people", get(accounts::people))
        .route("/v1/people/{id}/remove", post(accounts::remove_person))
        .route("/v1/people/{id}/role", put(accounts::set_role))
        .route("/v1/people/{id}/email", put(accounts::set_email))
        .route("/v1/people/{id}/account/reset", post(accounts::reset_account))
        .layer(cors(&app.allowed_origins))
        .layer(axum::middleware::from_fn_with_state(app.clone(), crate::metrics::count))
        // Outermost, so that every answer carries its id: one the CORS layer gives on its own too.
        .layer(axum::middleware::from_fn_with_state(app.clone(), caused))
        .with_state(app)
}

/// Pages from these origins may call this server from a browser. A caller is still known only by the token it
/// sends in a header, never by a cookie, so letting an origin in gives its pages nothing their visitor did not hold.
fn cors(origins: &[String]) -> tower_http::cors::CorsLayer {
    use axum::http::{HeaderValue, Method, header};
    let origins: Vec<HeaderValue> = origins.iter().filter_map(|o| o.parse().ok()).collect();
    tower_http::cors::CorsLayer::new()
        .allow_origin(origins)
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
        // So that a page can say which request it was when it asks about one.
        .expose_headers([header::HeaderName::from_static("x-request-id")])
        .max_age(std::time::Duration::from_secs(600))
}

/// Runs a request so that whatever it writes in the audit log says where it came from, what sent it, and the id
/// it is answered with (`x-request-id`), which is how an entry and an answer are matched.
async fn caused(State(app): State<Arc<App>>, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let (parts, body) = req.into_parts();
    let from = peer(&parts, &app);
    let client = parts.headers.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
    let request = Uuid::now_v7();
    // Whatever is logged while the request is answered carries its id, which is also on the answer and in the audit
    // log. The route is the one that matched, never the path that was sent.
    let method = parts.method.clone();
    let route = parts.extensions.get::<axum::extract::MatchedPath>().map_or("unmatched", |p| p.as_str()).to_owned();
    // An error span, so that no setting of RUST_LOG turns it off.
    let span = tracing::error_span!("request", request_id = %request);
    let req = axum::extract::Request::from_parts(parts, body);
    let start = std::time::Instant::now();
    let mut response = audit::scope(from, &client, request, next.run(req)).instrument(span).await;
    // A request the server failed is logged, so its id can be looked for. The rest are counted (src/metrics.rs).
    // The id is a field of the line itself, where a search finds it. `/readyz` saying no is an answer, not a
    // failure, and is asked every few seconds for as long as the database is away.
    if response.status().is_server_error() && route != "/readyz" {
        tracing::warn!(
            request_id = %request,
            %method,
            route,
            status = response.status().as_u16(),
            seconds = start.elapsed().as_secs_f64(),
            "a request failed"
        );
    }
    if let Ok(id) = request.to_string().parse() {
        response.headers_mut().insert("x-request-id", id);
    }
    response
}

/// What this server is: its build, and the version of the protocol it speaks. Needs no token, so a client can tell
/// it is too old or too new for a server before it signs in. `telemetry` is whether it sends usage reports to its
/// makers (src/telemetry.rs), so that whoever uses a server can tell without asking whoever runs it.
async fn version(State(app): Ctx) -> Json<Value> {
    Json(json!({"version": harbor_sdk::VERSION, "protocol": harbor_sdk::PROTOCOL, "telemetry": app.telemetry}))
}

/// The token in the Authorization header.
fn header_token(parts: &Parts) -> Option<String> {
    parts.headers.get("authorization").and_then(|v| v.to_str().ok())?.strip_prefix("Bearer ").map(str::to_owned)
}

/// The caller's token: in the header, or, for the stream alone, in the address.
///
/// A browser cannot set headers on a WebSocket, so the stream also takes `?token=`. Nothing else does: an address
/// ends up in access logs, in a browser's history and in what a page sends on as its referrer, and a link with a
/// token in it, followed, would act as whoever's token it is. The stream is only read, and only by a WebSocket,
/// which a link cannot open.
fn bearer(parts: &Parts) -> Option<String> {
    if parts.headers.contains_key("authorization") {
        return header_token(parts);
    }
    if parts.uri.path() != "/v1/stream" {
        return None;
    }
    parts.uri.query()?.split('&').find_map(|kv| kv.strip_prefix("token=")).map(str::to_owned)
}

/// The address the request came from: the connection's, or behind a trusted proxy the one it says it heard from.
fn peer(parts: &Parts, app: &App) -> IpAddr {
    let peer =
        parts.extensions.get::<ConnectInfo<SocketAddr>>().map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |c| c.0.ip());
    let forwarded = parts.headers.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok());
    crate::limit::caller(peer, &app.limits.proxies, forwarded)
}

impl FromRequestParts<Arc<App>> for Principal {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, ApiError> {
        let token = bearer(parts).ok_or(ApiError::new(401, "send a token: Authorization: Bearer <token>"))?;
        let p = app.principal(&token).await?;
        audit::by(audit::By::Holder(p.who, p.token));
        Ok(p)
    }
}

/// The admin token, checked.
/// The address a request came from, for a route that takes no token.
struct From(IpAddr);
impl FromRequestParts<Arc<App>> for From {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, ApiError> {
        Ok(From(peer(parts, app)))
    }
}

struct Admin;
impl FromRequestParts<Arc<App>> for Admin {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, ApiError> {
        match app.check_admin(header_token(parts).as_deref(), peer(parts, app)) {
            Ok(()) => {
                audit::by(audit::By::ServerAdmin);
                Ok(Admin)
            }
            Err(e) => {
                // A wrong token, not an address that has none left to try: those are refused unread, so what this
                // writes is bounded by what an address may try.
                if e.0 == StatusCode::UNAUTHORIZED {
                    let path = parts.uri.path().to_owned();
                    let entry = audit::Entry {
                        org: None,
                        action: "server_admin.refused",
                        target: None,
                        detail: json!({"method": parts.method.as_str(), "path": path}),
                    };
                    audit::refused(&app.pool, entry).await;
                }
                Err(e)
            }
        }
    }
}

/// An id as a request gave it. A handle or a name here gets a 422 that says where ids come from.
fn id(s: &str) -> Result<Uuid, ApiError> {
    s.parse().map_err(|_| {
        ApiError::new(
            422,
            format!("`{s}` is not an id; a request names actors and runners by id, and GET /v1/directory lists them"),
        )
    })
}

/// A handle is 1 to 32 of a-z, 0-9, `_` and `-`, starting with a letter or a digit. The database holds the same rule.
fn handle(s: &str) -> Result<&str, ApiError> {
    let ok = (1..=32).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && s.as_bytes()[0].is_ascii_alphanumeric();
    if ok {
        Ok(s)
    } else {
        Err(ApiError::new(
            422,
            format!("`{s}` cannot be a handle: use 1 to 32 of a-z, 0-9, _ and -, starting with a letter or a digit"),
        ))
    }
}

/// A group's title is written as a handle is, only longer: 1 to 80 of a-z, 0-9, _ and -, starting with a letter or a
/// digit. No capitals and no spaces. The database holds the same rule.
fn group_title(s: &str) -> Result<&str, ApiError> {
    let ok = (1..=80).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && s.as_bytes()[0].is_ascii_alphanumeric();
    if ok {
        Ok(s)
    } else {
        Err(ApiError::new(
            422,
            format!(
                "`{s}` cannot be a group's title: use 1 to 80 of a-z, 0-9, _ and -, starting with a letter or a digit (no capitals, no spaces)"
            ),
        ))
    }
}

/// A slug for an org to have from now on. Never one that reads as an id: wherever an org is said by its id or its slug,
/// that one could only mean the id.
pub(crate) fn new_slug(s: &str) -> Result<&str, ApiError> {
    if Uuid::parse_str(s).is_ok() {
        return Err(ApiError::new(422, format!("`{s}` cannot be a slug: it reads as an id")));
    }
    slug(s)
}

/// An org's slug is one DNS label, so it can be the org's name in an address: 1 to 63 of a-z, 0-9 and `-`, with a
/// letter or a digit at each end. The database holds the same rule.
pub(crate) fn slug(s: &str) -> Result<&str, ApiError> {
    let edge = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let ok = (1..=63).contains(&s.len())
        && s.bytes().all(|b| edge(b) || b == b'-')
        && edge(s.as_bytes()[0])
        && edge(s.as_bytes()[s.len() - 1]);
    if ok {
        Ok(s)
    } else {
        Err(ApiError::new(
            422,
            format!("`{s}` cannot be a slug: use 1 to 63 of a-z, 0-9 and -, with a letter or a digit at each end"),
        ))
    }
}

/// A name or a title: something to show, and not without end. The database holds the same rule.
pub(crate) fn name<'a>(what: &str, s: &'a str) -> Result<&'a str, ApiError> {
    if !s.trim().is_empty() && s.chars().count() <= 100 {
        Ok(s)
    } else {
        Err(ApiError::new(422, format!("a {what} is 1 to 100 characters, and not only spaces")))
    }
}

/// A key a caller makes up: 1 to 200 bytes. The database holds the same rule.
fn key(what: &str, s: Option<String>) -> Result<Option<String>, ApiError> {
    match s {
        Some(s) if s.is_empty() || s.len() > 200 => Err(ApiError::new(422, format!("{what} is 1 to 200 bytes"))),
        s => Ok(s),
    }
}

/// The most an agent's instructions can be. The database holds the same rule.
const INSTRUCTIONS_MAX: usize = 262_144;

fn instructions(s: &str) -> Result<&str, ApiError> {
    if s.len() <= INSTRUCTIONS_MAX {
        Ok(s)
    } else {
        Err(ApiError::new(422, format!("an agent's instructions are at most {INSTRUCTIONS_MAX} bytes")))
    }
}

/// Whose eyes the caller reads with: a person's own, for a runner those of the agents it hosts, and for a module
/// those of the agents it is on for.
async fn readers(app: &App, p: Principal) -> Result<Vec<Uuid>, ApiError> {
    Ok(match p.who {
        Who::Person(id) => vec![id],
        Who::Runner(r) => {
            app.directory(p.org).await?.by_id.values().filter(|a| a.runner_id == Some(r)).map(|a| a.id).collect()
        }
        Who::Service(x) => db::served(&app.pool, p.org, x).await?,
    })
}

/// `readers` for a stream, which passes over for good what they may not read: read from the database each time, as
/// the directory kept in memory can be a moment behind an agent that was just made, and an ask of it would be lost.
async fn stream_readers(app: &App, p: Principal) -> Result<Vec<Uuid>, diesel::result::Error> {
    match p.who {
        Who::Person(id) => Ok(vec![id]),
        Who::Runner(r) => db::hosted(&app.pool, p.org, r).await,
        Who::Service(x) => db::served(&app.pool, p.org, x).await,
    }
}

fn no_one(id: Uuid) -> ApiError {
    ApiError::new(404, format!("no one here has the id {id}"))
}

/// Who a post is from. A person posts as themself. A runner posts as one of the agents it hosts, whose id is in `as`.
async fn sender(app: &App, p: Principal, as_: Option<&str>) -> Result<Arc<db::Actor>, ApiError> {
    match (p.who, as_) {
        (Who::Person(id), None) => app
            .actor(p.org, id)
            .await?
            .filter(|a| a.removed_at.is_none())
            .ok_or(ApiError::new(401, "that person is gone")),
        (Who::Person(_), Some(_)) => Err(ApiError::new(403, "a person posts as themself")),
        (Who::Service(_), _) => Err(ApiError::new(403, "a module reads, and posts nothing")),
        (Who::Runner(_), None) => Err(ApiError::new(422, "a runner must say which agent it posts as")),
        (Who::Runner(r), Some(agent)) => {
            let agent = id(agent)?;
            match app.actor(p.org, agent).await? {
                Some(a) if a.runner_id == Some(r) => Ok(a),
                Some(_) => Err(ApiError::new(403, "this runner does not host that agent")),
                None => Err(no_one(agent)),
            }
        }
    }
}

/// Counts what a stored event did to tasks, for whoever watches the server (src/metrics.rs). A task's times are
/// for the metrics alone: without them the task is counted all the same.
fn count_tasks(app: &App, opened: usize, mv: Option<&str>, event: &db::Event, times: Option<db::TaskTimes>) {
    use crate::metrics::Closed;
    if opened > 0 {
        app.metrics.tasks_opened(opened);
    }
    let Some(mv @ ("running" | "closed")) = mv else { return };
    let since = |then: chrono::DateTime<chrono::Utc>| (event.created_at - then).to_std().ok();
    if mv == "running" {
        app.metrics.task_started(times.and_then(|(opened, _)| since(opened)));
    } else {
        let how = match (event.body["failed"].as_bool(), event.body["stopped"].as_bool()) {
            (Some(true), _) => Closed::Failed,
            (_, Some(true)) => Closed::Stopped,
            _ => Closed::Answered,
        };
        app.metrics.task_closed(how, times.and_then(|(_, started)| started).and_then(since));
    }
}

/// Run a write to the end even if the caller hangs up, then tell the org's tail there is something to read.
async fn append(app: &Arc<App>, org: Uuid, a: db::Append) -> Result<db::Event, ApiError> {
    let app = app.clone();
    audit::spawn(async move {
        let (opened, mv) = (a.open.len(), a.mv);
        let (event, times) = db::append(&app.pool, a).await?;
        app.hub.poke(org);
        count_tasks(&app, opened, mv, &event, times);
        Ok::<_, diesel::result::Error>(event)
    })
    .await
    .map_err(|_| ApiError::new(500, "the write was cut short"))?
    .map_err(ApiError::from)
}

#[derive(Deserialize)]
struct PostMessage {
    text: String,
    /// Ids of those who should answer. Each agent named gets a task: the sender is now waiting on it.
    #[serde(default)]
    to: Vec<String>,
    /// The conversation to post in. Without it, a message to one actor goes to the direct conversation with them.
    conversation: Option<Uuid>,
    /// For a runner: the agent this is from.
    #[serde(rename = "as")]
    as_: Option<String>,
    /// The task whose turn is sending this. Tasks this message opens record it as their parent.
    task: Option<Uuid>,
    /// The task this message is the reply to. Posting it closes the task.
    closes: Option<Uuid>,
    /// With `closes`: the turn was stopped, and this is as far as it got.
    #[serde(default)]
    stopped: bool,
    /// With `closes`: the turn failed, and the text says how. The agent did not answer.
    #[serde(default)]
    failed: bool,
    /// A key the sender makes up for this post and sends again with every retry of it, so it is stored once.
    idempotency_key: Option<String>,
}

async fn post_message(State(app): Ctx, p: Principal, Json(m): Json<PostMessage>) -> Reply {
    let from = sender(&app, p, m.as_.as_deref()).await?;
    let mut to = Vec::new();
    for actor in &m.to {
        let actor = id(actor)?;
        // Naming someone twice addresses them once: a message opens one task for each agent it is to.
        if !to.iter().any(|a: &Arc<db::Actor>| a.id == actor) {
            to.push(app.actor(p.org, actor).await?.ok_or(no_one(actor))?);
        }
    }
    let open: Vec<(Uuid, Uuid)> =
        to.iter().filter(|a| a.kind == "agent" && a.id != from.id).map(|a| (Uuid::now_v7(), a.id)).collect();
    let idempotency_key = key("an idempotency key", m.idempotency_key)?;
    // Asked before the conversation is found, since finding a direct one makes it: a refused ask leaves nothing.
    let asked = to.iter().filter(|a| open.iter().any(|&(_, assignee)| assignee == a.id));
    if let Err(refused) = may_ask(&app, p.org, &from, m.task.or(m.closes), asked).await {
        // A retry of an ask that was stored before the runner closed is given its first answer, as any retry is.
        return match &idempotency_key {
            Some(c) => {
                db::event_by_idempotency_key(&app.pool, p.org, from.id, c).await?.map(|e| Json(json!(e))).ok_or(refused)
            }
            None => Err(refused),
        };
    }
    let (conversation, task, mv) = match (m.closes, m.conversation) {
        // A reply goes to its task's conversation; the write path looks that up.
        (Some(closes), _) => (None, Some(closes), Some("closed")),
        (None, Some(conversation)) => (Some(conversation), m.task, None),
        (None, None) if to.len() == 1 => (Some(app.dm(p.org, from.id, to[0].id).await?), m.task, None),
        (None, None) => {
            return Err(ApiError::new(
                422,
                "say which conversation, or address exactly one actor for a direct message",
            ));
        }
    };
    let body = body::json(body::Message {
        text: m.text,
        to: to.iter().map(|a| a.id).collect(),
        opens: open.iter().map(|&(task, assignee)| body::Opens { task, assignee }).collect(),
        closes: m.closes,
        stopped: m.closes.is_some() && m.stopped,
        failed: m.closes.is_some() && m.failed,
    });
    let a = db::Append {
        org: p.org,
        actor: from.id,
        kind: "message",
        conversation,
        task,
        mv,
        open,
        idempotency_key: idempotency_key.clone(),
        body,
    };
    match append(&app, p.org, a).await {
        Ok(e) => Ok(Json(json!(e))),
        // If this sender already stored a post under this idempotency key, the first try went through and its answer was lost,
        // and this one failed for that reason (the key is taken, or the task it replied to is closed). Give that answer.
        Err(e) => match idempotency_key {
            Some(c) => {
                db::event_by_idempotency_key(&app.pool, p.org, from.id, &c).await?.map(|e| Json(json!(e))).ok_or(e)
            }
            None => Err(e),
        },
    }
}

/// Refuse a message that would open a task for an agent whose runner takes asks from its owner alone, unless it is
/// the owner who asks. A runner with an owner is a machine of theirs, with their files and logins on it, so what
/// its agents are asked to do there is the owner's to say until they open it to the org.
///
/// An open runner takes asks from everyone only once it has said it starts a harness on an API key alone
/// (`keys_only`): what its owner is signed in to there, such as a plan of their own, is not for anyone else's asks.
/// Until it says so it is as a closed one, and the refusal says why. A runner with no owner, which a server made
/// before every runner had one, is the org's and takes asks from everyone.
///
/// The owner asks as themself, or through an agent on a runner of theirs that is closed too: nobody else can ask
/// that agent, so whatever it asks, the owner had it ask. An agent on an open runner of theirs is not them, since
/// anyone in the org can have it ask, or could when it last said it keeps to API keys: it asks only the agents
/// beside it on that runner while the runner has not said so. Nor is an agent on a closed one while the turn it says it is in, `turn`, is
/// one somebody else is waiting on: a task opened before the runner closed, or before the agent was moved there.
///
/// This is asked before the write and not inside it. A runner closed, or an agent moved, while a message is on its
/// way can still get that one message.
async fn may_ask(
    app: &App,
    org: Uuid,
    from: &db::Actor,
    turn: Option<Uuid>,
    asked: impl Iterator<Item = &Arc<db::Actor>>,
) -> Result<(), ApiError> {
    let asked: Vec<(&db::Actor, Uuid)> = asked.filter_map(|a| Some((&**a, a.runner_id?))).collect();
    if asked.is_empty() {
        return Ok(());
    }
    // Who is waiting on the turn this is sent from, if it is a turn of the sender's.
    let waiter = match turn.filter(|_| from.runner_id.is_some()) {
        Some(turn) => match db::task_by_id(&app.pool, org, turn).await?.filter(|t| t.assignee_id == from.id) {
            Some(task) => app.actor(org, task.waiter_id).await?,
            None => None,
        },
        None => None,
    };
    let theirs = waiter.as_ref().and_then(|w| w.runner_id);
    let mut ids: Vec<Uuid> = asked.iter().map(|&(_, runner)| runner).chain(from.runner_id).chain(theirs).collect();
    ids.sort_unstable();
    ids.dedup();
    let runners = db::runner_asks(&app.pool, org, &ids).await?;
    // The person whose own machine this runner is while it takes asks from them alone: it is closed, or open and
    // has not said it keeps to API keys.
    let kept_by = |runner: Uuid| {
        runners
            .iter()
            .find(|&&(id, ..)| id == runner)
            .and_then(|&(_, owner, open, keys_only)| owner.filter(|_| !(open && keys_only)))
    };
    let waits = |runner: Uuid| runners.iter().any(|&(id, _, open, _)| id == runner && open);
    // The person an actor asks for, as far as a closed runner is concerned: themself, or the owner of the closed
    // runner it is on.
    let behind = |actor: &db::Actor| match actor.runner_id {
        Some(runner) => kept_by(runner).filter(|_| !waits(runner)),
        None => Some(actor.id),
    };
    let asker = behind(from).filter(|&owner| waiter.as_ref().is_none_or(|w| behind(w) == Some(owner)));
    for (agent, runner) in asked {
        let Some(owner) = kept_by(runner) else { continue };
        // An open runner that has not said it keeps to API keys starts turns for its owner alone (`start_task`), so
        // what one of its agents asks the one beside it is still theirs.
        let beside = waits(runner) && from.runner_id == Some(runner);
        if asker != Some(owner) && !beside {
            let owner = app.actor(org, owner).await?.map(|o| format!("@{}", o.handle));
            let owner = owner.as_deref().unwrap_or("its owner");
            return Err(ApiError::new(
                403,
                if waits(runner) {
                    format!(
                        "@{} runs on a runner {owner} shares with the space, which has not yet said it runs on API keys alone: it takes asks only from them until it is updated and connects",
                        agent.handle
                    )
                } else {
                    format!("@{} runs on {owner}'s own computer, which takes asks only from them", agent.handle)
                },
            ));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct As {
    #[serde(rename = "as")]
    as_: Option<String>,
}

/// Refuse to start a turn on an open runner that has not said it keeps to API keys, unless its owner is the one
/// waiting on it. `may_ask` refuses such an ask as it is made, and this one was made while the runner had said so:
/// it has connected since without saying it, as a runner older than the word does, and would run the turn on
/// whatever its owner is signed in to there. The runner closes a task it may not start, which tells the one waiting.
async fn may_start(app: &App, org: Uuid, from: &db::Actor, task: Uuid) -> Result<(), ApiError> {
    let Some(runner) = from.runner_id else { return Ok(()) };
    let on = db::runner_asks(&app.pool, org, &[runner]).await?;
    let Some(&(_, Some(owner), true, false)) = on.first() else { return Ok(()) };
    let Some(task) = db::task_by_id(&app.pool, org, task).await? else { return Ok(()) };
    let Some(waiter) = app.actor(org, task.waiter_id).await? else { return Ok(()) };
    // The owner waits as themself, or through an agent on a runner of theirs: one that takes asks from them alone.
    let theirs = match waiter.runner_id {
        None => waiter.id == owner,
        Some(other) => db::runner_asks(&app.pool, org, &[other])
            .await?
            .first()
            .is_some_and(|&(_, kept, open, keys_only)| kept == Some(owner) && !(open && keys_only)),
    };
    if theirs {
        return Ok(());
    }
    Err(ApiError::new(
        403,
        "this runner is shared with the space and has not said it runs on API keys alone: until it is updated it starts turns only for its owner",
    ))
}

async fn start_task(State(app): Ctx, p: Principal, Path(id): Path<Uuid>, Json(b): Json<As>) -> Reply {
    let from = sender(&app, p, b.as_.as_deref()).await?;
    may_start(&app, p.org, &from, id).await?;
    let a = db::Append {
        org: p.org,
        actor: from.id,
        kind: "task.started",
        conversation: None,
        task: Some(id),
        mv: Some("running"),
        open: vec![],
        idempotency_key: None,
        body: body::json(body::Empty {}),
    };
    let mut started = json!(append(&app, p.org, a).await?);
    // What the agent's modules add to this turn, for its runner to put before the message. A runner that does not
    // know of it leaves it unread.
    let on = outside::on(&app, p.org, from.id).await;
    let added = outside::ask(&app, p.org, from.id, &on, "before", json!({"task": id})).await;
    if !added.is_empty() {
        started["context"] = json!(added);
    }
    Ok(Json(started))
}

/// Ask a task's assignee to stop. The request is stored on the task, so a runner that is away finds it when it returns.
/// The task is not closed here: its owner closes it, with whatever it had so far.
async fn stop_task(State(app): Ctx, p: Principal, Path(id): Path<Uuid>, Json(b): Json<As>) -> Reply {
    let from = sender(&app, p, b.as_.as_deref()).await?;
    let a = db::Append {
        org: p.org,
        actor: from.id,
        kind: "task.stop",
        conversation: None,
        task: Some(id),
        mv: Some("stop"),
        open: vec![],
        idempotency_key: None,
        body: body::json(body::Empty {}),
    };
    Ok(Json(json!(append(&app, p.org, a).await?)))
}

#[derive(Deserialize)]
struct Answer {
    /// The `id` of the step that asked.
    ask: String,
    /// To a `permission` step: the `id` of one of its options.
    option: Option<String>,
    /// To a `form` step: the form filled in, or null to leave it unanswered.
    #[serde(default)]
    form: Option<Map<String, Value>>,
}

/// Answer what a turn asks before it goes on. What an agent does, it does to the computer it runs on, so leave to do it
/// (`option`) is that computer's owner's alone to give: never an agent's, nor anyone else's who can read the conversation.
/// A clarifying question (`form`) gives no leave: whoever asked the agent answers it too.
async fn answer_task(State(app): Ctx, p: Principal, Path(id): Path<Uuid>, Json(b): Json<Answer>) -> Reply {
    if b.ask.len() > 200 || b.option.as_ref().is_some_and(|o| o.len() > 200) {
        return Err(ApiError::new(422, "`ask` and `option` are ids, of 200 bytes at most"));
    }
    if b.option.is_some() && b.form.is_some() {
        return Err(ApiError::new(422, "an answer has an `option` or a `form`, not both"));
    }
    let Who::Person(me) = p.who else { return Err(ApiError::new(403, "a person answers what an agent asks")) };
    let none = || ApiError::new(404, "no such task");
    let task = db::task_by_id(&app.pool, p.org, id).await?.ok_or_else(none)?;
    let agent = app.actor(p.org, task.assignee_id).await?.ok_or_else(none)?;
    let owner = match agent.runner_id {
        Some(runner) => db::runner_asks(&app.pool, p.org, &[runner]).await?.first().and_then(|r| r.1),
        None => None,
    };
    let asked = b.option.is_none() && task.waiter_id == me;
    if owner != Some(me) && !asked {
        return Err(ApiError::new(403, "only the owner of the computer an agent runs on answers what it asks"));
    }
    let body =
        body::json(body::Answer { ask: b.ask, answer: b.option.map_or(body::Said::Form(b.form), body::Said::Option) });
    let event = db::answer(&app.pool, p.org, me, id, body).await?;
    app.hub.poke(p.org);
    Ok(Json(json!(event)))
}

#[derive(Deserialize)]
struct Step {
    #[serde(rename = "as")]
    as_: Option<String>,
    /// What happened, as the harness described it: a tool call's title and status, a plan, a thought. Not the tool's
    /// output, which stays on the runner's machine.
    step: Value,
}

async fn post_step(State(app): Ctx, p: Principal, Path(id): Path<Uuid>, Json(b): Json<Step>) -> Reply {
    let from = sender(&app, p, b.as_.as_deref()).await?;
    if !b.step.is_object() {
        return Err(ApiError::new(422, "a step is a JSON object"));
    }
    let a = db::Append {
        org: p.org,
        actor: from.id,
        kind: "step",
        conversation: None,
        task: Some(id),
        mv: None,
        open: vec![],
        idempotency_key: None,
        body: b.step,
    };
    Ok(Json(json!(append(&app, p.org, a).await?)))
}

#[derive(Deserialize)]
struct Delta {
    #[serde(rename = "as")]
    as_: Option<String>,
    text: String,
}

async fn post_delta(State(app): Ctx, p: Principal, Path(id): Path<Uuid>, Json(b): Json<Delta>) -> Reply {
    let from = sender(&app, p, b.as_.as_deref()).await?;
    let t = db::task_by_id(&app.pool, p.org, id).await?.ok_or(ApiError::new(404, "no such task"))?;
    if t.assignee_id != from.id {
        return Err(ApiError::new(403, "only the task's assignee can act on it"));
    }
    app.hub.passing(p.org, Some(t.conversation_id), Some(t.assignee_id), json!({"kind": "delta", "conversation": t.conversation_id, "actor": from.id, "task": id, "body": {"text": b.text}}).to_string());
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
struct TasksQuery {
    assignee: Option<String>,
}

/// Tasks that are not closed: those in the caller's conversations, which is what everyone they can see is working on
/// or owes, and those the caller's own agents owe wherever they are. With `assignee`, only that actor's.
async fn tasks(State(app): Ctx, p: Principal, Query(q): Query<TasksQuery>) -> Reply {
    let assignee = match &q.assignee {
        Some(assignee) => {
            let assignee = id(assignee)?;
            if app.actor(p.org, assignee).await?.is_none() {
                return Err(no_one(assignee));
            }
            Some(assignee)
        }
        None => None,
    };
    Ok(Json(json!({"tasks": db::inbox(&app.pool, p.org, &readers(&app, p).await?, assignee).await?})))
}

async fn task(State(app): Ctx, p: Principal, Path(id): Path<Uuid>) -> Reply {
    let t = db::task_by_id(&app.pool, p.org, id).await?.ok_or(ApiError::new(404, "no such task"))?;
    // A module knows of a task only as the agents it is on for do: one of theirs, or one opened where they read.
    if let Who::Service(_) = p.who {
        let scope = db::scope(&app.pool, p.org, readers(&app, p).await?).await?;
        if !scope.reads(Some(t.conversation_id), t.opened_seq, Some(t.assignee_id)) {
            return Err(ApiError::new(404, "no such task"));
        }
    }
    Ok(Json(json!(t)))
}

#[derive(Deserialize)]
struct StreamQuery {
    after: Option<i64>,
    /// A runner's word that, while it is open to the org, it starts a harness on an API key alone. See `may_ask`.
    #[serde(default)]
    keys_only: bool,
    /// And what an API key for it is sealed to. See `post_key`.
    lock: Option<String>,
}

#[derive(Deserialize)]
struct EventsQuery {
    after: Option<i64>,
    /// The newest events below this seq, for reading a conversation backwards a page at a time.
    before: Option<i64>,
    /// Only this conversation's events.
    conversation: Option<Uuid>,
    limit: Option<i64>,
}

async fn events(State(app): Ctx, p: Principal, Query(q): Query<EventsQuery>) -> Reply {
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    let readers = readers(&app, p).await?;
    let rows = match (q.conversation, q.before) {
        (None, None) => db::events_for(&app.pool, p.org, &readers, q.after.unwrap_or(0), None, limit).await?,
        (None, Some(_)) => {
            return Err(ApiError::new(422, "`before` reads one conversation backwards; say which with `conversation`"));
        }
        (Some(_), Some(_)) if q.after.is_some() => {
            return Err(ApiError::new(422, "give `after` or `before`, not both"));
        }
        (Some(conversation), before) => {
            db::conversation_events(&app.pool, p.org, &readers, conversation, q.after.unwrap_or(0), before, limit)
                .await?
        }
    };
    Ok(Json(json!({"events": rows})))
}

async fn me(State(app): Ctx, p: Principal) -> Reply {
    let (org_slug, org_name) = db::org_info(&app.pool, p.org).await?;
    let limits = db::limits(&app.pool, p.org).await?;
    let mut me = match p.who {
        Who::Person(id) => {
            let dir = app.directory(p.org).await?;
            let person = dir.by_id.get(&id);
            // Read anew: signing in sets it, which is no change to the directory that is kept.
            let subject = db::subject_of(&app.pool, id).await?;
            json!({
                "org": p.org,
                "person": person,
                "email": person.and_then(|a| a.email.as_deref()),
                "subject": app.oidc.as_ref().zip(subject.as_deref()).and_then(|(oidc, s)| oidc.sub(s)),
            })
        }
        Who::Runner(id) => {
            let dir = app.directory(p.org).await?;
            let mut agents: Vec<_> = dir.by_id.values().filter(|a| a.runner_id == Some(id)).collect();
            agents.sort_by(|a, b| a.handle.cmp(&b.handle));
            let it = db::runner_by_id(&app.pool, p.org, id, app.limits.silent()).await?;
            json!({"org": p.org, "runner": id, "name": it.as_ref().map(|r| &r.name), "owner": it.as_ref().and_then(|r| r.owner_id), "open_to_org": it.as_ref().is_some_and(|r| r.open_to_org), "keys_only": it.as_ref().is_some_and(|r| r.keys_only), "agents": agents})
        }
        Who::Service(id) => {
            let it = db::connection_by_id(&app.pool, p.org, id).await?;
            let agents = db::served(&app.pool, p.org, id).await?;
            json!({"org": p.org, "connection": id, "name": it.map(|x| x.name), "agents": agents})
        }
    };
    // Without it a runner asks nobody, and an app offers no asking: the switchboard is from before `POST /v1/tasks/{id}/answer`.
    me["takes_answers"] = json!(true);
    me["org_slug"] = json!(org_slug);
    me["org_name"] = json!(org_name);
    me["org_ends_at"] = json!(limits.ends_at);
    if let Some(pause) = db::pause(&app.pool, p.org).await? {
        me["asks_paused"] = json!(pause);
    }
    me["token"] =
        json!({"id": p.token, "expires_at": p.expires_at, "expires_in_days": days_left(p.expires_at - Utc::now())});
    Ok(Json(me))
}

async fn directory(State(app): Ctx, p: Principal) -> Reply {
    let dir = app.directory(p.org).await?;
    let mut actors: Vec<_> = dir.by_id.values().collect();
    actors.sort_by(|a, b| a.handle.cmp(&b.handle));
    Ok(Json(json!({"actors": actors})))
}

/// The org's runners. `here` is whether the runner holds a stream open now, which is the only way it hears of work.
async fn runners(State(app): Ctx, p: Principal) -> Reply {
    Ok(Json(json!({"runners": db::runners(&app.pool, p.org, app.limits.silent()).await?})))
}

/// How many runners one person can have at once. A runner is a machine of theirs, so this is far more than anyone
/// needs, and few enough that a script gone wrong cannot fill the org's listing.
pub const RUNNERS_EACH: i64 = 10;

/// Make a runner of the caller's own. Its token is in the answer, once.
async fn post_runner(State(app): Ctx, p: Principal, Json(b): Json<NewRunner>) -> Reply {
    let Who::Person(owner) = p.who else {
        return Err(ApiError::new(403, "a runner is made by the person whose machine it runs on"));
    };
    if b.owner.is_some() {
        return Err(ApiError::new(422, "a runner you make is yours: `owner` is for the server's admin"));
    }
    let runner_name = name("name", &b.name)?.to_owned();
    let expires_at = expiry(b.days)?;
    // The runner and its token are made even if the caller hangs up, so no runner is left without a token.
    audit::spawn(async move {
        let made =
            db::create_runner(&app.pool, p.org, &runner_name, Some(owner), b.open_to_org, Some(RUNNERS_EACH)).await?;
        let id = match made {
            db::RunnerMade::Made(id) => id,
            db::RunnerMade::TooMany => {
                return Err(ApiError::new(
                    409,
                    format!("you already have {RUNNERS_EACH} runners: remove one you no longer use"),
                ));
            }
            db::RunnerMade::NoSuchOwner => return Err(ApiError::new(403, "you were removed from the space")),
        };
        let (token, t) = issue(&app, p.org, Who::Runner(id), "", expires_at, None, Some(&p)).await?;
        Ok(Json(json!({
            "id": id,
            "name": runner_name,
            "owner": owner,
            "open_to_org": b.open_to_org,
            "token": token,
            "expires_at": t.expires_at,
        })))
    })
    .await
    .map_err(|e| ApiError::new(500, format!("making the runner stopped: {e}")))?
}

/// Whether the caller may remove this runner: its owner, or for a runner with no owner an admin of the org.
async fn runs(app: &App, p: Principal, runner: &db::Runner) -> Result<bool, ApiError> {
    let Who::Person(me) = p.who else { return Ok(false) };
    Ok(match runner.owner_id {
        Some(owner) => owner == me,
        None => is_org_admin(app, p).await?,
    })
}

#[derive(Deserialize)]
struct RunnerChange {
    /// Whether anyone in the org may ask the agents the runner hosts: only what it is already is taken.
    open_to_org: bool,
}

/// What changing who may ask a runner is told. Its owner says it once, as the runner is made: what a runner starts
/// its harnesses on goes by it, so one never passes from its owner's sign-in to the org's asks or back.
const AS_MADE: &str = "a runner is personal or shared from when it is made: remove it and add another to change that";

/// Say again who may ask a runner of the caller's own. That is settled as the runner is made (`AS_MADE`), so the
/// runner is given as it is, and a change is refused.
async fn update_runner(
    State(app): Ctx,
    p: Principal,
    Path(runner): Path<String>,
    Json(b): Json<RunnerChange>,
) -> Reply {
    let runner = id(&runner)?;
    let gone = || ApiError::new(404, format!("no runner here has the id {runner}"));
    let it = db::runner_by_id(&app.pool, p.org, runner, app.limits.silent()).await?.ok_or_else(gone)?;
    if it.deleted_at.is_some() {
        return Err(gone());
    }
    let Some(owner) = it.owner_id else {
        return Err(ApiError::new(422, NO_OWNER));
    };
    // Not an admin of the org either: what a person's own machine is asked to do is theirs alone to open.
    if p.who != Who::Person(owner) {
        return Err(ApiError::new(403, "only the runner's owner says who may ask its agents"));
    }
    if it.open_to_org != b.open_to_org {
        return Err(ApiError::new(422, AS_MADE));
    }
    Ok(Json(json!(it)))
}

/// What asking for a runner with no owner is told. A runner is on one person's machine, and its agents run with
/// that person's files and keys, so it is always somebody's: they open it to the org if everyone is to ask it.
const SOMEBODYS: &str = "a runner is one person's";

/// What asking who may ask a runner with no owner is told. One made before every runner had an owner is the org's.
const NO_OWNER: &str = "a runner with no owner is the space's own, which everyone in the space asks already: `open_to_org` is for a person's";

/// Remove a runner for good. Its tokens stop working at once, on every instance, and its stream closes. The agents
/// it hosted stay, and wait for their owner to move them to another runner.
async fn remove_runner(State(app): Ctx, p: Principal, Path(runner): Path<String>) -> Reply {
    let runner = id(&runner)?;
    let gone = || ApiError::new(404, format!("no runner here has the id {runner}"));
    let it = db::runner_by_id(&app.pool, p.org, runner, app.limits.silent()).await?.ok_or_else(gone)?;
    // An org admin can remove anyone's runner: a machine that should no longer be in the org is theirs to cut off.
    if !runs(&app, p, &it).await? && !is_org_admin(&app, p).await? {
        return Err(ApiError::new(403, "only the runner's owner or an admin of the space can remove it"));
    }
    let revoked = db::remove_runner(&app.pool, p.org, runner).await?.ok_or_else(gone)?;
    revoked.into_iter().for_each(|t| app.forget_token(t));
    let it = db::runner_by_id(&app.pool, p.org, runner, app.limits.silent()).await?.ok_or_else(gone)?;
    Ok(Json(json!(it)))
}

/// The longest lock a runner can say, the longest sealed key taken, and how long its runner has to answer.
const LOCK_MAX: usize = 100;
const SEALED_MAX: usize = 4096;
const KEY_WITHIN: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Deserialize)]
struct NewKey {
    /// The name it is kept under (`harbor_sdk::keys`): `OPENAI_API_KEY`.
    name: String,
    /// The key, sealed to the runner's `lock`. Without one, the key kept under that name is to go.
    sealed: Option<String>,
}

/// Pass an API key on to a runner of the caller's, or have it forget one, and say what became of it. It is sealed to the
/// runner, so it is nothing this server can read, and it is not kept.
async fn post_key(State(app): Ctx, p: Principal, Path(runner): Path<String>, Json(b): Json<NewKey>) -> Reply {
    let runner = id(&runner)?;
    let gone = || ApiError::new(404, format!("no runner here has the id {runner}"));
    let it = db::runner_by_id(&app.pool, p.org, runner, app.limits.silent()).await?.ok_or_else(gone)?;
    if it.deleted_at.is_some() {
        return Err(gone());
    }
    // Not an admin of the org either: what somebody's agents run on, and who pays for it, is theirs to say.
    if !runs(&app, p, &it).await? {
        return Err(ApiError::new(403, "only the computer's owner gives it a key"));
    }
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    // It is written in the audit log, so it is one of the names there are: a key typed in the wrong place is not.
    if !harbor_sdk::keys::is_one(&b.name) {
        return Err(ApiError::new(422, "`name` is not the name of a key, such as ANTHROPIC_API_KEY"));
    }
    if b.sealed.as_ref().is_some_and(|s| s.is_empty() || s.len() > SEALED_MAX || !s.chars().all(plain)) {
        return Err(ApiError::new(422, "`sealed` is not a sealed key"));
    }
    if !it.here {
        return Err(ApiError::new(409, format!("{} is not connected. Try again once it is", it.name)));
    }
    if it.lock.is_none() {
        return Err(ApiError::new(
            409,
            format!("Harbor on {} is too old to be sent a key: update it there first", it.name),
        ));
    }
    let sent = db::KeySent { id: Uuid::now_v7(), org: p.org, runner, name: b.name, sealed: b.sealed };
    let answer = app.await_key(sent.id, runner);
    db::send_key(&app.pool, p.org, &it, &sent).await?;
    let done = tokio::time::timeout(KEY_WITHIN, answer.done).await;
    let Ok(Ok(done)) = done else {
        return Err(ApiError::new(504, format!("{} did not say whether it took that. Try again", it.name)));
    };
    match done.error {
        Some(why) => Err(ApiError::new(422, why)),
        None => Ok(Json(json!({"runner": runner, "name": done.name, "set_there": done.set_there}))),
    }
}

#[derive(Deserialize)]
struct KeyAnswer {
    name: Option<String>,
    #[serde(default)]
    set_there: Vec<String>,
    error: Option<String>,
}

/// A runner says what became of a key it was sent.
async fn post_key_done(State(app): Ctx, p: Principal, Path(key): Path<Uuid>, Json(b): Json<KeyAnswer>) -> Reply {
    let Who::Runner(runner) = p.who else {
        return Err(ApiError::new(403, "the runner that was sent a key says what became of it"));
    };
    // A notification of Postgres holds 8000 bytes.
    let short = |s: String| s.chars().filter(|c| !c.is_control()).take(500).collect::<String>();
    let set_there = b.set_there.into_iter().take(5).map(short).collect();
    db::key_done(
        &app.pool,
        &db::KeyDone { id: key, runner, name: b.name.map(short), set_there, error: b.error.map(short) },
    )
    .await?;
    Ok(Json(json!({})))
}

/// How long a code for adding a machine works unless asked otherwise, and the longest it can be asked to. It is
/// typed or pasted on another machine, so it is good for as long as that takes and no longer.
const ENROL_MINUTES: i64 = 15;
const ENROL_MINUTES_MAX: i64 = 60;

/// How many codes one person can have waiting at once.
const ENROLMENTS_EACH: i64 = 10;

/// A code for adding a machine: 256 random bits after a prefix that says what it is, as a token's does.
fn new_enrol_code() -> String {
    format!("harbor_e_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

#[derive(Deserialize)]
struct NewEnrolment {
    /// What the machine's runner will be called.
    name: String,
    /// How many minutes the code works for.
    minutes: Option<i64>,
    /// Whether the runner it makes takes asks from anyone in the org.
    #[serde(default)]
    open_to_org: bool,
}

/// Ask to add a machine of the caller's own without signing in on it. The code is in the answer, once: whoever
/// gives it to `POST /v1/enrol` within its minutes gets a runner of the caller's, so it is theirs to carry there.
async fn post_enrolment(State(app): Ctx, p: Principal, Json(b): Json<NewEnrolment>) -> Reply {
    let Who::Person(owner) = p.who else {
        return Err(ApiError::new(403, "a machine is added by the person whose machine it is"));
    };
    let runner_name = name("name", &b.name)?;
    let minutes = match b.minutes.unwrap_or(ENROL_MINUTES) {
        m @ 1..=ENROL_MINUTES_MAX => m as i32,
        m => return Err(ApiError::new(422, format!("a code lasts 1 to {ENROL_MINUTES_MAX} minutes, not {m}"))),
    };
    // Said now and not on the machine, where nobody can change the name. Whether it still holds is asked there too.
    let runners = db::runners(&app.pool, p.org, app.limits.silent()).await?;
    if runners.iter().any(|r| r.name == runner_name) {
        return Err(ApiError::new(409, format!("a runner here is already called {runner_name}: choose another name")));
    }
    let code = new_enrol_code();
    let made = db::create_enrolment(
        &app.pool,
        p.org,
        owner,
        runner_name,
        b.open_to_org,
        &hash_token(&code),
        minutes,
        ENROLMENTS_EACH,
        p.token,
    )
    .await?;
    let e = match made {
        db::EnrolmentMade::Made(e) => e,
        db::EnrolmentMade::TooMany => {
            return Err(ApiError::new(
                409,
                format!(
                    "you already have {ENROLMENTS_EACH} codes waiting: use or withdraw one, or wait for one to run out"
                ),
            ));
        }
        db::EnrolmentMade::CallerRevoked => return Err(ApiError::new(401, "the token this came with was revoked")),
    };
    let mut answer = json!(e);
    answer["code"] = json!(code);
    Ok(Json(answer))
}

/// The codes the caller has waiting, without the codes themselves, which are never stored.
async fn enrolments(State(app): Ctx, p: Principal) -> Reply {
    let Who::Person(owner) = p.who else {
        return Err(ApiError::new(403, "a machine is added by the person whose machine it is"));
    };
    Ok(Json(json!({"enrolments": db::enrolments(&app.pool, p.org, owner).await?})))
}

/// Withdraw a code of the caller's that is still waiting, so it makes nothing.
async fn withdraw_enrolment(State(app): Ctx, p: Principal, Path(enrolment): Path<String>) -> Reply {
    let enrolment = id(&enrolment)?;
    let mine = matches!(p.who, Who::Person(owner) if db::withdraw_enrolment(&app.pool, p.org, owner, enrolment).await?);
    if !mine {
        return Err(ApiError::new(404, format!("you have no code waiting with the id {enrolment}")));
    }
    Ok(Json(json!({"id": enrolment, "withdrawn": true})))
}

#[derive(Deserialize)]
struct Enrol {
    code: String,
}

/// Swap a code for adding a machine for that machine's runner and its token. The code is the whole of the proof,
/// so no token comes with this. It works once: a second request with it, beside the first or after, gets a 404.
///
/// A code is 256 random bits that last minutes, so nobody guesses one. Codes that are not waiting are counted per
/// address all the same, because each is a read of the database by someone with no token (see `App::may_enrol`).
async fn enrol(State(app): Ctx, From(from): From, Json(b): Json<Enrol>) -> Reply {
    app.may_enrol(from)?;
    let no = || {
        ApiError::new(
            404,
            "no machine is waiting to be added with that code: it was used, withdrawn or ran out; ask for a new one where you are signed in",
        )
    };
    let shaped = b
        .code
        .strip_prefix("harbor_e_")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|c| c.is_ascii_hexdigit()));
    if !shaped {
        app.wrong_code(from);
        return Err(no());
    }
    let expires_at = expiry(None)?;
    // Runs to the end even if the caller hangs up, so that the answer is at least made whole.
    audit::spawn(async move {
        let token = new_token(Who::Runner(Uuid::nil()));
        let last_six = &token[token.len() - 6..];
        let done = db::enrol(&app.pool, &hash_token(&b.code), RUNNERS_EACH, &hash_token(&token), last_six, expires_at).await;
        match done {
            Ok(db::Enrolled::Made(made)) => {
                let (e, t) = *made;
                // For the machine to keep beside the token, so it need ask nothing more to be signed in.
                let (org_slug, _) = db::org_info(&app.pool, e.organization_id).await?;
                Ok(Json(
                    json!({"id": t.runner_id, "name": e.name, "owner": e.owner_id, "open_to_org": e.open_to_org, "org": e.organization_id, "org_slug": org_slug, "token": token, "expires_at": t.expires_at}),
                ))
            }
            Ok(db::Enrolled::NoSuchCode) => {
                app.wrong_code(from);
                Err(no())
            }
            Ok(db::Enrolled::Not(db::RunnerMade::TooMany)) => Err(ApiError::new(
                409,
                format!("whoever is adding this machine already has {RUNNERS_EACH} runners: they remove one, then this code works"),
            )),
            Ok(db::Enrolled::Ended) => Err(ApiError::new(403, crate::ENDED)),
            Ok(db::Enrolled::Not(_)) => Err(ApiError::new(403, "whoever was adding this machine was removed from the space")),
            Err(diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::UniqueViolation, _)) => {
                Err(ApiError::new(409, "a runner in that space already has this machine's name: ask for a code with another name"))
            }
            Err(e) => Err(e.into()),
        }
    })
    .await
    .map_err(|e| ApiError::new(500, format!("adding the machine stopped: {e}")))?
}

#[derive(Deserialize)]
struct NewConversation {
    title: String,
    members: Vec<String>,
}

async fn post_conversation(State(app): Ctx, p: Principal, Json(b): Json<NewConversation>) -> Reply {
    let from = sender(&app, p, None).await?;
    group_title(&b.title)?;
    let mut members = vec![from.id];
    for member in &b.members {
        let member = id(member)?;
        if app.actor(p.org, member).await?.is_none() {
            return Err(no_one(member));
        }
        if !members.contains(&member) {
            members.push(member);
        }
    }
    // The group's id is new and its members are listed once each, so the only thing that can be taken is its title.
    match db::group_conversation(&app.pool, p.org, from.id, &b.title, &members).await {
        Err(diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::UniqueViolation, _)) => {
            Err(ApiError::new(
                409,
                format!("there is already a group called `{}` in this space; pick another title", b.title),
            ))
        }
        made => Ok(Json(json!({"conversation": made?}))),
    }
}

/// The conversations the caller is or was in, with who is in each now and what the caller has not read. A direct
/// conversation has no title: it is shown by who is in it.
async fn conversations(State(app): Ctx, p: Principal) -> Reply {
    Ok(Json(json!({"conversations": db::conversations(&app.pool, p.org, &readers(&app, p).await?).await?})))
}

/// Add or remove a member, as a person in the group, and wake the org's tail for the event that says so.
async fn change_member(app: &Arc<App>, p: Principal, conversation: Uuid, actor: &str, add: bool) -> Reply {
    let from = sender(app, p, None).await?;
    let actor = id(actor)?;
    if app.actor(p.org, actor).await?.is_none() {
        return Err(no_one(actor));
    }
    let app = app.clone();
    // Run it to the end even if the caller hangs up, as a post is.
    let done = audit::spawn(async move {
        let done = db::change_member(&app.pool, p.org, from.id, conversation, actor, add).await;
        if done.is_ok() {
            app.hub.poke(p.org);
        }
        done
    })
    .await
    .map_err(|_| ApiError::new(500, "the write was cut short"))??;
    Ok(Json(json!(done)))
}

#[derive(Deserialize)]
struct NewMember {
    actor: String,
}

/// Add someone to a group. They read it from here on, and nothing from before.
async fn add_member(State(app): Ctx, p: Principal, Path(conversation): Path<Uuid>, Json(b): Json<NewMember>) -> Reply {
    change_member(&app, p, conversation, &b.actor, true).await
}

/// Remove someone from a group, or leave it. They keep what they could read, and read nothing after.
async fn remove_member(State(app): Ctx, p: Principal, Path((conversation, actor)): Path<(Uuid, String)>) -> Reply {
    change_member(&app, p, conversation, &actor, false).await
}

#[derive(Deserialize)]
struct Read {
    seq: i64,
}

/// The caller has read a conversation up to `seq`. It only moves forward.
async fn mark_read(State(app): Ctx, p: Principal, Path(conversation): Path<Uuid>, Json(b): Json<Read>) -> Reply {
    let from = sender(&app, p, None).await?;
    match db::mark_read(&app.pool, p.org, conversation, from.id, b.seq).await? {
        Some(seq) => Ok(Json(json!({"last_read_seq": seq}))),
        None => Err(ApiError::new(404, "no such conversation")),
    }
}

#[derive(Deserialize)]
struct NewAgent {
    handle: String,
    name: String,
    /// The id of the runner that will host it.
    runner: String,
    #[serde(default)]
    instructions: String,
    /// The harness and the model it should run on. Without them its runner chooses.
    harness: Option<String>,
    model: Option<String>,
}

/// A harness or a model as an agent names it: a short label for its runner to look up, never a command line.
fn label<'a>(what: &str, s: &'a str) -> Result<&'a str, ApiError> {
    let ok = s.len() <= 100 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-./:@".contains(&b));
    if ok {
        Ok(s)
    } else {
        Err(ApiError::new(422, format!("`{s}` cannot be a {what}: use up to 100 of letters, digits and _ - . / : @")))
    }
}

/// Refuse unless the caller may put an agent on this runner. A runner runs agents on its owner's machine, with the
/// owner's files and logins, so only the owner decides what runs there. The org's own runners hold nobody's files
/// and logins, so everyone in the org may put agents on them.
async fn placeable(app: &App, p: Principal, runner: Uuid) -> Result<(), ApiError> {
    let Who::Person(me) = p.who else { return Err(ApiError::new(403, "an agent is put on a runner by a person")) };
    match db::runner_by_id(&app.pool, p.org, runner, app.limits.silent()).await? {
        Some(it) if it.deleted_at.is_none() => match it.owner_id {
            None => Ok(()),
            Some(owner) if owner == me => Ok(()),
            Some(_) => Err(ApiError::new(403, "only the runner's owner can put an agent on it")),
        },
        _ => Err(ApiError::new(404, format!("no runner here has the id {runner}"))),
    }
}

async fn post_agent(State(app): Ctx, p: Principal, Json(b): Json<NewAgent>) -> Reply {
    let Who::Person(owner) = p.who else {
        return Err(ApiError::new(403, "an agent is made by the person who will own it"));
    };
    let runner = id(&b.runner)?;
    placeable(&app, p, runner).await?;
    let harness = b.harness.as_deref().filter(|h| !h.is_empty()).map(|h| label("harness", h)).transpose()?;
    let model = b.model.as_deref().filter(|m| !m.is_empty()).map(|m| label("model", m)).transpose()?;
    let n = db::NewActor {
        org: p.org,
        kind: "agent",
        handle: handle(&b.handle)?,
        name: name("name", &b.name)?,
        owner: Some(owner),
        runner: Some(runner),
        instructions: instructions(&b.instructions)?,
        harness,
        model,
        email: None,
        role: None,
    };
    let made = db::create_actor(&app.pool, n).await?;
    app.directory_changed(p.org);
    Ok(Json(json!(made)))
}

#[derive(Deserialize)]
struct AgentChange {
    handle: Option<String>,
    name: Option<String>,
    instructions: Option<String>,
    /// Empty clears it, which leaves the choice to the runner again.
    harness: Option<String>,
    model: Option<String>,
    /// The id of the runner to move it to.
    runner: Option<String>,
}

/// Rename an agent, change its instructions, harness or model, or move it to another runner. Its id stays, so nothing that points at it breaks.
/// Its runner hears of the change on the stream and starts the agent's next turn in a new session.
async fn update_agent(State(app): Ctx, p: Principal, Path(agent): Path<String>, Json(b): Json<AgentChange>) -> Reply {
    let Who::Person(owner) = p.who else {
        return Err(ApiError::new(403, "an agent is changed by the person who owns it"));
    };
    let agent = id(&agent)?;
    let ch = db::AgentChange {
        handle: b.handle.as_deref().map(handle).transpose()?,
        name: b.name.as_deref().map(|n| name("name", n)).transpose()?,
        instructions: b.instructions.as_deref().map(instructions).transpose()?,
        harness: b.harness.as_deref().map(|h| label("harness", h)).transpose()?,
        model: b.model.as_deref().map(|m| label("model", m)).transpose()?,
        runner: b.runner.as_deref().map(id).transpose()?,
    };
    if ch.handle.is_none()
        && ch.name.is_none()
        && ch.instructions.is_none()
        && ch.harness.is_none()
        && ch.model.is_none()
        && ch.runner.is_none()
    {
        return Err(ApiError::new(422, "say what to change: handle, name, instructions, harness, model or runner"));
    }
    if let Some(runner) = ch.runner {
        placeable(&app, p, runner).await?;
    }
    match db::update_agent(&app.pool, p.org, agent, owner, ch).await? {
        Some(a) => {
            app.directory_changed(p.org);
            Ok(Json(json!(a)))
        }
        None if app.actor(p.org, agent).await?.is_some_and(|a| a.kind == "agent") => {
            Err(ApiError::new(403, "only the agent's owner can change it"))
        }
        None => Err(ApiError::new(404, format!("no agent here has the id {agent}"))),
    }
}

/// An agent's instructions as they are, for its owner to change. An admin of the org is not shown them: they may hold
/// what its owner told it alone.
async fn agent_instructions(State(app): Ctx, p: Principal, Path(agent): Path<String>) -> Reply {
    let agent = id(&agent)?;
    match app.actor(p.org, agent).await? {
        Some(a) if a.kind == "agent" && a.removed_at.is_none() => match p.who {
            Who::Person(person) if a.owner_id == Some(person) => Ok(Json(json!({"instructions": a.instructions}))),
            _ => Err(ApiError::new(403, "an agent's instructions are shown to the person who owns it")),
        },
        _ => Err(ApiError::new(404, format!("no agent here has the id {agent}"))),
    }
}

/// What a runner starts an agent's session with: its instructions, and the harness and model it asks for, if any. In
/// the open build the instructions are the agent's one text; the closed fingerprint service answers this same question
/// with the rendered layers.
async fn startup(State(app): Ctx, p: Principal, Path(agent): Path<String>) -> Reply {
    let agent = sender(&app, p, Some(&agent)).await?;
    let mut startup = json!({"handle": agent.handle, "name": agent.name, "instructions": agent.instructions, "harness": agent.harness, "model": agent.model});
    // What the agent's modules add to a new session, after its instructions.
    let on = outside::on(&app, p.org, agent.id).await;
    let added = outside::ask(&app, p.org, agent.id, &on, "startup", json!({})).await;
    if !added.is_empty() {
        startup["context"] = json!(added);
    }
    // The tools of its connections. The runner hands them to the agent's program and brings each call back here
    // (`connections::call`), so neither is told an address or a key.
    let with_tools = on.iter().filter(|c| c.url.is_some() && c.tools.as_array().is_some_and(|t| !t.is_empty()));
    let tools: Vec<_> = with_tools.map(|c| json!({"connection": c.name, "title": c.title, "tools": c.tools})).collect();
    if !tools.is_empty() {
        startup["tools"] = json!(tools);
    }
    Ok(Json(startup))
}

#[derive(Deserialize)]
struct NewOrg {
    slug: String,
    name: String,
}

#[derive(Deserialize)]
struct Asks {
    paused: bool,
    reason: Option<String>,
    /// Leave each person their agents on their own computers: see `migrations/0016_only_own_computers.sql`.
    #[serde(default)]
    only_own: bool,
    /// With `only_own`: the runners that are on no computer of their owner's.
    #[serde(default)]
    hosted: Vec<Uuid>,
}

/// Pause asking agents in the org, or resume. The reason, if any, is handed back to whoever is refused.
async fn admin_asks(State(app): Ctx, _: Admin, Path(org): Path<String>, Json(b): Json<Asks>) -> Reply {
    let org = id(&org)?;
    let reason = b.reason.as_deref().map(str::trim).filter(|r| !r.is_empty());
    if !b.paused && reason.is_some() {
        return Err(ApiError::new(422, "a reason is only for pausing"));
    }
    if b.only_own && !b.paused || !b.hosted.is_empty() && !b.only_own {
        return Err(ApiError::new(422, "`only_own` is only for pausing, and `hosted` only for `only_own`"));
    }
    if reason.is_some_and(|r| r.chars().count() > 500) {
        return Err(ApiError::new(422, "a reason is at most 500 characters"));
    }
    // One that is not here would leave an agent answering that is meant to stop.
    let known = db::runner_asks(&app.pool, org, &b.hosted).await?;
    if let Some(no) = b.hosted.iter().find(|&&h| known.iter().all(|&(id, ..)| id != h)) {
        return Err(ApiError::new(422, format!("no runner of that space has the id {no}")));
    }
    let to = b.paused.then_some(db::Pausing { reason, only_own: b.only_own, hosted: &b.hosted });
    let now = db::set_asks_paused(&app.pool, org, to).await.map_err(|e| in_org(org, e))?;
    Ok(Json(json!({
        "id": org,
        "asks_paused_since": now.as_ref().map(|p| p.since),
        "asks_paused_reason": now.as_ref().and_then(|p| p.reason.as_deref()),
        "only_own": now.is_some_and(|p| p.only_own),
    })))
}

/// Told apart: a limit that is not given, which stays as it is, and one given as `null`, which is taken away.
fn given_or_null<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct NewLimits {
    /// The most people it has room for, the emails that are invited or may join among them.
    #[serde(default, deserialize_with = "given_or_null")]
    most_people: Option<Option<i32>>,
    /// When it closes.
    #[serde(default, deserialize_with = "given_or_null")]
    ends_at: Option<Option<chrono::DateTime<Utc>>>,
}

fn limits_of(org: Uuid, l: db::Limits) -> Json<Value> {
    let mut v = json!(l);
    v["id"] = json!(org);
    Json(v)
}

async fn admin_limits(State(app): Ctx, _: Admin, Path(org): Path<String>) -> Reply {
    let org = id(&org)?;
    Ok(limits_of(org, db::limits(&app.pool, org).await.map_err(|e| in_org(org, e))?))
}

/// Set how many people an org has room for and when it closes. An org over the new number keeps everyone it has.
async fn admin_set_limits(State(app): Ctx, _: Admin, Path(org): Path<String>, Json(b): Json<NewLimits>) -> Reply {
    let org = id(&org)?;
    if b.most_people.flatten().is_some_and(|n| !(1..=1_000_000).contains(&n)) {
        return Err(ApiError::new(422, "a space has room for 1 to 1000000 people, or `null` for no limit"));
    }
    let now = db::set_limits(&app.pool, org, b.most_people, b.ends_at).await.map_err(|e| in_org(org, e))?;
    // Tokens refused because it had ended are read again when next shown, and tokens taken until now are too: the other
    // instances hear of it, and this one does not answer before it holds here.
    app.proved();
    if b.ends_at.is_some() {
        app.forget_tokens_of(org);
    }
    Ok(limits_of(org, now))
}

/// Refuse to free or take the slug that `SB_OIDC_JOIN` names an org by. It is looked up at each sign-in, so another org
/// that came to have the slug would let in everyone the issuer signs in. Set to the org's id, it holds whatever the
/// org is called.
fn not_everyones(app: &App, slug: &str) -> Result<(), ApiError> {
    if app.everyone_joins() == Some(db::Said::Slug(slug)) {
        return Err(ApiError::new(
            409,
            format!("SB_OIDC_JOIN names an org by the slug {slug}: set it to the org's id first"),
        ));
    }
    Ok(())
}

/// Give an org another slug and name. Nothing in it changes, and whoever is signed in stays so.
async fn admin_rename_org(State(app): Ctx, _: Admin, Path(org): Path<String>, Json(b): Json<NewOrg>) -> Reply {
    let org = id(&org)?;
    let (slug, name) = (new_slug(&b.slug)?, name("name", &b.name)?);
    let (was, _) = db::org_info(&app.pool, org).await.map_err(|e| in_org(org, e))?;
    if was != slug {
        not_everyones(&app, &was)?;
        not_everyones(&app, slug)?;
    }
    db::rename_org(&app.pool, org, slug, name).await.map_err(|e| in_org(org, e))?;
    Ok(Json(json!({"id": org, "slug": slug, "name": name})))
}

/// Delete an org and everything in it, for good. Only one that has closed.
async fn admin_delete_org(State(app): Ctx, _: Admin, Path(org): Path<String>) -> Reply {
    let org = id(&org)?;
    let (slug, _) = db::org_info(&app.pool, org).await.map_err(|e| in_org(org, e))?;
    if app.everyone_joins().is_some_and(|e| e.is(org, &slug)) {
        return Err(ApiError::new(409, "SB_OIDC_JOIN names that org: change that setting first"));
    }
    // Gone on with if whoever asked hangs up, or one too large for their patience would never be deleted.
    let pool = app.pool.clone();
    let deleting = audit::spawn(async move { db::delete_org(&pool, org).await });
    let deleted =
        deleting.await.map_err(|_| ApiError::new(500, "the space could not be deleted"))?.map_err(|e| match e {
            diesel::result::Error::NotFound => ApiError::new(404, format!("no org has the id {org}")),
            // Something refers to it that is not deleted with it. That is ours to mend, and it is all still there.
            e => {
                tracing::error!("org {org} could not be deleted: {e}");
                ApiError::new(500, "the space could not be deleted, and nothing of it was")
            }
        })?;
    match deleted {
        db::Deleted::Gone => Ok(Json(json!({"id": org, "deleted": true}))),
        db::Deleted::Open => {
            Err(ApiError::new(409, "that space is open: only one that has closed is deleted. Set its `ends_at` first"))
        }
    }
}

async fn admin_org(State(app): Ctx, _: Admin, Json(b): Json<NewOrg>) -> Reply {
    Ok(Json(
        json!({"id": db::create_org(&app.pool, new_slug(&b.slug)?, name("name", &b.name)?).await?, "slug": b.slug}),
    ))
}

#[derive(Deserialize)]
struct Known {
    email: Option<String>,
    /// Who the issuer says has that email, by its `sub`.
    subject: Option<String>,
    slug: Option<String>,
}

/// The organizations an email is known to: where it is someone's who was not removed, or has an open invite. The
/// same answer `POST /v1/sign-in/organizations` gives the email's owner, for whoever runs the server. Or, by `slug`,
/// the organization of that name if there is one: `POST /v1/admin/orgs` says a name is taken but not by which id,
/// and whoever made it may not have heard the answer.
async fn admin_organizations(State(app): Ctx, _: Admin, Query(q): Query<Known>) -> Reply {
    let found = |organizations: Vec<(Uuid, String, String)>| -> Vec<Value> {
        organizations.into_iter().map(accounts::organization).collect()
    };
    let subject = match (q.subject.as_deref(), &app.oidc) {
        (Some(sub), Some(oidc)) => Some(oidc.subject(sub)),
        (Some(_), None) => return Err(ApiError::new(422, "this server has no issuer, so nobody has a `subject` here")),
        (None, _) => None,
    };
    let subject = subject.as_deref();
    match (accounts::given(q.email.as_deref())?, q.slug.as_deref()) {
        (Some(email), None) => {
            let organizations = found(db::orgs_of(&app.pool, &email, subject, true, app.everyone_joins()).await?);
            Ok(Json(json!({"email": email, "organizations": organizations})))
        }
        (None, Some(named)) if subject.is_none() => {
            let organizations = found(db::org_named(&app.pool, slug(named)?).await?.into_iter().collect());
            Ok(Json(json!({"slug": named, "organizations": organizations})))
        }
        _ => Err(ApiError::new(
            422,
            "say which: ?email= for those an email is known to, or ?slug= for the one of that name",
        )),
    }
}

#[derive(Deserialize)]
struct Called {
    handle: Option<String>,
}

/// The person of an org with this handle, if there is one, removed or not: for whoever made one and did not hear
/// its id. Never an agent, though agents and people share their handles.
async fn admin_people(State(app): Ctx, _: Admin, Path(org): Path<String>, Query(q): Query<Called>) -> Reply {
    let org = id(&org)?;
    let Some(called) = q.handle.as_deref() else {
        return Err(ApiError::new(422, "say who: ?handle="));
    };
    let called = handle(called)?;
    // Read anew: the directory kept in memory may be from before the person was made.
    app.forget_directory(org);
    let people: Vec<Value> = app
        .directory(org)
        .await?
        .by_id
        .values()
        .filter(|a| a.kind == "person" && a.handle == called)
        .map(|a| json!(**a))
        .collect();
    Ok(Json(json!({"handle": called, "people": people})))
}

#[derive(Deserialize)]
struct NewPerson {
    handle: String,
    name: String,
    /// Their email, if they are to sign in with it.
    email: Option<String>,
    /// How many days the person's first token lasts.
    days: Option<i64>,
}

/// Why making something in an org failed, when the org itself may be what is missing.
fn in_org(org: Uuid, e: diesel::result::Error) -> ApiError {
    match e {
        diesel::result::Error::NotFound
        | diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::ForeignKeyViolation, _) => {
            ApiError::new(404, format!("no org has the id {org}"))
        }
        e => e.into(),
    }
}

#[derive(Deserialize)]
struct Naming {
    handle: String,
    name: String,
}

/// Give a person of an org another handle and name: for a service that made them before they had said either.
async fn admin_name_person(
    State(app): Ctx,
    _: Admin,
    Path((org, them)): Path<(String, String)>,
    Json(b): Json<Naming>,
) -> Reply {
    let (org, them) = (id(&org)?, id(&them)?);
    let (handle, name) = (handle(&b.handle)?, name("name", &b.name)?);
    let now = db::name_person(&app.pool, org, them, handle, name).await.map_err(|e| match e {
        diesel::result::Error::NotFound => ApiError::new(404, format!("no person in that space has the id {them}")),
        e => e.into(),
    })?;
    app.directory_changed(org);
    Ok(Json(json!(now)))
}

async fn admin_person(State(app): Ctx, _: Admin, Path(org): Path<String>, Json(b): Json<NewPerson>) -> Reply {
    let org = id(&org)?;
    let email = accounts::given(b.email.as_deref())?;
    // Whoever the server's admin makes is an admin of their org: the first person of one must be, and can then
    // invite the rest as members.
    let n = db::NewActor {
        org,
        kind: "person",
        handle: handle(&b.handle)?,
        name: name("name", &b.name)?,
        owner: None,
        runner: None,
        instructions: "",
        harness: None,
        model: None,
        email: email.as_deref(),
        role: Some("admin"),
    };
    let expires_at = expiry(b.days)?;
    let made = db::create_actor(&app.pool, n).await.map_err(|e| in_org(org, e))?;
    app.directory_changed(org);
    let (token, t) = issue(&app, org, Who::Person(made.id), "", expires_at, None, None).await?;
    Ok(Json(json!({"id": made.id, "handle": b.handle, "token": token, "expires_at": t.expires_at})))
}

#[derive(Deserialize)]
struct NewRunner {
    name: String,
    /// How many days the runner's first token lasts.
    days: Option<i64>,
    /// For the admin, who must give it: the person whose runner it is.
    owner: Option<String>,
    /// Whether anyone in the org may ask the agents it hosts, and not its owner alone.
    #[serde(default)]
    open_to_org: bool,
}

async fn admin_runner(State(app): Ctx, _: Admin, Path(org): Path<String>, Json(b): Json<NewRunner>) -> Reply {
    let org = id(&org)?;
    let expires_at = expiry(b.days)?;
    let owner = b.owner.as_deref().map(id).transpose()?;
    // The admin's runners are not capped: the cap is on what a person can make for themself.
    if owner.is_none() {
        return Err(ApiError::new(422, format!("{SOMEBODYS}: say whose it is with `owner`")));
    }
    let id = match db::create_runner(&app.pool, org, name("name", &b.name)?, owner, b.open_to_org, None)
        .await
        .map_err(|e| in_org(org, e))?
    {
        db::RunnerMade::Made(id) => id,
        _ => return Err(ApiError::new(404, "no person in that space has the owner's id")),
    };
    let (token, t) = issue(&app, org, Who::Runner(id), "", expires_at, None, None).await?;
    Ok(Json(json!({
        "id": id,
        "name": b.name,
        "owner": owner,
        "open_to_org": b.open_to_org,
        "token": token,
        "expires_at": t.expires_at,
    })))
}

/// When a token made now for this many days expires. Every token expires.
fn expiry(days: Option<i64>) -> Result<chrono::DateTime<Utc>, ApiError> {
    match days.unwrap_or(TOKEN_DAYS) {
        d @ 1..=TOKEN_DAYS_MAX => Ok(Utc::now() + chrono::Duration::days(d)),
        d => Err(ApiError::new(422, format!("a token lasts 1 to {TOKEN_DAYS_MAX} days, not {d}"))),
    }
}

/// The days a token has left, counting a part of a day as a whole one: a token made for 90 days has 90 left, not 89,
/// and one in its last hours has 1, not 0.
fn days_left(left: chrono::Duration) -> i64 {
    (left.num_seconds() + 86_399).div_euclid(86_400)
}

/// Make a token. The secret is in the answer and nowhere else: only its hash is stored. With `by`, the caller who
/// asked: it is made only while the token they came with still works (see `db::revoke_all_tokens`).
async fn issue(
    app: &App,
    org: Uuid,
    who: Who,
    label: &str,
    expires_at: chrono::DateTime<Utc>,
    at_most: Option<i64>,
    by: Option<&Principal>,
) -> Result<(String, db::Token), ApiError> {
    if label.len() > 100 {
        return Err(ApiError::new(422, "a token's label is at most 100 bytes"));
    }
    if let Who::Person(person) = who
        && app.actor(org, person).await?.is_some_and(|a| a.removed_at.is_some())
    {
        return Err(ApiError::new(403, "that person was removed from the space"));
    }
    if let Who::Runner(runner) = who
        && db::runner_by_id(&app.pool, org, runner, app.limits.silent()).await?.is_some_and(|r| r.deleted_at.is_some())
    {
        return Err(ApiError::new(403, "that runner was removed"));
    }
    let token = new_token(who);
    let last_six = &token[token.len() - 6..];
    let t = db::store_token(
        &app.pool,
        &hash_token(&token),
        last_six,
        org,
        who,
        label,
        expires_at,
        at_most,
        by.map(|p| (p.who, p.token)),
    )
    .await
    .map_err(|e| match e {
        diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::ForeignKeyViolation, _) => {
            ApiError::new(404, "no one in that space has that id")
        }
        e => e.into(),
    })?;
    let whose = match who {
        Who::Person(_) => "that person",
        Who::Runner(_) => "that runner",
        Who::Service(_) => "that module",
    };
    match t {
        db::Stored::Made(t) => Ok((token, t)),
        db::Stored::Removed if matches!(who, Who::Service(_)) => Err(ApiError::new(403, "that module was removed")),
        // Removed between the look above and the writing: the removal has revoked every token, and this is not one more.
        db::Stored::Removed if matches!(who, Who::Runner(_)) => Err(ApiError::new(403, "that runner was removed")),
        db::Stored::Removed => Err(ApiError::new(403, "that person was removed from the space")),
        db::Stored::CallerRevoked => Err(ApiError::new(401, "the token this came with was revoked")),
        db::Stored::Full => Err(ApiError::new(
            409,
            format!(
                "{whose} already has {} tokens that work, the most a holder can make for themself; revoke one first",
                at_most.unwrap_or_default()
            ),
        )),
    }
}

/// A token as its maker sees it once: with the secret.
fn issued(token: String, t: &db::Token) -> Json<Value> {
    let mut v = json!(t);
    v["token"] = json!(token);
    Json(v)
}

/// Tokens listed for their holder: the one this request came with is marked.
fn listed(tokens: Vec<db::Token>, current: Option<Uuid>) -> Json<Value> {
    let now = Utc::now();
    let tokens: Vec<Value> = tokens
        .into_iter()
        .map(|t| {
            let mut v = json!(t);
            v["state"] = json!(if t.revoked_at.is_some() {
                "revoked"
            } else if t.expires_at <= now {
                "expired"
            } else {
                "active"
            });
            if Some(t.id) == current {
                v["current"] = json!(true);
            }
            v
        })
        .collect();
    Json(json!({"tokens": tokens}))
}

#[derive(Deserialize, Default)]
struct NewToken {
    #[serde(default)]
    label: String,
    days: Option<i64>,
    /// For the admin: whose token it is, a person's id or a runner's.
    person: Option<String>,
    runner: Option<String>,
}

#[derive(Deserialize)]
struct Which {
    /// For an org admin: every token of the org, not only the caller's.
    all: Option<String>,
}

/// Whether the caller is a person who is an admin of their org.
async fn is_org_admin(app: &App, p: Principal) -> Result<bool, ApiError> {
    Ok(matches!(p.who, Who::Person(me) if app.actor(p.org, me).await?.is_some_and(|a| a.is_admin())))
}

async fn my_tokens(State(app): Ctx, p: Principal, Query(q): Query<Which>) -> Reply {
    let all = q.all.is_some_and(|v| v != "0" && v != "false");
    if all && !is_org_admin(&app, p).await? {
        return Err(ApiError::new(403, "only an admin of the space can list everyone's tokens"));
    }
    Ok(listed(db::tokens(&app.pool, p.org, (!all).then_some(p.who)).await?, Some(p.token)))
}

/// How many working tokens a holder can have and still make another for themself. Moving to a new token needs two
/// at a time, and a person has one for each place they are signed in. A token in the wrong hands can make more of
/// its holder's, so this is how many it can leave behind; `revoke_all` stops every one of them.
///
/// Signing in, and the server's admin, are not held to it: a person who signs in often is never turned away.
fn most_tokens(who: Who) -> i64 {
    match who {
        Who::Person(_) => 50,
        Who::Runner(_) | Who::Service(_) => 5,
    }
}

/// Another token for the caller, so they can move to it and revoke the old one; or one for a runner they own.
async fn new_my_token(State(app): Ctx, p: Principal, b: Option<Json<NewToken>>) -> Reply {
    let b = b.map(|b| b.0).unwrap_or_default();
    let refused = || {
        ApiError::new(403, "a token is made for its caller, or for a runner of theirs; the admin makes them for others")
    };
    // A runner whose token ran out cannot renew it, so its owner can give it another.
    let who = match (b.person.as_deref(), b.runner.as_deref(), p.who) {
        (None, None, _) => p.who,
        (None, Some(runner), Who::Person(me)) => {
            let runner = id(runner)?;
            match db::runner_by_id(&app.pool, p.org, runner, app.limits.silent()).await? {
                Some(it) if it.owner_id == Some(me) => Who::Runner(runner),
                _ => return Err(refused()),
            }
        }
        _ => return Err(refused()),
    };
    let (token, t) = issue(&app, p.org, who, &b.label, expiry(b.days)?, Some(most_tokens(who)), Some(&p)).await?;
    Ok(issued(token, &t))
}

async fn revoke_my_token(State(app): Ctx, p: Principal, Path(token): Path<String>) -> Reply {
    let token = id(&token)?;
    // An org admin can revoke anyone's in the org. Everyone else, only their own.
    let whose = if is_org_admin(&app, p).await? { None } else { Some(p.who) };
    let t = db::revoke_token(&app.pool, p.org, token, whose)
        .await?
        .ok_or(ApiError::new(404, format!("you have no token with the id {token}")))?;
    app.forget_token(t.id);
    Ok(Json(json!(t)))
}

#[derive(Deserialize, Default)]
struct Whose {
    /// Someone else's: a person's id (for an org admin), a runner's (for its owner, or an org admin), or an
    /// connection's (for an org admin).
    person: Option<String>,
    runner: Option<String>,
    connection: Option<String>,
}

/// Whose tokens `b` names, in this org: nobody (None), or one person or one runner.
fn named(b: &Whose) -> Result<Option<Who>, ApiError> {
    match (b.person.as_deref(), b.runner.as_deref(), b.connection.as_deref()) {
        (None, None, None) => Ok(None),
        (Some(person), None, None) => Ok(Some(Who::Person(id(person)?))),
        (None, Some(runner), None) => Ok(Some(Who::Runner(id(runner)?))),
        (None, None, Some(connection)) => Ok(Some(Who::Service(id(connection)?))),
        _ => Err(ApiError::new(422, "say whose tokens: a person's id, a runner's or a module's, and only one")),
    }
}

/// The tokens of `who` that worked until now, all revoked, as the caller is told.
async fn revoke_all_of(app: &App, org: Uuid, who: Who) -> Reply {
    let revoked = db::revoke_all_tokens(&app.pool, org, who).await?;
    for t in &revoked {
        app.forget_token(*t);
    }
    Ok(Json(json!({"revoked": revoked})))
}

/// Stop every token of one holder at once: the caller's own, the one this request came with among them, or those of
/// a runner they own; an org admin, anyone's in the org. For when a token may be in the wrong hands: whoever has it
/// may have made more with it, and revoking them one by one leaves time to make another.
async fn revoke_all_my_tokens(State(app): Ctx, p: Principal, b: Option<Json<Whose>>) -> Reply {
    let who = match named(&b.map(|b| b.0).unwrap_or_default())? {
        None => p.who,
        Some(who) if who == p.who => who,
        Some(who) => {
            let owned = match (who, p.who) {
                (Who::Runner(runner), Who::Person(me)) => {
                    db::runner_by_id(&app.pool, p.org, runner, app.limits.silent())
                        .await?
                        .is_some_and(|it| it.owner_id == Some(me))
                }
                _ => false,
            };
            if !owned && !is_org_admin(&app, p).await? {
                return Err(ApiError::new(
                    403,
                    "you can revoke your own tokens and those of a runner you own; an admin of the space, anyone's",
                ));
            }
            who
        }
    };
    revoke_all_of(&app, p.org, who).await
}

async fn admin_revoke_all_tokens(State(app): Ctx, _: Admin, Path(org): Path<String>, Json(b): Json<Whose>) -> Reply {
    let who = named(&b)?.ok_or(ApiError::new(422, "say whose tokens: a person's id, a runner's or a module's"))?;
    revoke_all_of(&app, id(&org)?, who).await
}

#[derive(Deserialize)]
struct AuditQuery {
    /// Entries after this one, oldest first: for following the log.
    after: Option<i64>,
    /// Entries before this one, newest first: for reading back through it.
    before: Option<i64>,
    action: Option<String>,
    limit: Option<i64>,
}

/// A page of an org's audit log, or of the server's own for None. `more` says whether the log goes on past it.
async fn audit_page(app: &App, org: Option<Uuid>, q: AuditQuery) -> Reply {
    let page = match (q.after, q.before) {
        (Some(_), Some(_)) => return Err(ApiError::new(422, "say `after` or `before`, not both")),
        (Some(seq), None) => audit::Page::After(seq),
        (None, before) => audit::Page::Before(before),
    };
    let limit = q.limit.unwrap_or(100);
    if !(1..=1000).contains(&limit) {
        return Err(ApiError::new(422, "`limit` is from 1 to 1000"));
    }
    let mut entries = audit::read(&app.pool, org, page, q.action.as_deref(), limit + 1).await?;
    let more = entries.len() as i64 > limit;
    entries.truncate(limit as usize);
    Ok(Json(json!({"entries": entries, "more": more})))
}

/// The caller's org's audit log, for its admins.
async fn audit_log(State(app): Ctx, p: Principal, Query(q): Query<AuditQuery>) -> Reply {
    if !is_org_admin(&app, p).await? {
        return Err(ApiError::new(403, "only an admin of the space can read its audit log"));
    }
    audit_page(&app, Some(p.org), q).await
}

/// What was done to the server itself: orgs made, and admin tokens that were refused.
async fn admin_audit(State(app): Ctx, _: Admin, Query(q): Query<AuditQuery>) -> Reply {
    audit_page(&app, None, q).await
}

async fn admin_org_audit(State(app): Ctx, _: Admin, Path(org): Path<String>, Query(q): Query<AuditQuery>) -> Reply {
    audit_page(&app, Some(id(&org)?), q).await
}

async fn admin_tokens(State(app): Ctx, _: Admin, Path(org): Path<String>) -> Reply {
    Ok(listed(db::tokens(&app.pool, id(&org)?, None).await?, None))
}

async fn admin_new_token(State(app): Ctx, _: Admin, Path(org): Path<String>, Json(b): Json<NewToken>) -> Reply {
    let org = id(&org)?;
    let who = match (b.person.as_deref(), b.runner.as_deref()) {
        (Some(person), None) => Who::Person(id(person)?),
        (None, Some(runner)) => Who::Runner(id(runner)?),
        _ => return Err(ApiError::new(422, "say whose token it is: a person's id or a runner's, not both")),
    };
    if let Who::Person(person) = who
        && app.actor(org, person).await?.is_some_and(|a| a.kind != "person")
    {
        return Err(ApiError::new(422, "an agent has no token of its own: its runner signs in for it"));
    }
    let (token, t) = issue(&app, org, who, &b.label, expiry(b.days)?, None, None).await?;
    Ok(issued(token, &t))
}

async fn admin_revoke_token(State(app): Ctx, _: Admin, Path((org, token)): Path<(String, String)>) -> Reply {
    let (org, token) = (id(&org)?, id(&token)?);
    let t = db::revoke_token(&app.pool, org, token, None)
        .await?
        .ok_or(ApiError::new(404, format!("that space has no token with the id {token}")))?;
    app.forget_token(t.id);
    Ok(Json(json!(t)))
}

async fn stream(
    State(app): Ctx,
    p: Principal,
    Query(q): Query<StreamQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let lock = q.lock.filter(|l| matches!(p.who, Who::Runner(_)) && l.len() <= LOCK_MAX);
    let open = app.open_stream(p.who)?;
    // All of this comes before the stream is answered as open. Whoever opened it takes it that whatever happens from
    // then on comes down it, so where it starts is settled first, and so is hearing of its token's end.
    let revoked = app.revoked.subscribe();
    // Looked at again now that a revoke would be heard: one between the first look and here was not.
    let p = app.check(&p.hash).await?;
    // Subscribed before the seq is read, so nothing falls between the two.
    let live = app.hub.org(p.org).await?.tx.subscribe();
    let now = db::org_seq(&app.pool, p.org).await?;
    let start = Start { revoked, live, now };
    Ok(ws.on_upgrade(move |socket| async move {
        let stream = Uuid::now_v7();
        if let Err(e) = pump(socket, app.clone(), p, start, q.after, (q.keys_only, lock), stream).await {
            tracing::debug!("stream ended: {e}");
        }
        // However it ended, a runner whose stream this was is gone, unless it has opened another since.
        if let Who::Runner(id) = p.who
            && let Err(e) = db::runner_left(&app.pool, id, stream).await
        {
            tracing::warn!("could not record that runner {id} left: {e}");
        }
        drop(open);
    }))
}

/// Where a stream starts, settled before whoever opened it is told that it is open.
struct Start {
    /// Every token revoked since before this stream's own was last looked at.
    revoked: tokio::sync::broadcast::Receiver<Uuid>,
    /// What the org's channel has carried since before `now`.
    live: tokio::sync::broadcast::Receiver<crate::hub::Frame>,
    /// The org's seq.
    now: i64,
}

/// One connection: say hello, send everything stored after `after` that the caller may read, then send what the
/// org's channel carries that they may read. Without `after` the connection starts from now. A runner's stream,
/// named `stream`, says the runner is here, and `keys_only` is what it said of itself as it opened it.
///
/// What is stored is filtered by the database, with the reading rule. What passes live is filtered here, against the
/// caller's stays, which are read again whenever they may have changed: after catching up, when an event says one of
/// the caller's actors was added or removed, and the first time a conversation it has not heard of goes by (a new
/// conversation is made with its members and no event).
async fn pump(
    socket: WebSocket,
    app: Arc<App>,
    p: Principal,
    Start { mut revoked, mut live, now }: Start,
    after: Option<i64>,
    (keys_only, lock): (bool, Option<String>),
    stream: Uuid,
) -> anyhow::Result<()> {
    let (mut out, mut inp) = socket.split();
    let mut last = after.unwrap_or(now);
    // Before hello, so that a runner that has heard hello is already here to anyone who asks.
    if let Who::Runner(id) = p.who {
        db::runner_opened(&app.pool, id, stream, keys_only, lock.as_deref()).await?;
    }
    out.send(Message::Text(
        json!({"kind": "hello", "seq": now, "protocol": harbor_sdk::PROTOCOL, "version": harbor_sdk::VERSION})
            .to_string()
            .into(),
    ))
    .await?;
    let mut scope = db::Scope::default();
    // Conversations that went by and are not the caller's, so each is asked about once.
    let mut strangers: std::collections::HashSet<Uuid> = Default::default();

    let mut ping = tokio::time::interval(app.limits.ping);
    let mut heard = tokio::time::Instant::now();
    // Whether anything has come in since the last ping: only then is the runner seen again.
    let mut answered = false;
    let left = |p: &Principal| (p.good_until - Utc::now()).to_std().unwrap_or_default();
    let expires = tokio::time::sleep(left(&p));
    tokio::pin!(expires);
    let mut behind = true;
    loop {
        if behind {
            // Everything up to here is read from the database. The channel has whatever comes after.
            let upto = db::org_seq(&app.pool, p.org).await?;
            // Read after it: whoever was made by then is among them, so nothing asked of them by then is passed over.
            let readers = stream_readers(&app, p).await?;
            loop {
                let rows = db::events_for(&app.pool, p.org, &readers, last, Some(upto), 500).await?;
                let full = rows.len() == 500;
                for e in rows {
                    last = e.seq;
                    out.feed(Message::Text(serde_json::to_string(&e)?.into())).await?;
                }
                out.flush().await?;
                if !full {
                    break;
                }
            }
            last = last.max(upto);
            // Read after the backlog: a stay that ended meanwhile is then known to have ended.
            scope = db::scope(&app.pool, p.org, readers).await?;
            strangers.clear();
            behind = false;
        }
        tokio::select! {
            frame = live.recv() => match frame {
                Ok(mut f) => {
                    // Send this frame and whatever else is already waiting, then flush once.
                    loop {
                        if f.seq == 0 || f.seq > last {
                            if f.seq > 0 {
                                last = f.seq;
                            }
                            // One of the caller's actors was added or removed, or a runner may host a new agent, or a connection
                            // may be on for one more or one fewer.
                            let moved = f.about.is_some_and(|a| scope.actors.contains(&a) || (f.conversation.is_none() && matches!(p.who, Who::Runner(_) | Who::Service(_))));
                            let stranger = f.conversation.is_some_and(|c| !scope.knows(c) && !strangers.contains(&c));
                            if moved || stranger {
                                let readers = stream_readers(&app, p).await?;
                                scope = db::scope(&app.pool, p.org, readers).await?;
                                if moved {
                                    strangers.clear();
                                }
                                if let Some(c) = f.conversation.filter(|c| !scope.knows(*c)) {
                                    strangers.insert(c);
                                }
                            }
                            let others = f.only.is_some_and(|r| p.who != Who::Runner(r));
                            if !others && scope.reads(f.conversation, f.seq, f.task_owner) {
                                out.feed(Message::Text(f.json)).await?;
                            }
                        }
                        match live.try_recv() {
                            Ok(next) => f = next,
                            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                                app.metrics.streams_behind.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                behind = true;
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    out.flush().await?;
                }
                // This connection read too slowly and the channel moved on. Go back to the database from `last`.
                Err(RecvError::Lagged(_)) => {
                    app.metrics.streams_behind.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    behind = true;
                }
                Err(RecvError::Closed) => return Ok(()),
            },
            msg = inp.next() => match msg {
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                Some(Err(e)) => return Err(e.into()),
                Some(Ok(_)) => (heard, answered) = (tokio::time::Instant::now(), true),
            },
            _ = ping.tick() => {
                if heard.elapsed() > app.limits.silent() {
                    return Ok(());
                }
                out.send(Message::Ping(Default::default())).await?;
                // A runner is here for as long as it answers on its stream, and this is what says so.
                if let Who::Runner(id) = p.who
                    && std::mem::take(&mut answered)
                {
                    db::runner_seen(&app.pool, id, stream).await?;
                }
            }
            // The token this stream signed in with was revoked, or may have been: if it no longer holds, close.
            id = revoked.recv() => {
                let maybe = match id {
                    Ok(id) => id == p.token || id.is_nil(),
                    Err(RecvError::Lagged(_)) => true,
                    Err(RecvError::Closed) => return Ok(()),
                };
                if maybe {
                    match app.check(&p.hash).await {
                        // It holds, for as long as it is now said to: that may be sooner than when this stream opened.
                        Ok(now) => expires.as_mut().reset(tokio::time::Instant::now() + left(&now)),
                        Err(e) => return close(out, &e).await,
                    }
                }
            }
            // The token has run out, or the issuer's word for its holder has. That word may have been given again
            // since this stream opened, and then the stream stays for as long as the new one holds.
            () = &mut expires => match app.check(&p.hash).await {
                _ if p.expires_at <= Utc::now() => {
                    return close(out, &ApiError::new(401, "this token expired; ask for a new one")).await;
                }
                Ok(now) => expires.as_mut().reset(tokio::time::Instant::now() + left(&now)),
                Err(e) => return close(out, &e).await,
            },
        }
    }
}

/// Close a stream whose token could not be checked again, saying why. 4001 is "sign in again": the token was
/// revoked or has expired. 4002 is "show the issuer's word again": the token is good, and works once a fresh ID
/// token has been shown (`POST /v1/sign-in/proof`). Anything else that kept it from being checked, such as a
/// database that did not answer, is 1013, "try again later": the stream is closed all the same, since a token
/// that cannot be checked is not taken, but the client has nothing to put right.
async fn close(mut out: futures_util::stream::SplitSink<WebSocket, Message>, e: &ApiError) -> anyhow::Result<()> {
    let ApiError(status, why, needs) = e;
    let code = match (*status, *needs) {
        (StatusCode::UNAUTHORIZED, Some("proof")) => 4002,
        (StatusCode::UNAUTHORIZED, _) => 4001,
        _ => 1013,
    };
    let frame = axum::extract::ws::CloseFrame { code, reason: why.chars().take(120).collect::<String>().into() };
    out.send(Message::Close(Some(frame))).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::just_made(90 * 86_400 - 1, 90)]
    #[case::whole_days(7 * 86_400, 7)]
    #[case::a_second_over(7 * 86_400 + 1, 8)]
    #[case::its_last_hours(3_600, 1)]
    #[case::its_last_second(1, 1)]
    fn a_part_of_a_day_left_counts_as_a_day(#[case] seconds: i64, #[case] days: i64) {
        assert_eq!(days_left(chrono::Duration::seconds(seconds)), days);
    }
    use axum::http::StatusCode;

    #[rstest]
    #[case("fox")]
    #[case("a")]
    #[case("7up")]
    #[case("my_agent-2")]
    #[case(&"a".repeat(32))]
    fn good_handles(#[case] s: &str) {
        assert_eq!(handle(s).unwrap(), s);
    }

    #[rstest]
    #[case("")]
    #[case(&"a".repeat(33))]
    #[case("Fox")]
    #[case("_fox")]
    #[case("-fox")]
    #[case("fox bot")]
    #[case("fox.bot")]
    #[case("füchsin")]
    fn bad_handles(#[case] s: &str) {
        let e = handle(s).unwrap_err();
        assert_eq!(e.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(e.1.contains("cannot be a handle"), "{}", e.1);
    }

    #[rstest]
    #[case("claude")]
    #[case("gemini-3.8-flash")]
    #[case("openai/gpt-6:latest@eu")]
    #[case(&"m".repeat(100))]
    fn good_labels(#[case] s: &str) {
        assert_eq!(label("model", s).unwrap(), s);
    }

    /// A harness is looked up by its runner, never run: anything that reads as a command line is refused.
    #[rstest]
    #[case("sh -c 'rm -rf ~'")]
    #[case("claude;ls")]
    #[case("$(whoami)")]
    #[case("a|b")]
    #[case("back`tick`")]
    #[case(&"m".repeat(101))]
    fn bad_labels(#[case] s: &str) {
        let e = label("harness", s).unwrap_err();
        assert_eq!((e.0, e.1.contains("cannot be a harness")), (StatusCode::UNPROCESSABLE_ENTITY, true), "{}", e.1);
    }

    #[rstest]
    #[case("fox")]
    #[case("")]
    #[case("0190a6c2-3b1d")]
    fn names_are_not_ids(#[case] s: &str) {
        let e = id(s).unwrap_err();
        assert_eq!(e.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(e.1.contains("GET /v1/directory"), "the error says where ids come from: {}", e.1);
    }

    #[test]
    fn an_id_parses() {
        let u = Uuid::now_v7();
        assert_eq!(id(&u.to_string()).unwrap(), u);
    }

    fn parts(uri: &str, auth: Option<&str>) -> Parts {
        let mut r = axum::http::Request::builder().uri(uri);
        if let Some(a) = auth {
            r = r.header("authorization", a);
        }
        r.body(()).unwrap().into_parts().0
    }

    #[rstest]
    #[case::header("/v1/me", Some("Bearer abc"), Some("abc"))]
    #[case::header_wins("/v1/stream?token=url", Some("Bearer head"), Some("head"))]
    #[case::not_bearer("/v1/me", Some("Basic abc"), None)]
    #[case::bad_header_is_not_read_from_the_address("/v1/stream?token=url", Some("Basic abc"), None)]
    #[case::address("/v1/stream?after=3&token=url", None, Some("url"))]
    #[case::none("/v1/me", None, None)]
    #[case::no_query("/v1/stream", None, None)]
    #[case::not_on_another_route("/v1/me?token=url", None, None)]
    #[case::not_on_a_route_that_writes("/v1/messages?token=url", None, None)]
    #[case::not_on_a_longer_path("/v1/stream/x?token=url", None, None)]
    fn bearer_tokens(#[case] uri: &str, #[case] auth: Option<&str>, #[case] want: Option<&str>) {
        assert_eq!(bearer(&parts(uri, auth)).as_deref(), want);
    }

    #[rstest]
    #[case(None, Ok(TOKEN_DAYS))]
    #[case(Some(1), Ok(1))]
    #[case(Some(TOKEN_DAYS_MAX), Ok(TOKEN_DAYS_MAX))]
    #[case(Some(0), Err(()))]
    #[case(Some(-5), Err(()))]
    #[case(Some(TOKEN_DAYS_MAX + 1), Err(()))]
    fn token_lifetimes(#[case] days: Option<i64>, #[case] want: Result<i64, ()>) {
        let got = expiry(days)
            .map(|at| (at - Utc::now() + chrono::Duration::minutes(1)).num_days())
            .map_err(|e| assert_eq!(e.0, StatusCode::UNPROCESSABLE_ENTITY));
        assert_eq!(got, want);
    }
}
