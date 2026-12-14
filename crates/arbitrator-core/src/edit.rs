//! Changes people make: names, aliases, rooms, hiding. Anything set here is
//! flagged so a later sync leaves it alone.

use arbitrator_api::{codes, Device, DevicePatch, Floor, FloorPatch, House, HousePatch, Room, RoomPatch};
use rusqlite::{params, Connection, OptionalExtension};

use crate::home::{load_device, load_floor, load_houses, room_row, ROOM_COLUMNS};

#[derive(Debug)]
pub enum EditError {
    NotFound,
    UnknownRoom,
    UnknownFloor,
    EmptyName,
    Db(rusqlite::Error),
}

impl EditError {
    /// Stable API code.
    pub fn code(&self) -> &'static str {
        match self {
            EditError::NotFound => codes::NOT_FOUND,
            EditError::UnknownRoom => codes::UNKNOWN_ROOM,
            EditError::UnknownFloor => codes::UNKNOWN_FLOOR,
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
    conn.query_row(
        &format!("SELECT {ROOM_COLUMNS} FROM rooms r LEFT JOIN floors f ON f.id = r.floor_id WHERE r.id = ?1"),
        [id],
        room_row,
    )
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
    if let Some(floor) = p.floor_id {
        if let Some(f) = floor {
            // The floor has to be in the room's own house.
            let ok: Option<i64> = tx
                .query_row(
                    "SELECT f.id FROM floors f JOIN rooms r ON r.house_id = f.house_id WHERE f.id = ?1 AND r.id = ?2",
                    params![f, id],
                    |r| r.get(0),
                )
                .optional()?;
            if ok.is_none() {
                return Err(EditError::UnknownFloor);
            }
        }
        tx.execute("UPDATE rooms SET floor_id = ?2, floor_set_by_user = 1 WHERE id = ?1", params![id, floor])?;
    }
    tx.commit()?;
    load_room(conn, id)?.ok_or(EditError::NotFound)
}

/// Make a floor (one a person adds, with no source).
pub fn add_floor(conn: &Connection, p: &FloorPatch) -> Result<Floor, EditError> {
    let Some(Some(name)) = &p.name else { return Err(EditError::EmptyName) };
    let name = clean_name(name)?;
    let house = match p.house_id {
        Some(h) => h,
        None => conn.query_row("SELECT min(id) FROM houses", [], |r| r.get(0))?,
    };
    let exists: Option<i64> = conn.query_row("SELECT id FROM houses WHERE id = ?1", [house], |r| r.get(0)).optional()?;
    if exists.is_none() {
        return Err(EditError::NotFound);
    }
    let level = p.level.flatten();
    conn.execute(
        "INSERT INTO floors (house_id, name, source_name, level, name_set_by_user, level_set_by_user)
         VALUES (?1, ?2, ?2, ?3, 1, 1)",
        params![house, name, level],
    )?;
    load_floor(conn, conn.last_insert_rowid())?.ok_or(EditError::NotFound)
}

/// Rename a floor or change its level. A value set here wins over the source.
pub fn patch_floor(conn: &mut Connection, id: i64, p: &FloorPatch) -> Result<Floor, EditError> {
    let tx = conn.transaction()?;
    if load_floor(&tx, id)?.is_none() {
        return Err(EditError::NotFound);
    }
    match &p.name {
        Some(Some(name)) => {
            tx.execute("UPDATE floors SET name = ?2, name_set_by_user = 1 WHERE id = ?1", params![id, clean_name(name)?])?;
        }
        Some(None) => {
            tx.execute("UPDATE floors SET name = coalesce(source_name, name), name_set_by_user = 0 WHERE id = ?1", [id])?;
        }
        None => {}
    }
    if let Some(level) = p.level {
        tx.execute("UPDATE floors SET level = ?2, level_set_by_user = 1 WHERE id = ?1", params![id, level])?;
    }
    tx.commit()?;
    load_floor(conn, id)?.ok_or(EditError::NotFound)
}

/// Rename a house.
pub fn patch_house(conn: &Connection, id: i64, p: &HousePatch) -> Result<House, EditError> {
    if let Some(name) = &p.name {
        conn.execute("UPDATE houses SET name = ?2 WHERE id = ?1", params![id, clean_name(name)?])?;
    }
    load_houses(conn)?.into_iter().find(|h| h.id == id).ok_or(EditError::NotFound)
}
