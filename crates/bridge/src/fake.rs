//! An app that is not there: an adapter that keeps what the bridge sends, for a test to read, and fails when a test
//! tells it to. Nothing in it waits or sleeps, so a test of the bridge runs as fast as the switchboard answers.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::{Adapter, Agent, Failed};

/// Something the bridge sent to the app.
#[derive(Debug, Clone, PartialEq)]
pub enum Sent {
    /// A message to the account `to`, from the agent with this handle, or from the bridge itself.
    Said { to: String, agent: Option<String>, text: String },
    /// The agent with this handle has begun on what `to` asked, in the message of the app's with this id.
    Working { to: String, agent: String, asked_in: Option<String> },
}

pub struct Fake {
    limit: usize,
    sent: UnboundedSender<Sent>,
    read: tokio::sync::Mutex<UnboundedReceiver<Sent>>,
    failing: Mutex<VecDeque<Failed>>,
}

impl Fake {
    /// An app that takes messages of up to `limit` characters.
    pub fn new(limit: usize) -> Self {
        let (sent, read) = unbounded_channel();
        Self { limit, sent, read: tokio::sync::Mutex::new(read), failing: Mutex::default() }
    }

    /// The next message the bridge sends fails this way, after any failures already asked for.
    pub fn fail(&self, how: Failed) {
        self.failing.lock().unwrap().push_back(how);
    }

    /// The next thing the bridge sent, in the order it sent them. Panics if nothing comes within `patience`.
    pub async fn next(&self, patience: Duration) -> Sent {
        tokio::time::timeout(patience, async { self.read.lock().await.recv().await })
            .await
            .expect("the bridge sent nothing more")
            .expect("the fake app is still there")
    }

    /// Whether anything has been sent that `next` has not yet given.
    pub async fn nothing_waiting(&self) -> bool {
        self.read.lock().await.is_empty()
    }
}

impl Adapter for Fake {
    fn limit(&self) -> usize {
        self.limit
    }

    async fn send(&self, to: &str, agent: Option<&Agent>, text: &str) -> Result<(), Failed> {
        if let Some(how) = self.failing.lock().unwrap().pop_front() {
            return Err(how);
        }
        let _ = self.sent.send(Sent::Said { to: to.into(), agent: agent.map(|a| a.handle.clone()), text: text.into() });
        Ok(())
    }

    async fn working(&self, to: &str, agent: &Agent, asked_in: Option<&str>) -> Result<(), Failed> {
        let working = Sent::Working { to: to.into(), agent: agent.handle.clone(), asked_in: asked_in.map(Into::into) };
        let _ = self.sent.send(working);
        Ok(())
    }
}
