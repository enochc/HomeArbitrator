//! Decides when a scanner whose reports all fail should reconnect to Wi-Fi, and
//! when it should restart.
//!
//! A board can be on Wi-Fi with an address and still hear nothing back: its
//! packets go out, and the answers never arrive. Nothing else notices that, as
//! the address stays and the report loop keeps running.
//!
//! Neither step may turn into a habit. MeatHandler being down looks the same
//! from here, a router fault isn't cured by restarting, and a weak spot can
//! come and go all day. So both are rare, however the reports fail.
//!
//! Plain `core` only, tested on the host in `beacon-tests/`.

/// Reconnect after failing this long.
const RECONNECT_AFTER_S: u32 = 120;
/// Restart when it still fails this long after reconnecting.
const RESTART_AFTER_S: u32 = 180;
/// Failures needed as well before each step, so a phone that passes by now and
/// then doesn't make a few lost reports look like a long outage.
const MIN_FAILURES: u32 = 10;
/// At most one reconnect in this long.
const RECONNECT_GAP_S: u32 = 60 * 60;
/// Don't restart before this uptime, so at most one restart in this long.
const RESTART_GAP_S: u32 = 6 * 60 * 60;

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
    /// Already reconnected during this run of failures.
    reconnected: bool,
    last_reconnect_s: Option<u32>,
}

impl Recovery {
    pub const fn new() -> Self {
        Self { since_s: None, failures: 0, reconnected: false, last_reconnect_s: None }
    }

    /// MeatHandler answered, even if with an error: the connection works.
    pub fn answered(&mut self) {
        *self = Self { last_reconnect_s: self.last_reconnect_s, ..Self::new() };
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
            let recent = self.last_reconnect_s.is_some_and(|t| now_s.saturating_sub(t) < RECONNECT_GAP_S);
            if waited < RECONNECT_AFTER_S || recent {
                return Step::Wait;
            }
            self.reconnected = true;
            self.last_reconnect_s = Some(now_s);
            self.since_s = Some(now_s);
            self.failures = 0;
            return Step::Reconnect;
        }
        if waited < RESTART_AFTER_S || now_s < RESTART_GAP_S {
            return Step::Wait;
        }
        Step::Restart
    }
}
