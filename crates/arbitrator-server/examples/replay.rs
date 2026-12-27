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
//!
//! `replay -- walk.log --edge "Bedroom/Hall=6"` moves the line between two rooms.

use arbitrator_api::{room_key, RoomEdge};
use arbitrator_core::room_marks::RoomMark;
use arbitrator_server::presence::{
    edges::Edges,
    replay::{self, at},
    tracker::{Floors, Presence},
};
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

    let p = Presence::new(String::new(), vec![]);
    // The floors and edges are only written with a mark, but hold for all of it.
    if let Some(f) = events.iter().find(|e| e["e"] == "floors") {
        p.set_floors(serde_json::from_value::<Floors>(f["floors"].clone())?);
    }
    if let Some(e) = events.iter().find(|e| e["e"] == "edges") {
        p.set_edges(Edges::new(serde_json::from_value::<Vec<RoomEdge>>(e["edges"].clone())?));
    }

    let args: Vec<String> = std::env::args().skip(2).collect();
    if args.iter().any(|a| a == "--by-marks") {
        p.set_marks(marks(&events));
        p.decide_by_marks(true);
    }
    if let Some(edge) = args.iter().position(|a| a == "--edge").map(|i| args.get(i + 1).and_then(|e| edge(e))) {
        p.set_edge(&edge.ok_or_else(|| anyhow::anyhow!("usage: --edge \"Bedroom/Hall=6\""))?);
    }

    let now: Vec<(u64, String)> = replay::run(&p, &events).into_iter().filter(|m| !m.start).map(|m| (m.t, m.room)).collect();
    let then: Vec<(u64, String)> =
        events.iter().filter(|e| e["e"] == "room").map(|e| (at(e), e["room"].as_str().unwrap_or_default().to_string())).collect();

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

/// "Bedroom/Hall=6": 6 dB added to the Bedroom when compared with the Hall.
fn edge(s: &str) -> Option<RoomEdge> {
    let (rooms, db) = s.split_once('=')?;
    let (room, next_to) = rooms.split_once('/')?;
    Some(RoomEdge { room: room.into(), next_to: next_to.into(), db: db.parse().ok()? })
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
