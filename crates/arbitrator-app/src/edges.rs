//! The line between two rooms (see `ui/edges.slint`) and the numbers behind a
//! phone's room, from what the server says.

use arbitrator_api::{Home, PersonPresence, Presence, RoomSince};

use crate::view;

/// A reading older than this doesn't say where the phone is now.
const HEARD_S: u64 = 10;

/// The line between the room shown and another one on its floor.
#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    /// The scanners' names: of the room shown, and of the other one.
    pub here: String,
    pub other: String,
    /// Added to the room shown, in dB.
    pub db: f64,
}

/// Every line `room` has.
pub fn of_room(home: &Home, p: &Presence, room: i64) -> Vec<Edge> {
    let mut out = Vec::new();
    for e in &p.edges {
        let (a, b) = (view::match_room(home, &e.room), view::match_room(home, &e.next_to));
        // Two scanners in one room have no edge between them.
        if a == b {
            continue;
        }
        if a == Some(room) {
            out.push(Edge { here: e.room.clone(), other: e.next_to.clone(), db: e.db });
        } else if b == Some(room) {
            out.push(Edge { here: e.next_to.clone(), other: e.room.clone(), db: -e.db });
        }
    }
    out
}

/// How much louder `edge.other` hears the phone than `edge.here`, when both
/// heard it just now.
pub fn gap(phone: &PersonPresence, edge: &Edge) -> Option<f64> {
    let of = |room: &str| phone.scanners.iter().find(|s| s.room == room && s.age_s <= HEARD_S).map(|s| s.rssi);
    Some(of(&edge.other)? - of(&edge.here)?)
}

/// A stretch in one room, from 0 (the start of the recording) to 1 (now).
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub from: f32,
    pub to: f32,
    /// 0 for `edge.here`, 1 for `edge.other`, 2 for any other room.
    pub room: i32,
}

/// The recording as a bar of `total_s` seconds.
pub fn spans(rooms: &[RoomSince], edge: &Edge, total_s: u64) -> Vec<Span> {
    let same = |a: &str, b: &str| arbitrator_api::room_key(a) == arbitrator_api::room_key(b);
    let at = |ago: u64| 1.0 - ago.min(total_s) as f32 / total_s.max(1) as f32;
    let ends = rooms.iter().skip(1).map(|r| at(r.ago_s)).chain([1.0]);
    rooms
        .iter()
        .zip(ends)
        .map(|(r, to)| Span {
            from: at(r.ago_s),
            to,
            room: if same(&r.room, &edge.here) { 0 } else if same(&r.room, &edge.other) { 1 } else { 2 },
        })
        .collect()
}

/// What one scanner hears, for the debug list.
#[derive(Debug, Clone, PartialEq)]
pub struct Sensor {
    pub scanner: String,
    pub current: bool,
    /// Signal and its age; `None` when it doesn't hear the phone.
    pub heard: Option<(f64, u64)>,
    pub lead: Option<Lead>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Lead {
    pub db: f64,
    pub edge_db: f64,
    /// The signal from which this room takes over, as things are now.
    pub takes_over: f64,
    pub same_floor: bool,
    pub ahead_s: Option<u64>,
    pub far_ahead_s: Option<u64>,
    pub far_hold_s: u64,
}

/// Every scanner, `room`'s first, then by name, so rows stay where they are.
pub fn sensors(home: Option<&Home>, p: &Presence, phone: &PersonPresence, room: i64) -> Vec<Sensor> {
    let key = arbitrator_api::room_key;
    let choice = phone.choice.as_ref();
    let mut out: Vec<Sensor> = p
        .scanners
        .iter()
        .map(|s| {
            let heard = phone.scanners.iter().find(|r| r.room == s.room && r.fresh).map(|r| (r.rssi, r.age_s));
            let lead = choice.and_then(|c| c.rooms.iter().find(|l| l.room == s.room).map(|l| (c, l))).zip(heard);
            Sensor {
                scanner: s.room.clone(),
                current: phone.room.as_deref().is_some_and(|r| key(r) == key(&s.room)),
                heard,
                lead: lead.map(|((c, l), (rssi, _))| Lead {
                    db: l.lead_db,
                    edge_db: l.edge_db,
                    takes_over: rssi - l.lead_db + c.need_db.unwrap_or(c.far_db),
                    same_floor: l.same_floor,
                    ahead_s: l.ahead_s,
                    far_ahead_s: l.far_ahead_s,
                    far_hold_s: l.far_hold_s,
                }),
            }
        })
        .collect();
    let shown = |s: &Sensor| home.is_some_and(|h| view::match_room(h, &s.scanner) == Some(room));
    out.sort_by_cached_key(|s| (!shown(s), s.scanner.to_lowercase()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrator_api::RoomEdge;

    #[test]
    fn an_edge_is_turned_to_face_the_room_shown() {
        let home = crate::sample::home();
        let id = |n: &str| view::match_room(&home, n).unwrap();
        let mut p = crate::sample::presence();
        p.edges = vec![RoomEdge { room: "Kitchen".into(), next_to: "Living Room".into(), db: 6.0 }];
        assert_eq!(of_room(&home, &p, id("Kitchen")), [Edge { here: "Kitchen".into(), other: "Living Room".into(), db: 6.0 }]);
        let living = of_room(&home, &p, id("Living Room")).remove(0);
        assert_eq!((living.here.as_str(), living.db), ("Living Room", -6.0));
        assert_eq!(of_room(&home, &p, id("Bedroom")), []);
        // Alex: -58 in here, -79 in the kitchen.
        assert_eq!(gap(&p.people[0], &living), Some(-21.0));
        p.people[0].scanners[1].age_s = 11;
        assert_eq!(gap(&p.people[0], &living), None, "too old to say");
    }

    #[test]
    fn the_last_minutes_fill_the_whole_bar() {
        let edge = Edge { here: "Hall".into(), other: "Den".into(), db: 0.0 };
        let since = |room: &str, ago_s| RoomSince { room: room.into(), ago_s };
        let bar = spans(&[since("Den", 100), since("hall", 50), since("Attic", 25)], &edge, 100);
        let want = [(0.0, 0.5, 1), (0.5, 0.75, 0), (0.75, 1.0, 2)];
        assert_eq!(bar, want.map(|(from, to, room)| Span { from, to, room }));
        assert_eq!(spans(&[], &edge, 100), []);
    }

    #[test]
    fn a_sensor_says_from_which_signal_it_takes_over() {
        let home = crate::sample::home();
        let p = crate::sample::presence();
        let kitchen = view::match_room(&home, "Kitchen").unwrap();
        let rows = sensors(Some(&home), &p, &p.people[0], kitchen);
        assert_eq!(rows[0].scanner, "Kitchen", "the room shown comes first");
        // -58 + 4 dB, less the 3 dB its edge adds.
        assert_eq!(rows[0].lead.as_ref().map(|l| l.takes_over), Some(-57.0));
        assert!(rows.iter().any(|r| r.current && r.scanner == "Living Room" && r.lead.is_none()));
    }
}
