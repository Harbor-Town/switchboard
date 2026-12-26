//! What whoever runs a switchboard watches: `GET /metrics`, in the text format Prometheus reads and most monitoring
//! tools take. It is served on an address of its own (`SB_METRICS`), never on the one people and runners reach, and
//! needs no token: it says how busy the server is and names no person, org or message.
//!
//! Every label's values are few and fixed. A request is counted under the route it matched (`/v1/tasks/{id}`), never
//! under the path that was sent, so no caller can make the list grow.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::{MatchedPath, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::get;
use diesel_async::{AsyncPgConnection, SimpleAsyncConnection};

use crate::App;
use crate::postgres::{self, Tls};

/// The upper bounds of a request's time, in seconds. The last bucket, for everything, is written as `+Inf`.
const BOUNDS: [f64; 11] = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];

/// How long a scrape waits for the database to answer before it says the database is not there.
const DATABASE_WAIT: Duration = Duration::from_secs(2);

/// The upper bounds of how long a task waited or ran, in seconds: a turn is seconds to an hour, not milliseconds.
const TASK_BOUNDS: [f64; 9] = [1.0, 5.0, 15.0, 30.0, 60.0, 300.0, 900.0, 3600.0, 14400.0];

/// How long things of one kind took: how many fell under each bound, and their sum.
struct Times<const N: usize = { BOUNDS.len() }> {
    under: [u64; N],
    count: u64,
    seconds: f64,
}

impl<const N: usize> Default for Times<N> {
    fn default() -> Self {
        Self { under: [0; N], count: 0, seconds: 0.0 }
    }
}

impl<const N: usize> Times<N> {
    fn took(&mut self, bounds: [f64; N], seconds: f64) {
        for (under, bound) in self.under.iter_mut().zip(bounds) {
            if seconds <= bound {
                *under += 1;
            }
        }
        self.count += 1;
        self.seconds += seconds;
    }

    /// The histogram's lines under `name`, with `labels` on each: either empty or ending in a comma.
    fn write(&self, out: &mut String, name: &str, labels: &str, bounds: [f64; N]) {
        for (under, bound) in self.under.iter().zip(bounds) {
            let _ = writeln!(out, "{name}_bucket{{{labels}le=\"{bound}\"}} {under}");
        }
        let _ = writeln!(out, "{name}_bucket{{{labels}le=\"+Inf\"}} {}", self.count);
        let bare = labels.trim_end_matches(',');
        let bare = if bare.is_empty() { String::new() } else { format!("{{{bare}}}") };
        let _ = writeln!(out, "{name}_sum{bare} {}", self.seconds);
        let _ = writeln!(out, "{name}_count{bare} {}", self.count);
    }
}

/// How a task was closed, as its reply says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    Answered,
    Stopped,
    Failed,
}

/// Tasks this instance was asked to open, start and close. An instance counts what it was asked itself, so the
/// instances' numbers add up to the server's.
#[derive(Default)]
struct Tasks {
    opened: u64,
    started: u64,
    /// Answered, stopped, failed.
    closed: [u64; 3],
    /// From a task being opened to its turn starting: how long it waited for a runner.
    waited: Times<{ TASK_BOUNDS.len() }>,
    /// From a turn starting to its reply.
    ran: Times<{ TASK_BOUNDS.len() }>,
}

#[derive(Default)]
struct Requests {
    /// By method, route and status.
    answered: BTreeMap<(&'static str, String, u16), u64>,
    /// By method and route.
    took: BTreeMap<(&'static str, String), Times>,
}

/// What is counted of the audit log sent to one place.
#[derive(Default)]
pub struct AuditOut {
    /// Entries the place took.
    pub sent: AtomicU64,
    /// Times it could not be sent to.
    pub failed: AtomicU64,
    /// Entries it has not taken yet, as of the last look.
    pub waiting: AtomicU64,
}

pub struct Metrics {
    /// When this process started, in seconds since 1970.
    started: f64,
    requests: Mutex<Requests>,
    tasks: Mutex<Tasks>,
    /// When the connection that hears the other instances last heard anything, its own probe included, in seconds
    /// since 1970. 0 until it has.
    pub heard_at: AtomicU64,
    /// The audit log as it is sent out (src/audit_out.rs), by the place it is sent to. Empty when it is sent nowhere.
    audit_out: Mutex<BTreeMap<&'static str, Arc<AuditOut>>>,
    /// Streams that have been opened, ever. How many are open now is counted where they are limited.
    pub streams_opened: AtomicU64,
    /// Times a stream read too slowly to keep up and went back to the database for what it missed.
    pub streams_behind: AtomicU64,
    /// Whether the connection that hears the other instances is up, and how many times it has been made.
    pub listening: tokio::sync::watch::Sender<bool>,
    pub listens: AtomicU64,
    /// Where Postgres is, and the one connection a scrape asks it on. It is not one of the pool's: with every one of
    /// those busy the database is slow to reach, not gone, and `sb_db_waiting` is what says so.
    pub database: Option<(String, Tls)>,
    ping: tokio::sync::Mutex<Option<AsyncPgConnection>>,
    /// What `/readyz` last found, and how many times it has asked.
    ready: tokio::sync::Mutex<bool>,
    ready_asked: AtomicU64,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            started: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()),
            requests: Mutex::default(),
            tasks: Mutex::default(),
            heard_at: AtomicU64::new(0),
            audit_out: Mutex::default(),
            streams_opened: AtomicU64::new(0),
            streams_behind: AtomicU64::new(0),
            listening: tokio::sync::watch::Sender::new(false),
            listens: AtomicU64::new(0),
            database: None,
            ping: tokio::sync::Mutex::default(),
            ready: tokio::sync::Mutex::default(),
            ready_asked: AtomicU64::new(0),
        }
    }
}

/// A method as a label: the ones the routes take, and one name for anything else a caller may send.
fn method(m: &axum::http::Method) -> &'static str {
    match m.as_str() {
        "GET" => "GET",
        "POST" => "POST",
        "PUT" => "PUT",
        "DELETE" => "DELETE",
        "OPTIONS" => "OPTIONS",
        "HEAD" => "HEAD",
        _ => "other",
    }
}

impl Metrics {
    /// Whether Postgres answers, for `/readyz`. One caller asks at a time, and those that waited for it take what
    /// it found, so that many asking at once are one question to the database and none of them waits out its two
    /// seconds behind the others. A caller that waited for nobody always asks.
    pub async fn ready(&self) -> bool {
        let asked = self.ready_asked.load(Ordering::Acquire);
        let mut found = self.ready.lock().await;
        if self.ready_asked.load(Ordering::Acquire) == asked {
            *found = self.database_answers().await;
            self.ready_asked.fetch_add(1, Ordering::Release);
        }
        *found
    }

    /// Whether Postgres answers within two seconds, for a scrape and for `/readyz`.
    pub async fn database_answers(&self) -> bool {
        tokio::time::timeout(DATABASE_WAIT, self.ping()).await.unwrap_or(false)
    }

    /// Whether Postgres answers on the scrape's own connection, which is made on the first scrape and again after
    /// any that failed. It is put back only once it has answered, so one a scrape gave up on is never asked again.
    async fn ping(&self) -> bool {
        let mut kept = self.ping.lock().await;
        let mut c = match (kept.take(), &self.database) {
            (Some(c), _) => c,
            (None, Some((url, tls))) => match postgres::connect(url, tls).await {
                Ok(c) => c,
                Err(_) => return false,
            },
            (None, None) => return false,
        };
        let answered = c.batch_execute("SELECT 1").await.is_ok();
        if answered {
            *kept = Some(c);
        }
        answered
    }

    fn answered(&self, method: &'static str, route: &str, status: u16, took: Duration) {
        let seconds = took.as_secs_f64();
        let mut r = self.requests.lock().unwrap();
        *r.answered.entry((method, route.to_owned(), status)).or_default() += 1;
        r.took.entry((method, route.to_owned())).or_default().took(BOUNDS, seconds);
    }

    /// Tasks were opened by a message.
    pub fn tasks_opened(&self, n: usize) {
        self.tasks.lock().unwrap().opened += n as u64;
    }

    /// A task's turn started, this long after the task was opened.
    pub fn task_started(&self, waited: Option<Duration>) {
        let mut t = self.tasks.lock().unwrap();
        t.started += 1;
        if let Some(waited) = waited {
            t.waited.took(TASK_BOUNDS, waited.as_secs_f64());
        }
    }

    /// A task was closed. `ran` is how long its turn took, for a task whose turn started.
    pub fn task_closed(&self, how: Closed, ran: Option<Duration>) {
        let mut t = self.tasks.lock().unwrap();
        t.closed[how as usize] += 1;
        if let Some(ran) = ran {
            t.ran.took(TASK_BOUNDS, ran.as_secs_f64());
        }
    }

    /// The counts for a place the audit log is sent to.
    pub fn audit_out(&self, to: &'static str) -> Arc<AuditOut> {
        self.audit_out.lock().unwrap().entry(to).or_default().clone()
    }

    /// The connection that hears the other instances heard something just now.
    pub fn heard(&self) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        self.heard_at.store(now, Ordering::Relaxed);
    }
}

/// The status a request is counted under when its caller went away before it was answered. No answer has it.
const GAVE_UP: u16 = 499;

/// One request being answered. It is counted when this is dropped, which is also what happens when the caller goes
/// away first: the slowest requests are the ones most often given up on, and they are the ones to see.
struct Counted {
    app: Arc<App>,
    method: &'static str,
    route: String,
    start: Instant,
    status: u16,
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.app.metrics.answered(self.method, &self.route, self.status, self.start.elapsed());
    }
}

/// Counts every request the router is asked, and how long the answer took. A stream is counted when it is opened:
/// its answer is the switch to a WebSocket, not the stream's whole life.
pub async fn count(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let method = method(req.method());
    // A path no route matched is one a caller made up, so all of them are counted as one.
    let route = req.extensions().get::<MatchedPath>().map_or_else(|| "unmatched".to_owned(), |p| p.as_str().to_owned());
    let mut counted = Counted { app, method, route, start: Instant::now(), status: GAVE_UP };
    let response = next.run(req).await;
    counted.status = response.status().as_u16();
    response
}

/// The router for the address metrics are served on: `/metrics` and nothing else.
pub fn router(app: Arc<App>) -> Router {
    Router::new().route("/metrics", get(metrics)).with_state(app)
}

async fn metrics(State(app): State<Arc<App>>) -> ([(axum::http::HeaderName, &'static str); 1], String) {
    ([(axum::http::header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")], render(&app).await)
}

/// One metric's heading: what it is and its type.
fn head(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
}

/// A whole metric with one value and no labels.
fn one(out: &mut String, name: &str, kind: &str, help: &str, value: impl std::fmt::Display) {
    head(out, name, kind, help);
    let _ = writeln!(out, "{name} {value}");
}

/// Everything, as text. Asks the database one question, to say whether it answers and how fast.
pub async fn render(app: &App) -> String {
    let mut out = String::new();
    head(&mut out, "sb_build_info", "gauge", "The switchboard's version and the protocol it speaks.");
    let _ =
        writeln!(out, "sb_build_info{{version=\"{}\",protocol=\"{}\"}} 1", harbor_sdk::VERSION, harbor_sdk::PROTOCOL);
    one(
        &mut out,
        "process_start_time_seconds",
        "gauge",
        "When this process started, in seconds since 1970.",
        app.metrics.started,
    );

    {
        let r = app.metrics.requests.lock().unwrap();
        head(
            &mut out,
            "sb_http_requests_total",
            "counter",
            "Requests, by method, route and status. 499 is a caller that went away before the answer.",
        );
        for ((method, route, status), n) in &r.answered {
            let _ = writeln!(
                out,
                "sb_http_requests_total{{method=\"{method}\",route=\"{route}\",status=\"{status}\"}} {n}"
            );
        }
        head(&mut out, "sb_http_request_seconds", "histogram", "How long an answer took, by method and route.");
        for ((method, route), t) in &r.took {
            let labels = format!("method=\"{method}\",route=\"{route}\",");
            t.write(&mut out, "sb_http_request_seconds", &labels, BOUNDS);
        }
    }

    {
        let t = app.metrics.tasks.lock().unwrap();
        one(&mut out, "sb_tasks_opened_total", "counter", "Tasks opened: an agent was asked something.", t.opened);
        one(&mut out, "sb_tasks_started_total", "counter", "Tasks whose turn a runner started.", t.started);
        head(
            &mut out,
            "sb_tasks_closed_total",
            "counter",
            "Tasks closed, by how: answered, stopped by someone, or failed.",
        );
        for (how, n) in ["answered", "stopped", "failed"].iter().zip(t.closed) {
            let _ = writeln!(out, "sb_tasks_closed_total{{outcome=\"{how}\"}} {n}");
        }
        head(
            &mut out,
            "sb_task_wait_seconds",
            "histogram",
            "How long a task waited from being opened until a runner started its turn.",
        );
        t.waited.write(&mut out, "sb_task_wait_seconds", "", TASK_BOUNDS);
        head(&mut out, "sb_task_run_seconds", "histogram", "How long a turn took, from its start to its reply.");
        t.ran.write(&mut out, "sb_task_run_seconds", "", TASK_BOUNDS);
    }

    {
        let places = app.metrics.audit_out.lock().unwrap();
        if !places.is_empty() {
            let each = [
                ("sb_audit_out_sent_total", "counter", "Audit entries a place they are sent to has taken."),
                ("sb_audit_out_failed_total", "counter", "Times the audit log could not be sent to a place."),
                (
                    "sb_audit_out_waiting",
                    "gauge",
                    "Audit entries a place has not taken yet. One that stays above 0 is not receiving the log.",
                ),
            ];
            for (name, kind, help) in each {
                head(&mut out, name, kind, help);
                for (to, counted) in places.iter() {
                    let n = match name {
                        "sb_audit_out_sent_total" => &counted.sent,
                        "sb_audit_out_failed_total" => &counted.failed,
                        _ => &counted.waiting,
                    };
                    let _ = writeln!(out, "{name}{{to=\"{to}\"}} {}", n.load(Ordering::Relaxed));
                }
            }
        }
    }

    let (people, runners) = app.streams_open();
    head(&mut out, "sb_streams_open", "gauge", "Streams open on this instance now, by who holds them.");
    let _ = writeln!(out, "sb_streams_open{{who=\"person\"}} {people}\nsb_streams_open{{who=\"runner\"}} {runners}");
    one(
        &mut out,
        "sb_streams_opened_total",
        "counter",
        "Streams opened on this instance.",
        app.metrics.streams_opened.load(Ordering::Relaxed),
    );
    one(
        &mut out,
        "sb_streams_behind_total",
        "counter",
        "Times a stream read too slowly to keep up and went back to the database for what it missed.",
        app.metrics.streams_behind.load(Ordering::Relaxed),
    );
    one(&mut out, "sb_orgs_live", "gauge", "Orgs with a stream open on this instance now.", app.hub.live());
    one(
        &mut out,
        "sb_listening",
        "gauge",
        "1 while the connection that hears the other instances is up. At 0, what they post arrives late or not at all.",
        u8::from(*app.metrics.listening.borrow()),
    );
    one(
        &mut out,
        "sb_listens_total",
        "counter",
        "Times that connection has been made. More than 1 means it was lost and made again.",
        app.metrics.listens.load(Ordering::Relaxed),
    );
    one(
        &mut out,
        "sb_listen_heard_timestamp_seconds",
        "gauge",
        "When that connection last heard anything, in seconds since 1970. The server asks it every few seconds, so one that falls behind the clock is dead and about to be made again.",
        app.metrics.heard_at.load(Ordering::Relaxed),
    );

    let pool = app.pool.status();
    head(&mut out, "sb_db_connections", "gauge", "Connections to Postgres: the most kept, those open, and those idle.");
    let _ = writeln!(
        out,
        "sb_db_connections{{state=\"max\"}} {}\nsb_db_connections{{state=\"open\"}} {}\nsb_db_connections{{state=\"idle\"}} {}",
        pool.max_size, pool.size, pool.available
    );
    one(&mut out, "sb_db_waiting", "gauge", "Requests waiting for a connection to Postgres.", pool.waiting);
    let start = Instant::now();
    let up = app.metrics.database_answers().await;
    one(
        &mut out,
        "sb_db_up",
        "gauge",
        "1 if Postgres answered this scrape within two seconds, on a connection kept for scrapes.",
        u8::from(up),
    );
    one(
        &mut out,
        "sb_db_ping_seconds",
        "gauge",
        "How long Postgres took to answer this scrape.",
        start.elapsed().as_secs_f64(),
    );
    out
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn a_request_is_counted_under_every_bound_it_fits() {
        let m = Metrics::default();
        m.answered("GET", "/v1/me", 200, Duration::from_millis(30));
        m.answered("GET", "/v1/me", 401, Duration::from_secs(20));
        let r = m.requests.lock().unwrap();
        let t = &r.took[&("GET", "/v1/me".to_owned())];
        assert_eq!((t.under, t.count), ([0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1], 2));
        assert_eq!(
            r.answered.iter().map(|((_, _, status), n)| (*status, *n)).collect::<Vec<_>>(),
            vec![(200, 1), (401, 1)]
        );
    }

    #[test]
    fn a_method_nobody_serves_has_one_name() {
        assert_eq!(method(&axum::http::Method::from_bytes(b"PURGE").unwrap()), "other");
        assert_eq!(method(&axum::http::Method::PUT), "PUT");
    }
}
