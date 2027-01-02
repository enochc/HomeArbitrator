//! Keeps the app in sync while it is on screen (`GET /v1/changes`).
//!
//! A thread holds one request open; the server answers when something
//! changed, and it asks again from there. Off screen it asks nothing more: the
//! request already out ends by itself within [`HOLD_S`], and its answer is
//! dropped.
//!
//! Live answers, taps and loads travel side by side, so one can overtake
//! another. Each tap and load is counted as a flight ([`Live::flight`]). A
//! live answer that crossed one may be older than what that one brought, or
//! be undone by it, so the server is asked once more from the same point: it
//! then sends the same devices again, as they are now.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use arbitrator_api::Changes;

use crate::client::{no_answer, Client, ClientError};
use crate::worker::Event;

/// How long the server may hold a request without a change.
const HOLD_S: u64 = 60;
/// The wait after a failed request; doubled each time up to the last one.
const FIRST_RETRY: Duration = Duration::from_secs(2);
const LAST_RETRY: Duration = Duration::from_secs(60);
/// The longest to wait for a tap to finish before asking again.
const LANDING: Duration = Duration::from_secs(5);

#[derive(Default)]
struct State {
    client: Option<Client>,
    /// Off screen. The other way around so the default is on screen.
    hidden: bool,
    /// The thread with this number is the current one; an older one stops.
    turn: u64,
    /// Up to where the app knows everything. `None` before the first answer.
    cursor: Option<String>,
    /// The ETag of the home on screen, while it shows exactly that home.
    etag: Option<String>,
    /// Taps and loads under way, and how many ended.
    flying: u32,
    landed: u64,
    /// The server didn't answer the last time. The next answer is told as
    /// [`Event::Reached`], and asked for without a wait.
    lost: bool,
}

#[derive(Default)]
pub struct Live {
    state: Mutex<State>,
    changed: Condvar,
    /// Held while a home is loaded, so an older one can't arrive last.
    loading: Mutex<()>,
}

/// A tap or load under way, until dropped.
pub struct Flight<'a>(&'a Live);

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut s = self.0.lock();
        s.flying -= 1;
        s.landed += 1;
        drop(s);
        self.0.changed.notify_all();
    }
}

/// What to do after an answer.
#[derive(Debug, PartialEq)]
pub enum Next {
    /// The app has everything up to here.
    Ask,
    /// Something was under way: let it land, then ask from the same point.
    AskAgain,
    /// Fetch the home, then go on from this cursor.
    Load(String),
}

impl Live {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Hold this while loading a home.
    pub fn loading(&self) -> MutexGuard<'_, ()> {
        self.loading.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Hold this from before a tap or load is sent until its event is out.
    pub fn flight(&self) -> Flight<'_> {
        self.lock().flying += 1;
        Flight(self)
    }

    /// Another server (or none): nothing known about it yet.
    pub fn set_client(&self, client: Option<Client>) {
        let mut s = self.lock();
        s.client = client;
        s.turn += 1;
        (s.cursor, s.etag, s.lost) = (None, None, false);
        drop(s);
        self.changed.notify_all();
    }

    pub fn etag(&self) -> Option<String> {
        self.lock().etag.clone()
    }

    /// The home on screen is the one with this ETag, or no longer exactly any.
    pub fn set_etag(&self, etag: Option<String>) {
        self.lock().etag = etag;
    }

    /// A tap or load got no answer.
    pub fn lost(&self) {
        self.lock().lost = true;
    }

    /// Off screen: ask nothing more.
    pub fn hide(&self) {
        let mut s = self.lock();
        s.hidden = true;
        s.turn += 1;
        drop(s);
        self.changed.notify_all();
    }

    /// The app is on screen.
    pub fn show(&self) {
        self.lock().hidden = false;
    }

    /// Ask for what changed, waiting up to `wait_s` for something to. The
    /// number is for [`Self::take`]. `None` without a point to ask from.
    fn ask(&self, client: &Client, wait_s: u64) -> (u64, Result<Changes, ClientError>) {
        let (landed, cursor, etag) = {
            let s = self.lock();
            (s.landed, s.cursor.clone(), s.etag.clone())
        };
        (landed, client.changes(cursor.as_deref(), etag.as_deref(), wait_s))
    }

    /// Catch up after a while off screen. `None` when there is no point to go
    /// on from, so the home has to be loaded.
    pub fn catch_up(&self, client: &Client, emit: &impl Fn(Event)) -> Option<Result<Next, ClientError>> {
        self.lock().cursor.as_ref()?;
        let (landed, reply) = self.ask(client, 0);
        Some(reply.map(|c| self.take(c, landed, None, emit).unwrap_or(Next::Ask)))
    }

    /// Show an answer. `landed` is how many flights had ended when it was
    /// asked for. `None` if `turn` is over.
    fn take(&self, c: Changes, landed: u64, turn: Option<u64>, emit: &impl Fn(Event)) -> Option<Next> {
        // Locked to the end: an event sent here is before that of any flight
        // that ends later.
        let mut s = self.lock();
        if turn.is_some_and(|t| t != s.turn) {
            return None;
        }
        if c.reload {
            return Some(Next::Load(c.cursor));
        }
        if let Some(p) = c.presence {
            emit(Event::People(Box::new(p)));
        }
        if let Some(d) = c.duplicates {
            emit(Event::Duplicates(d));
        }
        if !c.devices.is_empty() {
            if s.landed != landed {
                return Some(Next::AskAgain);
            }
            s.etag = None;
            emit(Event::Changed(c.devices));
            if s.flying > 0 {
                return Some(Next::AskAgain);
            }
        }
        s.cursor = Some(c.cursor);
        Some(Next::Ask)
    }

    /// A home asked for after `cursor` was handed out is on screen.
    pub fn loaded(&self, cursor: String) {
        self.lock().cursor = Some(cursor);
    }

    /// Wait until nothing is under way, [`LANDING`] at most.
    fn land(&self) {
        let s = self.lock();
        let _ = self.changed.wait_timeout_while(s, LANDING, |s| s.flying > 0);
    }

    /// Keep in sync from now on, in place of any earlier thread. `load`
    /// fetches the home.
    pub fn start<E, L>(self: &Arc<Self>, emit: E, load: L)
    where
        E: Fn(Event) + Send + 'static,
        L: Fn(&Client) -> Result<(), ClientError> + Send + 'static,
    {
        let (client, turn) = {
            let mut s = self.lock();
            s.turn += 1;
            match (&s.client, s.hidden) {
                (Some(c), false) => (c.clone(), s.turn),
                _ => return,
            }
        };
        let live = Arc::clone(self);
        let spawned = thread::Builder::new().name("arbitrator-live".into()).spawn(move || live.follow(&client, turn, emit, load));
        if let Err(e) = spawned {
            log::warn!("no live changes: {e}");
        }
    }

    fn follow(&self, client: &Client, turn: u64, emit: impl Fn(Event), load: impl Fn(&Client) -> Result<(), ClientError>) {
        let mut retry = FIRST_RETRY;
        loop {
            let lost = {
                let s = self.lock();
                if s.turn != turn {
                    return;
                }
                s.lost
            };
            let (landed, reply) = self.ask(client, if lost { 0 } else { HOLD_S });
            if reply.is_ok() {
                let mut s = self.lock();
                if s.turn == turn && std::mem::take(&mut s.lost) {
                    emit(Event::Reached);
                }
            }
            let done = match reply {
                Ok(c) => match self.take(c, landed, Some(turn), &emit) {
                    None => return,
                    Some(Next::Ask) => Ok(()),
                    Some(Next::AskAgain) => {
                        self.land();
                        Ok(())
                    }
                    Some(Next::Load(cursor)) => load(client).map(|()| {
                        let mut s = self.lock();
                        if s.turn == turn {
                            s.cursor = Some(cursor);
                        }
                    }),
                },
                Err(e) => Err(e),
            };
            let Err(e) = done else {
                retry = FIRST_RETRY;
                continue;
            };
            log::info!("live changes: {} ({})", e.code, e.detail);
            // An older server, or a login it doesn't take: a new login or
            // coming back to the app tries again.
            if matches!(e.code.as_str(), "server_outdated" | arbitrator_api::codes::UNAUTHORIZED) {
                return;
            }
            let mut s = self.lock();
            s.lost |= s.turn == turn && no_answer(&e.code);
            let _ = self.changed.wait_timeout_while(s, retry, |s| s.turn == turn);
            retry = (retry * 2).min(LAST_RETRY);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn changes(cursor: &str) -> Changes {
        Changes { cursor: cursor.into(), devices: vec![crate::sample::home().devices.remove(0)], ..Default::default() }
    }

    #[test]
    fn an_answer_about_look_alikes_in_another_app_arrives() {
        let live = Live::default();
        let seen = RefCell::new(None);
        let emit = |e| *seen.borrow_mut() = Some(e);
        let c = Changes { cursor: "a".into(), duplicates: Some(vec![]), ..Default::default() };
        assert_eq!(live.take(c, 0, None, &emit), Some(Next::Ask));
        assert!(matches!(seen.into_inner(), Some(Event::Duplicates(d)) if d.is_empty()));
    }

    #[test]
    fn an_answer_that_crossed_a_tap_is_asked_for_again() {
        let live = Live::default();
        let seen = RefCell::new(0);
        let emit = |_| *seen.borrow_mut() += 1;
        let take = |cursor: &str, landed| live.take(changes(cursor), landed, None, &emit);
        assert_eq!(take("a", 0), Some(Next::Ask));
        assert_eq!((live.lock().cursor.as_deref(), *seen.borrow()), (Some("a"), 1));

        // Still under way: shown, but its reply may undo it.
        let tap = live.flight();
        assert_eq!(take("b", 0), Some(Next::AskAgain));
        assert_eq!((live.lock().cursor.as_deref(), *seen.borrow()), (Some("a"), 2));
        drop(tap);
        // Ended while this was held: it may be older than the tap's reply.
        assert_eq!(take("c", 0), Some(Next::AskAgain));
        assert_eq!((live.lock().cursor.as_deref(), *seen.borrow()), (Some("a"), 2));
        assert_eq!(take("d", 1), Some(Next::Ask));
        assert_eq!((live.lock().cursor.as_deref(), *seen.borrow()), (Some("d"), 3));

        // Off screen, the answer still out is dropped and nothing is skipped.
        let turn = live.lock().turn;
        live.hide();
        assert_eq!(live.take(changes("e"), 1, Some(turn), &emit), None);
        assert_eq!((live.lock().cursor.as_deref(), *seen.borrow()), (Some("d"), 3));
    }
}
