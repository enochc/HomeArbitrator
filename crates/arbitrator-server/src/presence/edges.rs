//! Where one room ends and the next begins, as set in the app.
//!
//! Left alone, the line between two rooms is where both scanners hear a phone
//! equally well, which can be some steps from the door. An edge moves that
//! line: so many dB are added to one room when it is compared with the other.
//! It counts only between two rooms on the same floor, as stairs settle the
//! rest, and changes nothing else: the lead and the time a change needs stay.
//!
//! Saved by pair of rooms in the `rules` table, by the scanners' room names. An
//! edge no longer fits once one of the two scanners is moved.

use std::collections::HashMap;

use arbitrator_api::RoomEdge;
use arbitrator_core::house;
use rusqlite::Connection;
use serde_json::json;

const RULE: &str = "room_edges";
/// More edges than any house needs.
const MAX_EDGES: usize = 64;

/// For each two rooms (in alphabetical order), the dB added to the first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Edges(HashMap<(String, String), f64>);

/// The two rooms in order, and whether that swapped them.
fn key(room: &str, next_to: &str) -> ((String, String), bool) {
    let (a, b) = (room.trim().to_lowercase(), next_to.trim().to_lowercase());
    if a <= b {
        ((a, b), false)
    } else {
        ((b, a), true)
    }
}

impl Edges {
    pub fn new(edges: impl IntoIterator<Item = RoomEdge>) -> Self {
        let mut out = Edges::default();
        for e in edges {
            out.set(&e);
        }
        out
    }

    pub fn load(conn: &Connection) -> rusqlite::Result<Self> {
        let saved = house::get_rule(conn, RULE)?;
        let edges: Vec<RoomEdge> = saved.and_then(|v| serde_json::from_value(v["edges"].clone()).ok()).unwrap_or_default();
        Ok(Edges::new(edges))
    }

    pub fn save(&self, conn: &Connection, now: i64) -> rusqlite::Result<()> {
        house::set_rule(conn, RULE, RULE, &json!({ "edges": self.list() }), now)
    }

    /// Every edge that isn't in the middle.
    pub fn list(&self) -> Vec<RoomEdge> {
        let mut out: Vec<RoomEdge> =
            self.0.iter().map(|((a, b), db)| RoomEdge { room: a.clone(), next_to: b.clone(), db: *db }).collect();
        out.sort_by(|x, y| (&x.room, &x.next_to).cmp(&(&y.room, &y.next_to)));
        out
    }

    /// Set one edge; 0 dB puts it back in the middle.
    pub fn set(&mut self, e: &RoomEdge) {
        let (k, swapped) = key(&e.room, &e.next_to);
        if e.db == 0.0 || !e.db.is_finite() || k.0 == k.1 {
            self.0.remove(&k);
        } else if self.0.len() < MAX_EDGES || self.0.contains_key(&k) {
            self.0.insert(k, if swapped { -e.db } else { e.db });
        }
    }

    /// The dB added to `room` when it is compared with `next_to`.
    pub fn between(&self, room: &str, next_to: &str) -> f64 {
        if self.0.is_empty() {
            return 0.0;
        }
        let (k, swapped) = key(room, next_to);
        self.0.get(&k).map_or(0.0, |db| if swapped { -db } else { *db })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge(room: &str, next_to: &str, db: f64) -> RoomEdge {
        RoomEdge { room: room.into(), next_to: next_to.into(), db }
    }

    #[test]
    fn an_edge_reads_the_same_from_both_rooms_and_is_saved() {
        let c = arbitrator_core::db::open_in_memory().unwrap();
        assert_eq!(Edges::load(&c).unwrap(), Edges::default());
        let mut e = Edges::new([edge("View Room", "Master Bedroom", -6.0)]);
        assert_eq!(e.between("master bedroom", "View Room"), 6.0);
        assert_eq!(e.between("View Room", "Master Bedroom"), -6.0);
        assert_eq!(e.between("View Room", "Office"), 0.0);
        e.save(&c, 1).unwrap();
        assert_eq!(Edges::load(&c).unwrap(), e);
        e.set(&edge("Master Bedroom", "View Room", 0.0));
        assert_eq!(e, Edges::default());
    }
}
