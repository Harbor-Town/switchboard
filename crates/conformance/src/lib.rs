//! The Harbor switchboard protocol, checked from outside.
//!
//! Every case here talks to a switchboard as any client does: HTTP up, the WebSocket stream down, and the server's
//! admin token to make the orgs it works in. Nothing reads a database or knows how a server is built, so the same
//! cases run against any server that says it implements `PROTOCOL.md`.
//!
//! A case checks what the protocol promises: statuses, shapes, order, and who may read what. It never checks the words
//! of an error. The protocol says those are for a person to read, and a client acts on the status.
//!
//! Each case makes an org of its own with a slug no other run will use, so cases run side by side on one server. No
//! route removes an org, so what they make stays: point the suite at a server you can throw away.

mod cases;
mod client;

use std::future::Future;
use std::pin::Pin;

use serde_json::{Value, json};

pub use client::{Client, PATIENCE, Reply, Stream, opened};

/// The server under test: where it is, and its admin token.
#[derive(Clone, Debug)]
pub struct Target {
    pub url: String,
    pub admin_token: String,
}

impl Target {
    pub fn new(url: &str, admin_token: &str) -> Self {
        Self { url: url.trim_end_matches('/').into(), admin_token: admin_token.into() }
    }

    pub fn admin(&self) -> Client {
        self.client(&self.admin_token)
    }

    /// A client holding this token, that waits out a 429 as the protocol says a client should.
    pub fn client(&self, token: &str) -> Client {
        Client::new(&self.url, token).patient()
    }
}

/// One check of the protocol.
#[derive(Clone, Copy)]
pub struct Case {
    /// `<part of the protocol>::<what it checks>`, such as `tasks::a_task_moves_once`.
    pub name: &'static str,
    run: fn(Target) -> Pin<Box<dyn Future<Output = ()>>>,
}

impl Case {
    /// Run it. A case that fails panics, with what it expected and what it got.
    pub async fn run(&self, target: Target) {
        (self.run)(target).await
    }
}

/// Every case, in the order PROTOCOL.md tells of them.
pub fn cases() -> Vec<Case> {
    cases::all()
}

/// An org of its own on the server under test, with one person, `me`, and one runner, `local`, both signed in.
pub struct Org {
    pub target: Target,
    pub id: String,
    pub slug: String,
    pub me: Client,
    pub me_id: String,
    pub runner: Client,
    pub runner_id: String,
}

impl Org {
    pub async fn new(target: &Target) -> Self {
        let slug = format!("conformance-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let id = target.admin().post("/v1/admin/orgs", json!({"slug": slug, "name": slug})).await.ok()["id"]
            .as_str()
            .expect("a space has an id")
            .to_owned();
        let none = target.client("");
        let mut org = Org {
            target: target.clone(),
            id,
            slug,
            me: none.clone(),
            me_id: String::new(),
            runner: none,
            runner_id: String::new(),
        };
        (org.me, org.me_id) = org.person("me").await;
        (org.runner, org.runner_id) = org.new_runner("local").await;
        org
    }

    pub fn url(&self) -> &str {
        &self.target.url
    }

    pub fn admin(&self) -> Client {
        self.target.admin()
    }

    /// Another person in the org, signed in, and their id.
    pub async fn person(&self, handle: &str) -> (Client, String) {
        let p = self
            .admin()
            .post(&format!("/v1/admin/orgs/{}/people", self.id), json!({"handle": handle, "name": handle}))
            .await
            .ok();
        (self.target.client(p["token"].as_str().unwrap()), p["id"].as_str().unwrap().to_owned())
    }

    /// Another runner in the org, signed in, and its id. It is `me`'s, as every runner is one person's.
    pub async fn new_runner(&self, name: &str) -> (Client, String) {
        let r = self
            .admin()
            .post(&format!("/v1/admin/orgs/{}/runners", self.id), json!({"name": name, "owner": self.me_id}))
            .await
            .ok();
        (self.target.client(r["token"].as_str().unwrap()), r["id"].as_str().unwrap().to_owned())
    }

    /// A client for this org's server holding this token.
    pub fn client(&self, token: &str) -> Client {
        self.target.client(token)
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

/// Each case as a test for `libtest-mimic`, run on a runtime of its own against the target `start` gives. `start` is
/// called once per case, so a harness can start a server for each; what it gives besides the target is kept until
/// the case is done.
pub fn trials<S: 'static>(
    start: impl Fn() -> Pin<Box<dyn Future<Output = (Target, S)>>> + Clone + Send + 'static,
) -> Vec<libtest_mimic::Trial> {
    cases()
        .into_iter()
        .map(|case| {
            let start = start.clone();
            libtest_mimic::Trial::test(case.name, move || {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                runtime.block_on(async {
                    let (target, keep) = start().await;
                    case.run(target).await;
                    drop(keep);
                });
                Ok(())
            })
        })
        .collect()
}
