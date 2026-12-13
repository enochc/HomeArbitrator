//! Changes people make: names, aliases, rooms, hiding. Anything set here is
//! flagged so a later sync leaves it alone.

use arbitrator_api::{codes, Device, DevicePatch, Room, RoomPatch};
use rusqlite::{params, Connection, OptionalExtension};

use crate::home::load_device;

#[derive(Debug)]
pub enum EditError {
    NotFound,
    UnknownRoom,
    EmptyName,
    Db(rusqlite::Error),
}

impl EditError {
    /// Stable API code.
    pub fn code(&self) -> &'static str {
        match self {
            EditError::NotFound => codes::NOT_FOUND,
            EditError::UnknownRoom => codes::UNKNOWN_ROOM,
            EditError::EmptyName => codes::EMPTY_NAME,
            EditError::Db(_) => codes::INTERNAL,
        }
    }
}

impl From<rusqlite::Error> for EditError {
    fn from(e: rusqlite::Error) -> Self {
        EditError::Db(e)
    }
}

/// Trimmed, without empties or case-insensitive repeats, in the order given.
pub fn clean_aliases(aliases: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for a in aliases {
        let a = a.split_whitespace().collect::<Vec<_>>().join(" ");
        if !a.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&a)) {
            out.push(a);
        }
    }
    out
}

fn clean_name(name: &str) -> Result<String, EditError> {
    let n = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if n.is_empty() {
        Err(EditError::EmptyName)
    } else {
        Ok(n)
    }
}

/// Apply a patch in one transaction and return the device as it now stands.
pub fn patch_device(conn: &mut Connection, id: i64, p: &DevicePatch) -> Result<Device, EditError> {
    let tx = conn.transaction()?;
    let exists: Option<i64> = tx.query_row("SELECT id FROM devices WHERE id = ?1", [id], |r| r.get(0)).optional()?;
    if exists.is_none() {
        return Err(EditError::NotFound);
    }
    match &p.name {
        Some(Some(name)) => {
            tx.execute("UPDATE devices SET name = ?2, name_set_by_user = 1 WHERE id = ?1", params![id, clean_name(name)?])?;
        }
        Some(None) => {
            tx.execute(
                "UPDATE devices SET name = coalesce(source_name, name), name_set_by_user = 0 WHERE id = ?1",
                [id],
            )?;
        }
        None => {}
    }
    if let Some(aliases) = &p.aliases {
        let json = serde_json::to_string(&clean_aliases(aliases)).unwrap_or_else(|_| "[]".into());
        tx.execute("UPDATE devices SET aliases = ?2 WHERE id = ?1", params![id, json])?;
    }
    if let Some(room) = p.room_id {
        if let Some(r) = room {
            let known: Option<i64> = tx.query_row("SELECT id FROM rooms WHERE id = ?1", [r], |x| x.get(0)).optional()?;
            if known.is_none() {
                return Err(EditError::UnknownRoom);
            }
        }
        tx.execute("UPDATE devices SET room_id = ?2, room_set_by_user = 1 WHERE id = ?1", params![id, room])?;
    }
    if let Some(hidden) = p.hidden {
        tx.execute("UPDATE devices SET hidden = ?2 WHERE id = ?1", params![id, hidden])?;
    }
    tx.commit()?;
    load_device(conn, id)?.ok_or(EditError::NotFound)
}

pub fn load_room(conn: &Connection, id: i64) -> rusqlite::Result<Option<Room>> {
    conn.query_row("SELECT id, name, floor, aliases FROM rooms WHERE id = ?1", [id], |r| {
        Ok(Room {
            id: r.get(0)?,
            name: r.get(1)?,
            floor: r.get(2)?,
            aliases: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
        })
    })
    .optional()
}

/// Apply a patch to a room and return it as it now stands.
pub fn patch_room(conn: &mut Connection, id: i64, p: &RoomPatch) -> Result<Room, EditError> {
    let tx = conn.transaction()?;
    if load_room(&tx, id)?.is_none() {
        return Err(EditError::NotFound);
    }
    match &p.name {
        Some(Some(name)) => {
            tx.execute("UPDATE rooms SET name = ?2, name_set_by_user = 1 WHERE id = ?1", params![id, clean_name(name)?])?;
        }
        Some(None) => {
            tx.execute("UPDATE rooms SET name = coalesce(source_name, name), name_set_by_user = 0 WHERE id = ?1", [id])?;
        }
        None => {}
    }
    if let Some(aliases) = &p.aliases {
        let json = serde_json::to_string(&clean_aliases(aliases)).unwrap_or_else(|_| "[]".into());
        tx.execute("UPDATE rooms SET aliases = ?2, aliases_set_by_user = 1 WHERE id = ?1", params![id, json])?;
    }
    if let Some(floor) = &p.floor {
        let floor = floor.as_deref().map(str::trim).filter(|f| !f.is_empty());
        tx.execute("UPDATE rooms SET floor = ?2, floor_set_by_user = 1 WHERE id = ?1", params![id, floor])?;
    }
    tx.commit()?;
    load_room(conn, id)?.ok_or(EditError::NotFound)
}
