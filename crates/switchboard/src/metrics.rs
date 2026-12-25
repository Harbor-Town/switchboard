//! What whoever runs a switchboard watches: `GET /metrics`, in the text format Prometheus reads and most monitoring
//! tools take. It is served on an address of its own (`SB_METRICS`), never on the one people and runners reach, and
//! needs no token: it says how busy the server is and names no person, org or message.
//!
//! Every label's values are few and fixed. A request is counted under the route it matched (`/v1/tasks/{id}`), never
//! under the path that was sent, so no caller can make the list grow.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::{MatchedPath, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::get;
use diesel_async::SimpleAsyncConnection;

use crate::App;

/// The upper bounds of a request's time, in seconds. The last bucket, for everything, is written as `+Inf`.
const BOUNDS: [f64; 11] = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];

/// How long a scrape waits for the database to answer before it says the database is not there.
const DATABASE_WAIT: Duration = Duration::from_secs(2);

/// How long requests of one kind took: how many fell under each bound, and their sum.
#[derive(Default)]
struct Times {
    under: [u64; BOUNDS.len()],
    count: u64,
    seconds: f64,
}

#[derive(Default)]
struct Requests {
    /// By method, route and status.
    answered: BTreeMap<(&'static str, String, u16), u64>,
    /// By method and route.
    took: BTreeMap<(&'static str, String), Times>,
}

pub struct Metrics {
    /// When this process started, in seconds since 1970.
    started: f64,
    requests: Mutex<Requests>,
    /// Streams that have been opened, ever. How many are open now is counted where they are limited.
    pub streams_opened: AtomicU64,
    /// Times a stream read too slowly to keep up and went back to the database for what it missed.
    pub streams_behind: AtomicU64,
    /// Whether the connection that hears the other instances is up, and how many times it has been made.
    pub listening: AtomicBool,
    pub listens: AtomicU64,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            started: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()),
            requests: Mutex::default(),
            streams_opened: AtomicU64::new(0),
            streams_behind: AtomicU64::new(0),
            listening: AtomicBool::new(false),
            listens: AtomicU64::new(0),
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
    fn answered(&self, method: &'static str, route: &str, status: u16, took: Duration) {
        let seconds = took.as_secs_f64();
        let mut r = self.requests.lock().unwrap();
        *r.answered.entry((method, route.to_owned(), status)).or_default() += 1;
        let t = r.took.entry((method, route.to_owned())).or_default();
        for (under, bound) in t.under.iter_mut().zip(BOUNDS) {
            if seconds <= bound {
                *under += 1;
            }
        }
        t.count += 1;
        t.seconds += seconds;
    }
}

/// Counts every request the router answers, and how long the answer took. A stream is counted when it is opened:
/// its answer is the switch to a WebSocket, not the stream's whole life.
pub async fn count(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let method = method(req.method());
    // A path no route matched is one a caller made up, so all of them are counted as one.
    let route = req.extensions().get::<MatchedPath>().map_or_else(|| "unmatched".to_owned(), |p| p.as_str().to_owned());
    let start = Instant::now();
    let response = next.run(req).await;
    app.metrics.answered(method, &route, response.status().as_u16(), start.elapsed());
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
        head(&mut out, "sb_http_requests_total", "counter", "Requests answered, by method, route and status.");
        for ((method, route, status), n) in &r.answered {
            let _ = writeln!(
                out,
                "sb_http_requests_total{{method=\"{method}\",route=\"{route}\",status=\"{status}\"}} {n}"
            );
        }
        head(&mut out, "sb_http_request_seconds", "histogram", "How long an answer took, by method and route.");
        for ((method, route), t) in &r.took {
            let labels = format!("method=\"{method}\",route=\"{route}\"");
            for (under, bound) in t.under.iter().zip(BOUNDS) {
                let _ = writeln!(out, "sb_http_request_seconds_bucket{{{labels},le=\"{bound}\"}} {under}");
            }
            let _ = writeln!(out, "sb_http_request_seconds_bucket{{{labels},le=\"+Inf\"}} {}", t.count);
            let _ = writeln!(out, "sb_http_request_seconds_sum{{{labels}}} {}", t.seconds);
            let _ = writeln!(out, "sb_http_request_seconds_count{{{labels}}} {}", t.count);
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
    one(
        &mut out,
        "sb_orgs_live",
        "gauge",
        "Orgs this instance is sending events for: those that have had a stream since it started.",
        app.hub.live(),
    );
    one(
        &mut out,
        "sb_listening",
        "gauge",
        "1 while the connection that hears the other instances is up. At 0, what they post arrives late or not at all.",
        u8::from(app.metrics.listening.load(Ordering::Relaxed)),
    );
    one(
        &mut out,
        "sb_listens_total",
        "counter",
        "Times that connection has been made. More than 1 means it was lost and made again.",
        app.metrics.listens.load(Ordering::Relaxed),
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
    let up = tokio::time::timeout(DATABASE_WAIT, async {
        let mut c = app.pool.get().await.ok()?;
        c.batch_execute("SELECT 1").await.ok()
    })
    .await
    .is_ok_and(|answered| answered.is_some());
    one(&mut out, "sb_db_up", "gauge", "1 if Postgres answered this scrape within two seconds.", u8::from(up));
    one(
        &mut out,
        "sb_db_ping_seconds",
        "gauge",
        "How long Postgres took to answer this scrape, a free connection included.",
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
