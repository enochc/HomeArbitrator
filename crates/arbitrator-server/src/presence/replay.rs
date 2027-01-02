//! Runs recorded reports (see [super::trace]) through the engine again, to see
//! what a changed limit or [edge](super::edges) would have done with them. The
//! `replay` example does it with a log, the app's edge page with the last
//! minutes.

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use serde_json::Value;

use super::tracker::{Presence, FLIGHT_FOR, MIN_STAY};

/// A phone entered a room.
#[derive(Debug, Clone, PartialEq)]
pub struct Entered {
    /// Milliseconds since 1970, like the events.
    pub t: u64,
    pub beacon: String,
    pub room: String,
    /// It was already there when the recording starts.
    pub start: bool,
}

/// When an event happened.
pub fn at(e: &Value) -> u64 {
    e["t"].as_u64().unwrap_or(0)
}

/// Every room change `p`, set up with floors and edges, makes of `events`
/// (oldest first).
pub fn run(p: &Presence, events: &[Value]) -> Vec<Entered> {
    let Some(first) = events.first().map(at) else { return Vec::new() };
    let base = Instant::now();
    let clock = |t: u64| base + Duration::from_millis(t.saturating_sub(first));
    let stay = MIN_STAY.as_millis() as u64 + 50;
    let mut out = Vec::new();
    let mut placed = HashSet::new();
    let mut recheck: Vec<(u64, String)> = Vec::new();
    let mut entered = |t: u64, beacon: &str, room: String, start: bool| out.push(Entered { t, beacon: beacon.into(), room, start });
    for e in events {
        let t = at(e);
        // The server looks again when the shortest stay is over, and when a climb has lasted.
        while let Some(i) = recheck.iter().position(|(due, _)| *due <= t) {
            let (due, b) = recheck.remove(i);
            if let Some(room) = p.recheck_at(&b, clock(due)).filter(|u| u.changed).and_then(|u| u.room) {
                entered(due, &b, room, false);
                recheck.push((due + stay, b));
            }
        }
        let text = |k: &str| e[k].as_str().unwrap_or_default();
        let b = text("beacon").to_string();
        match text("e") {
            "report" => {
                // Start in the room the phone was in when the recording starts.
                if placed.insert(b.clone()) {
                    if let Some(was) = e["was"].as_str() {
                        p.start_in_at(&b, was, clock(t));
                        entered(t, &b, was.into(), true);
                    }
                }
                let u = p.record_at(&b, text("room"), e["rssi"].as_f64().unwrap_or(-200.0), e["offset"].as_f64().unwrap_or(0.0), clock(t));
                if let (true, Some(room)) = (u.changed, u.room) {
                    entered(t, &b, room, false);
                    recheck.push((t + stay, b));
                }
            }
            "motion" => {
                let first = !p.is_moving(&b);
                p.set_motion_at(&b, e["moving"].as_bool(), e["climb_m"].as_f64(), clock(t));
                if e["no_steps"] == true {
                    p.climb_without_steps_at(&b, first, clock(t));
                }
                let back = (e["height_back"] == true).then(|| p.height_back_at(&b, clock(t))).flatten().filter(|u| u.changed);
                if let Some(room) = back.or_else(|| p.recheck_at(&b, clock(t))).filter(|u| u.changed).and_then(|u| u.room) {
                    entered(t, &b, room, false);
                    recheck.push((t + stay, b.clone()));
                }
                if !e["climb_m"].is_null() {
                    recheck.push((t + FLIGHT_FOR.as_millis() as u64 + 50, b));
                }
            }
            "room" if e["why"] == "by hand" => {
                p.set_room_at(&b, text("room"), clock(t));
                entered(t, &b, text("room").into(), false);
            }
            _ => {}
        }
    }
    out
}
