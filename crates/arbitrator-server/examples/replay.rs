//! Run a recorded walk through the room presence engine again.
//!
//!     ssh pi 'journalctl -u arbitrator --since "20:00" -o cat' > walk.log
//!     cargo run -p arbitrator-server --example replay -- walk.log
//!
//! Prints what happened then, what the engine does now with the same reports,
//! and for each mark how long each took to reach that room. Change a limit in
//! tracker.rs and run it again to see what it does to a real walk.
//!
//! Marks are only the answers. `replay -- walk.log --by-marks` lets them pick
//! the room too, to compare: every mark in the recording, also those saved
//! during it, so that looks better than it would have been.

use std::time::{Duration, Instant};

use arbitrator_api::room_key;
use arbitrator_core::room_marks::RoomMark;
use arbitrator_server::presence::tracker::{Floors, Presence, FLIGHT_FOR, MIN_STAY};
use serde_json::Value;

/// A mark is made around the time of walking in: a change this long before
/// it still counts as being for it.
const BEFORE_MARK_MS: u64 = 15_000;

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).ok_or_else(|| anyhow::anyhow!("usage: replay LOG"))?;
    let mut events: Vec<Value> = std::fs::read_to_string(&path)?
        .lines()
        .filter_map(|l| serde_json::from_str(l.split_once("presence_trace ")?.1).ok())
        .collect();
    events.sort_by_key(at);
    let Some(first) = events.first().map(at) else { anyhow::bail!("no presence_trace lines in {path}") };

    let base = Instant::now();
    let clock = |t: u64| base + Duration::from_millis(t - first);
    let p = Presence::new(String::new(), vec![]);
    // The floors are only written with a mark, but hold for all of it.
    if let Some(f) = events.iter().find(|e| e["e"] == "floors") {
        p.set_floors(serde_json::from_value::<Floors>(f["floors"].clone())?);
    }

    if std::env::args().any(|a| a == "--by-marks") {
        p.set_marks(marks(&events));
        p.decide_by_marks(true);
    }

    let (mut then, mut now) = (Vec::new(), Vec::new());
    let mut placed = std::collections::HashSet::new();
    let mut recheck: Vec<(u64, String)> = Vec::new();
    for e in &events {
        let t = at(e);
        // The server looks again when the shortest stay is over, and when a climb has lasted.
        while let Some(i) = recheck.iter().position(|(due, _)| *due <= t) {
            let (due, b) = recheck.remove(i);
            if let Some(room) = p.recheck_at(&b, clock(due)).filter(|u| u.changed).and_then(|u| u.room) {
                now.push((due, room));
                recheck.push((due + MIN_STAY.as_millis() as u64 + 50, b));
            }
        }
        let text = |k: &str| e[k].as_str().unwrap_or_default().to_string();
        let b = text("beacon");
        match e["e"].as_str().unwrap_or_default() {
            "report" => {
                // Start in the room the phone was in when the recording starts.
                if placed.insert(b.clone()) {
                    if let Some(was) = e["was"].as_str() {
                        p.set_room_at(&b, was, clock(t));
                    }
                }
                let u = p.record_at(&b, &text("room"), e["rssi"].as_f64().unwrap_or(-200.0), e["offset"].as_f64().unwrap_or(0.0), clock(t));
                if let (true, Some(room)) = (u.changed, u.room) {
                    now.push((t, room));
                    recheck.push((t + MIN_STAY.as_millis() as u64 + 50, b));
                }
            }
            "motion" => {
                p.set_motion_at(&b, e["moving"].as_bool(), e["climb_m"].as_f64(), clock(t));
                if let Some(room) = p.recheck_at(&b, clock(t)).filter(|u| u.changed).and_then(|u| u.room) {
                    now.push((t, room));
                    recheck.push((t + MIN_STAY.as_millis() as u64 + 50, b.clone()));
                }
                if !e["climb_m"].is_null() {
                    recheck.push((t + FLIGHT_FOR.as_millis() as u64 + 50, b));
                }
            }
            "room" => {
                then.push((t, text("room")));
                if e["why"] == "by hand" {
                    p.set_room_at(&b, &text("room"), clock(t));
                    now.push((t, text("room")));
                }
            }
            _ => {}
        }
    }

    let secs = |t: u64| (t - first) as f64 / 1000.0;
    println!("{:>8}  event", "seconds");
    for e in &events {
        let line = match e["e"].as_str().unwrap_or_default() {
            "motion" => format!("phone: moving {} climb {} ({}, {} ms old)", e["moving"], e["climb_m"], e["why"], e["lag_ms"]),
            "room" => format!("ROOM {} ({})", e["room"], e["why"]),
            "ha" => format!("Home Assistant told, {} ms", e["ms"]),
            "light" => format!("light {} {}", e["entity"], e["state"]),
            "mark" => format!("MARK: walked into {}", e["room"]),
            _ => continue,
        };
        println!("{:8.1}  {line}", secs(at(e)));
    }
    println!("\nWith the engine as it is now:");
    for (t, room) in &now {
        println!("{:8.1}  {room}", secs(*t));
    }
    println!("\nSeconds from each mark to that room (then / now):");
    for m in events.iter().filter(|e| e["e"] == "mark") {
        let (t, room) = (at(m), m["room"].as_str().unwrap_or_default());
        println!("{:8.1}  {room}: {} / {}", secs(t), wait(&then, t, room), wait(&now, t, room));
    }
    Ok(())
}

/// The marks as last listed, plus those saved after that.
fn marks(events: &[Value]) -> Vec<RoomMark> {
    let read = |m: &Value| Some(RoomMark { room: m["room"].as_str()?.into(), levels: serde_json::from_value(m["levels"].clone()).ok()? });
    let mut out = Vec::new();
    for e in events {
        match e["e"].as_str() {
            Some("marks") => out = e["marks"].as_array().into_iter().flatten().filter_map(read).collect(),
            Some("saved") => out.extend(read(&e["mark"])),
            _ => {}
        }
    }
    out
}

fn at(e: &Value) -> u64 {
    e["t"].as_u64().unwrap_or(0)
}

/// How long after `t` the phone was in `room`: 0 if it already was.
fn wait(moves: &[(u64, String)], t: u64, room: &str) -> String {
    let there = |r: &str| room_key(r) == room_key(room);
    let before = moves.iter().rfind(|(m, _)| *m <= t);
    match before {
        Some((m, r)) if there(r) && t - m <= BEFORE_MARK_MS => return format!("{:+.1}", -((t - m) as f64) / 1000.0),
        Some((_, r)) if there(r) => return "already there".into(),
        _ => {}
    }
    moves.iter().find(|(m, r)| *m > t && there(r)).map_or("never".into(), |(m, _)| format!("{:+.1}", (m - t) as f64 / 1000.0))
}
