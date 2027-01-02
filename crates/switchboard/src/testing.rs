//! For tests: a real switchboard on an empty database of its own, and helpers to make an org in it and call it as anyone.
//!
//! The schema is applied once, to a template database named after a hash of the migrations. Each server gets a copy
//! of it, which Postgres makes in milliseconds, so every test starts from an empty switchboard and tests run in
//! parallel. The copy is dropped with the last handle to the server.
//!
//! The server runs on a runtime of its own, not the test's, and that runtime is shut down before the database is
//! dropped. Dropping blocks the test's thread. On a test runtime with one thread that froze a server sharing it with
//! connections to Postgres half opened, and Postgres holds every `DROP DATABASE` in the cluster until such a
//! connection finishes or its 60 seconds to sign in run out.
//!
//! Postgres comes from SB_TEST_POSTGRES, without a database name (default: the `just test-db` container).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use diesel_async::{AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::postgres::Tls;

/// What every test server takes as its admin token.
pub const ADMIN_TOKEN: &str = "test-admin";

fn postgres() -> String {
    std::env::var("SB_TEST_POSTGRES").unwrap_or("postgres://harbor:harbor@127.0.0.1:54330".into())
}

async fn admin_connection() -> AsyncPgConnection {
    let url = format!("{}/postgres", postgres());
    crate::postgres::connect(&url, &Tls::system())
        .await
        .unwrap_or_else(|e| panic!("tests need Postgres at {url} (start it with `just test-db`): {e}"))
}

#[derive(diesel::QueryableByName)]
struct Name {
    #[diesel(sql_type = diesel::sql_types::Text)]
    datname: String,
}

/// A new database, copied from the template for the current migrations, which is made first if there is none yet.
async fn fresh_database() -> String {
    let mut c = admin_connection().await;
    let hash = Sha256::digest(
        crate::db::MIGRATIONS.iter().map(|(_, sql)| *sql).chain([crate::db::MIGRATION_TABLE]).collect::<String>(),
    );
    let template = format!("sb_template_{}", &format!("{hash:x}")[..16]);
    // nextest runs each test in a process of its own, and they start together: one makes the template, the rest wait.
    c.batch_execute("SELECT pg_advisory_lock(7306002)").await.unwrap();
    let names: Vec<Name> = diesel::sql_query("SELECT datname FROM pg_database WHERE datname LIKE 'sb\\_template\\_%'")
        .load(&mut c)
        .await
        .unwrap();
    if !names.iter().any(|n| n.datname == template) {
        // Templates for older migrations are no use to anyone now.
        for old in &names {
            c.batch_execute(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", old.datname)).await.unwrap();
        }
        c.batch_execute(&format!("CREATE DATABASE {template}")).await.unwrap();
        crate::db::migrate(&format!("{}/{template}", postgres()), &Tls::system())
            .await
            .expect("the migrations apply to an empty database");
    }
    c.batch_execute("SELECT pg_advisory_unlock(7306002)").await.unwrap();

    let name = format!("sb_test_{}", Uuid::new_v4().simple());
    // A copy cannot start while a connection to the template is still closing, as the migration's may be.
    for attempt in 0.. {
        match c.batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {template}")).await {
            Ok(()) => break,
            Err(e) if attempt < 50 && e.to_string().contains("being accessed by other users") => {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            Err(e) => panic!("could not copy the template database: {e}"),
        }
    }
    name
}

/// A switchboard on a database of its own. Clones are handles to the same one.
#[derive(Clone)]
pub struct TestServer(Arc<Server>);

struct Server {
    url: String,
    database_url: String,
    database: String,
    limits: crate::limit::Limits,
    accounts: Accounts,
    instances: Mutex<Vec<Instance>>,
}

/// The settings for signing in: the issuer a server trusts, if any, and the web origins it lets call it.
#[derive(Clone, Default)]
struct Accounts {
    oidc: Option<crate::OidcConfig>,
    origins: Vec<String>,
    audit: crate::audit_out::Out,
    telemetry: crate::telemetry::Usage,
    connections: Vec<String>,
}

/// One running switchboard: how to stop it, and the thread its runtime is on.
struct Instance {
    /// Where its metrics are served.
    metrics: String,
    stop: tokio::sync::oneshot::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        // The servers go first, and with them their connections to the database.
        for instance in self.instances.lock().unwrap().drain(..) {
            let _ = instance.stop.send(());
            let _ = instance.thread.join();
        }
        let database = self.database.clone();
        // Drop cannot await, so the database is dropped from a thread with a runtime of its own. FORCE is for a pool
        // the test itself still holds.
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let _ = admin_connection()
                    .await
                    .batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"))
                    .await;
            })
        })
        .join();
    }
}

/// Start a switchboard on this database, on a thread and runtime of its own. Gives its address.
fn instance(database_url: &str, limits: crate::limit::Limits, accounts: Accounts) -> (String, Instance) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let metrics = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let metrics_url = format!("http://{}/metrics", metrics.local_addr().unwrap());
    let cfg = crate::Config {
        database_url: database_url.into(),
        database_tls: Tls::system(),
        admin_token: ADMIN_TOKEN.into(),
        pool: 8,
        limits,
        oidc: accounts.oidc,
        allowed_origins: accounts.origins,
        metrics: Some(metrics),
        audit: accounts.audit,
        telemetry: accounts.telemetry,
        connection_origins: accounts.connections,
    };
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            tokio::select! {
                served = crate::serve(listener, cfg) => served.expect("the switchboard runs"),
                _ = stopped => {}
            }
        });
        runtime.shutdown_timeout(Duration::from_secs(2));
    });
    (url, Instance { metrics: metrics_url, stop, thread })
}

impl TestServer {
    /// A server with no rate limits, so that a test that posts quickly is not refused for it.
    pub async fn start() -> Self {
        Self::with_limits(crate::limit::Limits::off()).await
    }

    pub async fn with_limits(limits: crate::limit::Limits) -> Self {
        Self::with(limits, Accounts::default()).await
    }

    /// A server that trusts this issuer's ID tokens for this audience and lets pages at `origins` call it.
    pub async fn with_oidc(issuer: &str, audience: &str, amr: Option<&str>, origins: &[&str]) -> Self {
        let oidc = crate::OidcConfig {
            issuer: issuer.into(),
            audience: audience.into(),
            amr: amr.map(Into::into),
            email_assumed: false,
            everyone_joins: None,
            sessions: None,
        };
        Self::trusting(oidc, origins).await
    }

    /// A server that trusts an issuer as these settings say.
    pub async fn trusting(oidc: crate::OidcConfig, origins: &[&str]) -> Self {
        Self::with(
            crate::limit::Limits::off(),
            Accounts {
                oidc: Some(oidc),
                origins: origins.iter().map(|o| (*o).into()).collect(),
                ..Accounts::default()
            },
        )
        .await
    }

    /// A server that sends its audit log out as this says.
    pub async fn sending_audit(audit: crate::audit_out::Out) -> Self {
        Self::with(crate::limit::Limits::off(), Accounts { audit, ..Accounts::default() }).await
    }

    /// A server that may ask a connection at these origins.
    pub async fn asking(origins: &[&str]) -> Self {
        let connections = origins.iter().map(|o| (*o).into()).collect();
        Self::with(crate::limit::Limits::off(), Accounts { connections, ..Accounts::default() }).await
    }

    /// A server that sends usage reports as this says.
    pub async fn reporting_usage(telemetry: crate::telemetry::Usage) -> Self {
        Self::with(crate::limit::Limits::off(), Accounts { telemetry, ..Accounts::default() }).await
    }

    async fn with(limits: crate::limit::Limits, accounts: Accounts) -> Self {
        let database = fresh_database().await;
        let database_url = format!("{}/{database}", postgres());
        let (url, first) = instance(&database_url, limits.clone(), accounts.clone());
        Self(Arc::new(Server { url, database_url, database, limits, accounts, instances: Mutex::new(vec![first]) }))
    }

    pub fn url(&self) -> &str {
        &self.0.url
    }

    /// Start another instance on the same database, as a second server behind a load balancer, and give its address.
    pub async fn another(&self) -> String {
        let (url, another) = instance(&self.0.database_url, self.0.limits.clone(), self.0.accounts.clone());
        self.0.instances.lock().unwrap().push(another);
        url
    }

    /// What the first instance says at `/metrics`, as whoever runs it would read it.
    pub async fn metrics(&self) -> String {
        let url = self.0.instances.lock().unwrap()[0].metrics.clone();
        reqwest::get(url).await.expect("metrics are served").text().await.expect("metrics are text")
    }

    pub fn admin(&self) -> Client {
        Client::new(self.url(), ADMIN_TOKEN)
    }

    /// This server, as the conformance suite is pointed at one.
    pub fn target(&self) -> switchboard_conformance::Target {
        switchboard_conformance::Target::new(self.url(), ADMIN_TOKEN)
    }

    /// This server's database, for tools that connect to it themselves.
    pub fn database_url(&self) -> &str {
        &self.0.database_url
    }

    /// Take this server's database away, as one that is restarting: its connections end and no new one is let in.
    /// It comes back only once every connection is gone.
    pub async fn database_away(&self) {
        let database = &self.0.database;
        let mut c = admin_connection().await;
        c.batch_execute(&format!("ALTER DATABASE {database} ALLOW_CONNECTIONS false")).await.unwrap();
        #[derive(diesel::QueryableByName)]
        struct Left {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            n: i64,
        }
        // With a time to wait, Postgres answers only once the connection is gone, and false if it is not by then.
        let left: Left = diesel::sql_query(format!(
            "SELECT count(*) FILTER (WHERE NOT pg_terminate_backend(pid, 10000)) AS n \
             FROM pg_stat_activity WHERE datname = '{database}'"
        ))
        .get_result(&mut c)
        .await
        .unwrap();
        assert_eq!(left.n, 0, "every connection to the database ended");
    }

    /// Let connections in again, after `database_away`.
    pub async fn database_back(&self) {
        let database = &self.0.database;
        admin_connection()
            .await
            .batch_execute(&format!("ALTER DATABASE {database} ALLOW_CONNECTIONS true"))
            .await
            .unwrap();
    }

    /// Make it as if the issuer last vouched for everyone this long ago (`2 hours`), and have every open stream
    /// look at its token again, as it does when another instance says a token may have changed.
    pub async fn vouched(&self, ago: &str) {
        let mut c = self.pool().get().await.unwrap();
        c.batch_execute(&format!(
            "UPDATE proof SET at = now() - interval '{ago}'; SELECT pg_notify('sb_token', '{}')",
            Uuid::nil()
        ))
        .await
        .unwrap();
    }

    /// A pool on this server's database, for looking at what was stored.
    pub fn pool(&self) -> crate::db::Pool {
        crate::db::pool(&self.0.database_url, &Tls::system(), 2).unwrap()
    }

    /// An org with one person, `me`, and one runner, `local`.
    pub async fn org(&self, slug: &str) -> Org {
        let id = self.admin().post("/v1/admin/orgs", json!({"slug": slug, "name": slug})).await.ok()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let none = Client::new(self.url(), "");
        let mut org = Org {
            server: self.clone(),
            id,
            me: none.clone(),
            me_id: String::new(),
            runner: none,
            runner_id: String::new(),
        };
        (org.me, org.me_id) = org.person("me").await;
        (org.runner, org.runner_id) = org.new_runner("local").await;
        org
    }
}

/// An org on a test server: one person, `me`, and one runner, `local`, both signed in.
pub struct Org {
    pub server: TestServer,
    pub id: String,
    pub me: Client,
    pub me_id: String,
    pub runner: Client,
    pub runner_id: String,
}

impl Org {
    /// A server of its own with one org on it. The usual start of a test.
    pub async fn new() -> Self {
        TestServer::start().await.org("acme").await
    }

    pub fn url(&self) -> &str {
        self.server.url()
    }

    /// Another person in the org, signed in, and their id.
    pub async fn person(&self, handle: &str) -> (Client, String) {
        let p = self
            .server
            .admin()
            .post(&format!("/v1/admin/orgs/{}/people", self.id), json!({"handle": handle, "name": handle}))
            .await
            .ok();
        (Client::new(self.url(), p["token"].as_str().unwrap()), p["id"].as_str().unwrap().to_owned())
    }

    /// Another runner in the org, signed in, and its id. It is `me`'s, as every runner is one person's.
    pub async fn new_runner(&self, name: &str) -> (Client, String) {
        let r = self
            .server
            .admin()
            .post(&format!("/v1/admin/orgs/{}/runners", self.id), json!({"name": name, "owner": self.me_id}))
            .await
            .ok();
        (Client::new(self.url(), r["token"].as_str().unwrap()), r["id"].as_str().unwrap().to_owned())
    }

    /// An agent that `me` owns and `local` hosts, named after its handle. Gives its id.
    pub async fn agent(&self, handle: &str) -> String {
        self.agent_with(json!({"handle": handle})).await.ok()["id"].as_str().unwrap().to_owned()
    }

    /// `me` makes an agent from these fields, over the defaults: named after its handle and hosted on `local`.
    pub async fn agent_with(&self, fields: Value) -> Reply {
        let mut body = json!({"name": fields["handle"], "runner": self.runner_id});
        body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        self.me.post("/v1/agents", body).await
    }

    /// `me` says `text` to `to` in their direct conversation. Gives the stored event.
    pub async fn say(&self, to: &str, text: &str) -> Value {
        self.me.post("/v1/messages", json!({"to": [to], "text": text})).await.ok()
    }

    /// `me` asks agent `to` something. Gives the task that opened.
    pub async fn ask(&self, to: &str, text: &str) -> String {
        opened(&self.say(to, text).await)
    }

    /// The whole log, as `me` reads it.
    pub async fn log(&self) -> Vec<Value> {
        self.me.get("/v1/events?after=0&limit=1000").await.ok()["events"].as_array().unwrap().clone()
    }

    /// A task as the switchboard has it now.
    pub async fn task(&self, id: &str) -> Value {
        self.me.get(&format!("/v1/tasks/{id}")).await.ok()
    }
}

/// The client every test uses is the conformance suite's: the same HTTP and stream, and nothing else.
pub use switchboard_conformance::{Client, PATIENCE, Reply, Stream, opened};
