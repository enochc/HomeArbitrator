//! Decides when a scanner whose reports all fail should reconnect to Wi-Fi, and
//! when it should restart.
//!
//! A board can be on Wi-Fi with an address and still hear nothing back: its
//! packets go out, and the answers never arrive. Nothing else notices that, as
//! the address stays and the report loop keeps running.
//!
//! MeatHandler being down looks the same from here, for every scanner at once.
//! So a board that has had no answer at all since it started waits much longer
//! before it restarts again.
//!
//! Plain `core` only, tested on the host in `beacon-tests/`.

/// Reconnect after failing this long.
const RECONNECT_AFTER_S: u32 = 120;
/// Restart when it still fails this long after reconnecting.
const RESTART_AFTER_S: u32 = 180;
/// Failures needed as well before each step, so a phone that passes by now and
/// then doesn't make a few lost reports look like a long outage.
const MIN_FAILURES: u32 = 10;
/// Without any answer since the start, don't restart before this uptime.
const UNANSWERED_RESTART_S: u32 = 30 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Wait,
    Reconnect,
    Restart,
}

#[derive(Default)]
pub struct Recovery {
    /// When this run of failures, or the wait after reconnecting, began.
    since_s: Option<u32>,
    failures: u32,
    reconnected: bool,
    answered: bool,
}

impl Recovery {
    pub const fn new() -> Self {
        Self { since_s: None, failures: 0, reconnected: false, answered: false }
    }

    /// MeatHandler answered, even if with an error: the connection works.
    pub fn answered(&mut self) {
        *self = Self { answered: true, ..Self::new() };
    }

    /// A report got no answer. `now_s` is the uptime.
    pub fn unanswered(&mut self, now_s: u32) -> Step {
        let since = *self.since_s.get_or_insert(now_s);
        self.failures += 1;
        let waited = now_s.saturating_sub(since);
        if self.failures < MIN_FAILURES {
            return Step::Wait;
        }
        if !self.reconnected {
            if waited < RECONNECT_AFTER_S {
                return Step::Wait;
            }
            self.reconnected = true;
            self.since_s = Some(now_s);
            self.failures = 0;
            return Step::Reconnect;
        }
        if waited < RESTART_AFTER_S || (!self.answered && now_s < UNANSWERED_RESTART_S) {
            return Step::Wait;
        }
        Step::Restart
    }
}
