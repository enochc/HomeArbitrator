//! A recording of what presence was told and what it did, for finding out why
//! a light was slow and for trying a fix on the same walk again.
//!
//! The last [KEEP] is always kept in memory. A mark ("I just walked into the
//! Kitchen", `POST /v1/presence/mark`) writes that to the log, followed by
//! everything for the next [LIVE], so nothing has to be switched on first.
//! Each line is `presence_trace {json}`: `t` (ms since 1970) and `e`, one of
//!
//! - `floors`: the floors as presence knows them
//! - `edges`: the room edges set by hand
//! - `marks`: every saved room mark
//! - `report`: a scanner heard a phone
//! - `motion`: a phone said it is walking or still
//! - `room`: the room changed
//! - `ha`: Home Assistant was told, and how long that took
//! - `light`: a light or switch changed
//! - `mark`: someone said where they were
//! - `saved`: what the scanners heard there, saved as a room mark
//!
//! `cargo run -p arbitrator-server --example replay` reads them back.

use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{json, Value};

/// How much is kept from before a mark.
const KEEP: Duration = Duration::from_secs(600);
/// The most lines kept, however busy it gets.
const MAX_LINES: usize = 4000;
/// How long everything is logged after a mark.
const LIVE: Duration = Duration::from_secs(600);

#[derive(Default)]
struct Inner {
    kept: VecDeque<(Instant, String)>,
    live_until: Option<Instant>,
}

#[derive(Default)]
pub struct Trace(Mutex<Inner>);

impl Trace {
    /// Note an event: logged after a mark, else kept in case one comes.
    pub fn add(&self, event: Value) {
        if let Some(line) = self.add_at(event, Instant::now()) {
            log(&line);
        }
    }

    fn add_at(&self, mut event: Value, now: Instant) -> Option<String> {
        event["t"] = json!(now_ms());
        let line = event.to_string();
        let mut st = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if st.live_until.is_some_and(|until| now < until) {
            return Some(line);
        }
        while st.kept.len() >= MAX_LINES || st.kept.front().is_some_and(|(at, _)| now.saturating_duration_since(*at) > KEEP) {
            st.kept.pop_front();
        }
        st.kept.push_back((now, line));
        None
    }

    /// What was kept about one phone, oldest first. Nothing while everything
    /// goes to the log after a mark.
    pub fn recent(&self, beacon: &str) -> Vec<Value> {
        let lines: Vec<String> = {
            let st = self.0.lock().unwrap_or_else(|p| p.into_inner());
            st.kept.iter().filter(|(at, line)| at.elapsed() <= KEEP && line.contains(beacon)).map(|(_, line)| line.clone()).collect()
        };
        lines.iter().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    /// Log what was kept, then this mark, and log what follows.
    pub fn mark(&self, floors: Value, room: &str) {
        for line in self.start_at(Instant::now()) {
            log(&line);
        }
        self.add(json!({ "e": "floors", "floors": floors }));
        self.add(json!({ "e": "mark", "room": room }));
    }

    fn start_at(&self, now: Instant) -> Vec<String> {
        let mut st = self.0.lock().unwrap_or_else(|p| p.into_inner());
        st.live_until = Some(now + LIVE);
        st.kept.drain(..).filter(|(at, _)| now.saturating_duration_since(*at) <= KEEP).map(|(_, line)| line).collect()
    }
}

/// Milliseconds since 1970, as in `t`.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn log(line: &str) {
    tracing::info!("presence_trace {line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_brings_out_the_last_minutes_and_the_next() {
        let t = Trace::default();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert!(t.add_at(json!({ "e": "old" }), t0).is_none());
        assert!(t.add_at(json!({ "e": "report" }), at(500)).is_none());
        let kept = t.start_at(at(700));
        assert_eq!(kept.len(), 1);
        assert!(kept[0].contains("report") && kept[0].contains("\"t\":"));
        assert!(t.add_at(json!({ "e": "report" }), at(701)).is_some());
        assert!(t.add_at(json!({ "e": "report" }), at(1301)).is_none(), "over: kept again");
        for _ in 0..MAX_LINES + 5 {
            t.add_at(json!({}), at(1302));
        }
        assert_eq!(t.start_at(at(1302)).len(), MAX_LINES);
    }
}
