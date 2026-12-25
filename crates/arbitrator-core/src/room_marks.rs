//! Saved signal marks for room presence: what every scanner hears of a phone
//! in a room. A mark names a room only, never a person, a phone or a time.

use std::collections::BTreeMap;

use rusqlite::{params, Connection, Result};

/// What the scanners heard in `room`: scanner room name to average dBm.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomMark {
    pub room: String,
    pub levels: BTreeMap<String, f64>,
}

/// Every mark, oldest first.
pub fn list(conn: &Connection) -> Result<Vec<RoomMark>> {
    let mut stmt = conn.prepare_cached(
        "SELECT m.id, m.room, l.scanner, l.rssi FROM room_marks m JOIN room_mark_levels l ON l.mark_id = m.id ORDER BY m.id",
    )?;
    let mut rows = stmt.query([])?;
    let mut out: Vec<(i64, RoomMark)> = Vec::new();
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        if out.last().is_none_or(|(last, _)| *last != id) {
            out.push((id, RoomMark { room: r.get(1)?, levels: BTreeMap::new() }));
        }
        if let Some((_, m)) = out.last_mut() {
            m.levels.insert(r.get(2)?, r.get(3)?);
        }
    }
    Ok(out.into_iter().map(|(_, m)| m).collect())
}

/// Replace every mark with `marks`, oldest first. There are only a few.
pub fn replace(conn: &Connection, marks: &[RoomMark]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM room_marks", [])?;
    for m in marks {
        tx.execute("INSERT INTO room_marks (room) VALUES (?1)", [&m.room])?;
        let id = tx.last_insert_rowid();
        for (scanner, rssi) in &m.levels {
            tx.execute("INSERT INTO room_mark_levels (mark_id, scanner, rssi) VALUES (?1, ?2, ?3)", params![id, scanner, rssi])?;
        }
    }
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;

    #[test]
    fn marks_come_back_in_order() {
        let c = open_in_memory().unwrap();
        let mark = |room: &str, levels: &[(&str, f64)]| RoomMark {
            room: room.into(),
            levels: levels.iter().map(|(s, r)| (s.to_string(), *r)).collect(),
        };
        let all = vec![mark("Loft", &[("Loft", -55.0), ("Bedroom", -72.5)]), mark("Bedroom", &[("Bedroom", -50.0)]), mark("Loft", &[("Loft", -60.0)])];
        replace(&c, &all).unwrap();
        assert_eq!(list(&c).unwrap(), all);
        replace(&c, &all[1..2]).unwrap();
        assert_eq!(list(&c).unwrap(), all[1..2]);
        let left: i64 = c.query_row("SELECT count(*) FROM room_mark_levels", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 1);
    }
}
