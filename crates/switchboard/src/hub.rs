//! Fan-out. One broadcast channel per org carries every event of that org to every open connection, and each
//! connection sends on what its caller may read.
//!
//! There is one path into the channel: a tail task per org that reads rows after its cursor from the database, in seq
//! order. A post on this instance pokes the tail; a post on another instance pokes it through LISTEN/NOTIFY. Because
//! every write takes the org's row lock before its seq, an org's events commit in seq order, so "read everything after the cursor" never skips a row, and
//! connections on every instance see the same order.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::Utf8Bytes;
use tokio::sync::{Notify, broadcast};
use uuid::Uuid;

use crate::db::{self, Pool};

/// One thing to push: a stored event with its seq, or something passing (seq 0) that is never stored or replayed.
#[derive(Clone)]
pub struct Frame {
    pub seq: i64,
    pub json: Utf8Bytes,
    /// What a connection needs to decide whether its caller may read this: the conversation it is in, who owns its
    /// task, and whose place in the org it changes (see `Tailed::about`).
    pub conversation: Option<Uuid>,
    pub task_owner: Option<Uuid>,
    pub about: Option<Uuid>,
    /// Nobody but this runner is sent it.
    pub only: Option<Uuid>,
}

pub struct OrgHub {
    pub tx: broadcast::Sender<Frame>,
    poke: Notify,
    /// The org is gone, and the tail ends.
    over: AtomicBool,
}

pub struct Hub {
    pool: Pool,
    orgs: Mutex<HashMap<Uuid, Arc<OrgHub>>>,
}

impl Hub {
    pub fn new(pool: Pool) -> Arc<Self> {
        Arc::new(Self { pool, orgs: Mutex::new(HashMap::new()) })
    }

    /// The org's channel, started on first use. Its tail begins at the org's current seq: a connection reads anything
    /// older from the database itself.
    pub async fn org(self: &Arc<Self>, org: Uuid) -> Result<Arc<OrgHub>, diesel::result::Error> {
        if let Some(h) = self.orgs.lock().unwrap().get(&org) {
            return Ok(h.clone());
        }
        let cursor = db::org_seq(&self.pool, org).await?;
        let mut orgs = self.orgs.lock().unwrap();
        if let Some(h) = orgs.get(&org) {
            return Ok(h.clone());
        }
        let hub =
            Arc::new(OrgHub { tx: broadcast::channel(8192).0, poke: Notify::new(), over: AtomicBool::new(false) });
        orgs.insert(org, hub.clone());
        tokio::spawn(tail(self.pool.clone(), org, hub.clone(), cursor));
        // A post may have landed between reading the cursor and now.
        hub.poke.notify_one();
        Ok(hub)
    }

    /// Something was appended to this org. Nothing to do if no connection has ever asked for it.
    pub fn poke(&self, org: Uuid) {
        if let Some(h) = self.orgs.lock().unwrap().get(&org) {
            h.poke.notify_one();
        }
    }

    /// This org was deleted: its channel and its tail go.
    pub fn forget(&self, org: Uuid) {
        if let Some(h) = self.orgs.lock().unwrap().remove(&org) {
            h.over.store(true, Ordering::SeqCst);
            h.poke.notify_one();
        }
    }

    /// How many orgs have a stream open here now. An org's channel is kept once made, so it is the streams reading
    /// it that are counted.
    pub fn live(&self) -> usize {
        self.orgs.lock().unwrap().values().filter(|h| h.tx.receiver_count() > 0).count()
    }

    /// Wake every tail. For when announcements may have been missed.
    pub fn poke_all(&self) {
        for h in self.orgs.lock().unwrap().values() {
            h.poke.notify_one();
        }
    }

    /// Push something that is not stored, such as a piece of an agent's reply as it is typed. With a conversation it
    /// goes to whoever is in that conversation now, and to the runner of the task's assignee; without one, to the org.
    pub fn passing(&self, org: Uuid, conversation: Option<Uuid>, task_owner: Option<Uuid>, json: String) {
        if let Some(h) = self.orgs.lock().unwrap().get(&org) {
            let _ = h.tx.send(Frame { seq: 0, json: json.into(), conversation, task_owner, about: None, only: None });
        }
    }

    /// Push something that is not stored to one runner alone.
    pub fn to_runner(&self, org: Uuid, runner: Uuid, json: String) {
        if let Some(h) = self.orgs.lock().unwrap().get(&org) {
            let only = Some(runner);
            let _ =
                h.tx.send(Frame { seq: 0, json: json.into(), conversation: None, task_owner: None, about: None, only });
        }
    }
}

async fn tail(pool: Pool, org: Uuid, hub: Arc<OrgHub>, mut cursor: i64) {
    loop {
        hub.poke.notified().await;
        if hub.over.load(Ordering::SeqCst) {
            return;
        }
        loop {
            match db::events_after(&pool, org, cursor, 500).await {
                Ok(rows) => {
                    let full = rows.len() == 500;
                    for t in rows {
                        cursor = t.event.seq;
                        let json = serde_json::to_string(&t.event).expect("an event is always JSON").into();
                        let _ = hub.tx.send(Frame {
                            seq: cursor,
                            json,
                            conversation: t.event.conversation_id,
                            task_owner: t.task_owner,
                            about: t.about(),
                            only: None,
                        });
                    }
                    if !full {
                        break;
                    }
                }
                Err(e) => {
                    tracing::warn!("tail for org {org} could not read: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }
}
