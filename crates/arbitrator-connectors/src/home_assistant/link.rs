//! The one connection that stays open: state changes come in on it and
//! commands go out on it, so a command needs no connection and login of its
//! own.
//!
//! Home Assistant runs the commands of one connection side by side and answers
//! each when it is done, so a slow device holds up only its own answer.

use std::{collections::HashMap, sync::Mutex, time::Duration};

use serde_json::Value;
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};

use super::ws::{self, Session};
use crate::ConnectorError;

/// While a command waits for its answer, this much silence is enough to check
/// that Home Assistant is still there.
const COMMAND_QUIET: Duration = Duration::from_secs(5);

type Answer = Result<Value, ConnectorError>;

/// A command on its way, and where its answer goes.
struct Call {
    msg: Value,
    done: oneshot::Sender<Answer>,
}

/// Why the open connection gave no answer.
#[derive(Debug, PartialEq)]
pub enum Lost {
    /// There is no open connection. Nothing was sent.
    NotSent,
    /// The connection went away first. The command may have been carried out.
    Unanswered,
}

/// Where commands are handed to the open connection, while there is one.
#[derive(Default)]
pub struct Line(Mutex<Option<mpsc::Sender<Call>>>);

impl Line {
    /// Send one command and wait for its answer.
    pub async fn call(&self, msg: Value) -> Result<Answer, Lost> {
        let open = self.open().clone().ok_or(Lost::NotSent)?;
        let (done, answer) = oneshot::channel();
        open.send(Call { msg, done }).await.map_err(|_| Lost::NotSent)?;
        answer.await.map_err(|_| Lost::Unanswered)
    }

    fn open(&self) -> std::sync::MutexGuard<'_, Option<mpsc::Sender<Call>>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// The open connection. It takes commands from its [`Line`] until dropped.
pub struct Link<'a> {
    session: Session,
    line: &'a Line,
    calls: mpsc::Receiver<Call>,
    /// Commands without an answer yet, by message id.
    waiting: HashMap<u64, oneshot::Sender<Answer>>,
    /// Silence before a ping, and how long the ping may go unanswered.
    quiet: Duration,
    answer: Duration,
    /// Since when it has been silent, and when that led to a ping.
    since: Instant,
    pinged: Option<Instant>,
}

impl<'a> Link<'a> {
    pub fn new(session: Session, line: &'a Line, quiet: Duration, answer: Duration) -> Self {
        let (tx, calls) = mpsc::channel(32);
        *line.open() = Some(tx);
        Link { session, line, calls, waiting: HashMap::new(), quiet, answer, since: Instant::now(), pinged: None }
    }

    /// The next subscribed event and its size in bytes. Commands go out and
    /// their answers are handed back meanwhile.
    ///
    /// A server that loses power never closes the connection, so waiting
    /// alone would last forever. After `quiet` with no message this sends one
    /// ping, and gives up if nothing at all comes back within `answer`. While
    /// messages keep arriving, no ping is sent. A command that waits for its
    /// answer makes both [`COMMAND_QUIET`] at most.
    pub async fn next_event(&mut self) -> Result<(Value, usize), ConnectorError> {
        loop {
            // Nobody waits for these any more.
            self.waiting.retain(|_, done| !done.is_closed());
            let limit = if self.waiting.is_empty() { Duration::MAX } else { COMMAND_QUIET };
            let until = match self.pinged {
                Some(at) => at + self.answer.min(limit),
                None => self.since + self.quiet.min(limit),
            };
            tokio::select! {
                m = self.session.read() => {
                    let (m, bytes) = m?;
                    self.since = Instant::now();
                    self.pinged = None;
                    if m["type"] == "event" {
                        return Ok((m, bytes));
                    }
                    let done = m["id"].as_u64().filter(|_| m["type"] == "result").and_then(|id| self.waiting.remove(&id));
                    if let Some(done) = done {
                        let _ = done.send(ws::answer(&m));
                    }
                }
                Some(call) = self.calls.recv() => {
                    if self.waiting.is_empty() {
                        self.since = Instant::now();
                    }
                    let id = ws::within(self.answer, self.session.send(call.msg)).await?;
                    self.waiting.insert(id, call.done);
                }
                _ = tokio::time::sleep_until(until) => {
                    if self.pinged.is_some() {
                        return Err(ConnectorError::Unreachable("connection went quiet and a ping got no answer".into()));
                    }
                    ws::within(self.answer, self.session.ping()).await?;
                    self.pinged = Some(Instant::now());
                }
            }
        }
    }

    pub async fn close(mut self) {
        self.session.close().await;
    }
}

impl Drop for Link<'_> {
    fn drop(&mut self) {
        *self.line.open() = None;
    }
}
