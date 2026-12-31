//! Changes people make: names, aliases, rooms, hiding. Anything set here is
//! flagged so a later sync leaves it alone.

use arbitrator_api::{codes, Device, DevicePatch, Duplicate, Floor, FloorPatch, House, HousePatch, Room, RoomPatch};
use rusqlite::{params, Connection, OptionalExtension};

use crate::home::{load_device, load_floor, load_houses, room_row, ROOM_COLUMNS};

#[derive(Debug)]
pub enum EditError {
    NotFound,
    UnknownRoom,
    UnknownFloor,
    EmptyName,
    UnknownEntity,
    SameDevice,
    SameRoom,
    IncompatibleDevices,
    BadHeight,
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
            EditError::UnknownEntity => codes::UNKNOWN_ENTITY,
            EditError::SameDevice => codes::SAME_DEVICE,
            EditError::SameRoom => codes::SAME_ROOM,
            EditError::IncompatibleDevices => codes::INCOMPATIBLE_DEVICES,
            EditError::BadHeight => codes::BAD_HEIGHT,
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
    if let Some(choice) = p.lights_follow {
        tx.execute("UPDATE devices SET lights_follow = ?2 WHERE id = ?1", params![id, choice])?;
    }
    if let Some(ext) = &p.preferred_entity {
        let entity: Option<i64> = tx
            .query_row("SELECT id FROM entities WHERE device_id = ?1 AND external_id = ?2", params![id, ext], |r| r.get(0))
            .optional()?;
        let entity = entity.ok_or(EditError::UnknownEntity)?;
        tx.execute("UPDATE devices SET preferred_entity = ?2 WHERE id = ?1", params![id, entity])?;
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
    let Some(before) = load_room(&tx, id)? else {
        return Err(EditError::NotFound);
    };
    match &p.name {
        Some(Some(name)) => {
            tx.execute("UPDATE rooms SET name = ?2, name_set_by_user = 1 WHERE id = ?1", params![id, clean_name(name)?])?;
        }
        Some(None) => {
            tx.execute("UPDATE rooms SET name = coalesce(source_name, name), name_set_by_user = 0 WHERE id = ?1", [id])?;
        }
        None => {}
    }
    if p.name.is_some() && p.aliases.is_none() {
        keep_old_room_name(&tx, id, &before)?;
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
    if let Some(on) = p.lights_at_sunset {
        tx.execute("UPDATE rooms SET lights_at_sunset = ?2 WHERE id = ?1", params![id, on])?;
    }
    if let Some(on) = p.tv_welcome {
        tx.execute("UPDATE rooms SET tv_welcome = ?2 WHERE id = ?1", params![id, on])?;
    }
    tx.commit()?;
    load_room(conn, id)?.ok_or(EditError::NotFound)
}

/// After a rename, keep the old name as an alias. The room's scanner still
/// reports it, and automations and presence find the room by it. Skipped when
/// another room has that name now.
fn keep_old_room_name(tx: &Connection, id: i64, before: &Room) -> rusqlite::Result<()> {
    let name: String = tx.query_row("SELECT name FROM rooms WHERE id = ?1", [id], |r| r.get(0))?;
    let taken: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM rooms WHERE id <> ?1 AND name = ?2 COLLATE NOCASE)",
        params![id, before.name],
        |r| r.get(0),
    )?;
    if taken || name.eq_ignore_ascii_case(&before.name) {
        return Ok(());
    }
    let mut aliases = before.aliases.clone();
    aliases.push(before.name.clone());
    let json = serde_json::to_string(&clean_aliases(&aliases)).unwrap_or_else(|_| "[]".into());
    tx.execute("UPDATE rooms SET aliases = ?2, aliases_set_by_user = 1 WHERE id = ?1", params![id, json])?;
    Ok(())
}

/// Where a room came from, read before a merge deletes it.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomOrigin {
    pub source: Option<String>,
    pub external: Option<String>,
    pub name: String,
    pub floor_id: Option<i64>,
}

pub fn room_origin(conn: &Connection, id: i64) -> rusqlite::Result<Option<RoomOrigin>> {
    conn.query_row("SELECT source_id, external_id, name, floor_id FROM rooms WHERE id = ?1", [id], |r| {
        Ok(RoomOrigin { source: r.get(0)?, external: r.get(1)?, name: r.get(2)?, floor_id: r.get(3)? })
    })
    .optional()
}

/// Fold room `from` into room `into`, for one room that two sources (or one
/// source twice) know by different names. Its devices move over, its names
/// become aliases of `into`, and it is deleted. If `into` has no floor it
/// takes `from`'s. Lights at sunset stay off if either room had them off. A
/// later sync puts whatever the source still has in `from`'s area into `into`,
/// so the merge holds even when the source keeps the old area.
pub fn merge_rooms(conn: &mut Connection, into: i64, from: i64, now: i64) -> Result<Room, EditError> {
    if into == from {
        return Err(EditError::SameRoom);
    }
    let tx = conn.transaction()?;
    let into_house: Option<i64> =
        tx.query_row("SELECT house_id FROM rooms WHERE id = ?1", [into], |r| r.get(0)).optional()?;
    let Some(into_house) = into_house else { return Err(EditError::NotFound) };
    let from_row: Option<(i64, String, String, Option<i64>)> = tx
        .query_row("SELECT house_id, name, aliases, floor_id FROM rooms WHERE id = ?1", [from], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((from_house, from_name, from_aliases, from_floor)) = from_row else { return Err(EditError::UnknownRoom) };
    if from_house != into_house {
        return Err(EditError::UnknownRoom);
    }
    let mut names = vec![from_name];
    names.extend(serde_json::from_str::<Vec<String>>(&from_aliases).unwrap_or_default());
    let names = serde_json::to_string(&clean_aliases(&names)).unwrap_or_else(|_| "[]".into());

    tx.execute("UPDATE devices SET room_id = ?1 WHERE room_id = ?2", params![into, from])?;
    // Rooms merged into `from` earlier now point at `into`.
    tx.execute("UPDATE room_merges SET room_id = ?1 WHERE room_id = ?2", params![into, from])?;
    tx.execute(
        "INSERT OR REPLACE INTO room_merges (room_id, source_id, external_id, names, merged_at)
         SELECT ?1, source_id, external_id, ?3, ?4 FROM rooms WHERE id = ?2",
        params![into, from, names, now],
    )?;
    if from_floor.is_some() {
        tx.execute(
            "UPDATE rooms SET floor_id = ?2, floor_set_by_user = 1 WHERE id = ?1 AND floor_id IS NULL",
            params![into, from_floor],
        )?;
    }
    // Switched off in either room, it stays off.
    tx.execute(
        "UPDATE rooms SET lights_at_sunset = 0
         WHERE id = ?1 AND EXISTS (SELECT 1 FROM rooms WHERE id = ?2 AND lights_at_sunset = 0)",
        params![into, from],
    )?;
    // Asked for in either room, it is wanted.
    tx.execute(
        "UPDATE rooms SET tv_welcome = 1
         WHERE id = ?1 AND EXISTS (SELECT 1 FROM rooms WHERE id = ?2 AND tv_welcome = 1)",
        params![into, from],
    )?;
    tx.execute("DELETE FROM rooms WHERE id = ?1", [from])?;
    tx.commit()?;
    load_room(conn, into)?.ok_or(EditError::NotFound)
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
    let height = check_height(p.height_m.flatten())?;
    conn.execute(
        "INSERT INTO floors (house_id, name, source_name, level, name_set_by_user, level_set_by_user, height_m)
         VALUES (?1, ?2, ?2, ?3, 1, 1, ?4)",
        params![house, name, level, height],
    )?;
    load_floor(conn, conn.last_insert_rowid())?.ok_or(EditError::NotFound)
}

/// A floor height in range, rounded to the centimetre.
fn check_height(h: Option<f64>) -> Result<Option<f64>, EditError> {
    match h {
        Some(h) if !arbitrator_api::FLOOR_HEIGHT_M.contains(&h) => Err(EditError::BadHeight),
        h => Ok(h.map(|h| (h * 100.0).round() / 100.0)),
    }
}

/// Rename a floor or change its level or height. A value set here wins over
/// the source.
pub fn patch_floor(conn: &mut Connection, id: i64, p: &FloorPatch) -> Result<Floor, EditError> {
    let height = p.height_m.map(check_height).transpose()?;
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
    if let Some(height) = height {
        tx.execute("UPDATE floors SET height_m = ?2 WHERE id = ?1", params![id, height])?;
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

fn device_exists(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    Ok(conn.query_row("SELECT 1 FROM devices WHERE id = ?1", [id], |_| Ok(())).optional()?.is_some())
}

/// Fold `from` into `into`: its entities move over, its aliases join, and it
/// is deleted. `into` keeps its name, room and preferred route, so the route
/// it already had stays first. Later syncs keep the entities where they are.
pub fn merge_devices(conn: &mut Connection, into: i64, from: i64) -> Result<Device, EditError> {
    if into == from {
        return Err(EditError::SameDevice);
    }
    let tx = conn.transaction()?;
    if !device_exists(&tx, into)? || !device_exists(&tx, from)? {
        return Err(EditError::NotFound);
    }
    let into_kind: String = tx.query_row("SELECT kind FROM devices WHERE id = ?1", [into], |r| r.get(0))?;
    let from_kind: String = tx.query_row("SELECT kind FROM devices WHERE id = ?1", [from], |r| r.get(0))?;
    if !arbitrator_api::can_combine_kinds(&into_kind, &from_kind) {
        return Err(EditError::IncompatibleDevices);
    }
    let aliases = |id: i64| -> rusqlite::Result<Vec<String>> {
        let json: String = tx.query_row("SELECT aliases FROM devices WHERE id = ?1", [id], |r| r.get(0))?;
        Ok(serde_json::from_str(&json).unwrap_or_default())
    };
    let mut all = aliases(into)?;
    all.extend(aliases(from)?);
    let from_name: String = tx.query_row("SELECT name FROM devices WHERE id = ?1", [from], |r| r.get(0))?;
    all.push(from_name);
    let into_name: String = tx.query_row("SELECT name FROM devices WHERE id = ?1", [into], |r| r.get(0))?;
    let merged: Vec<String> = clean_aliases(&all).into_iter().filter(|a| !a.eq_ignore_ascii_case(&into_name)).collect();
    tx.execute(
        "UPDATE devices SET aliases = ?2 WHERE id = ?1",
        params![into, serde_json::to_string(&merged).unwrap_or_else(|_| "[]".into())],
    )?;
    // Keep the current route first even though the moved entities may be older.
    tx.execute(
        "UPDATE devices SET preferred_entity = coalesce(preferred_entity,
            (SELECT min(id) FROM entities WHERE device_id = ?1)) WHERE id = ?1",
        [into],
    )?;
    tx.execute(
        "UPDATE devices SET lights_follow = coalesce(lights_follow, (SELECT lights_follow FROM devices WHERE id = ?2)) WHERE id = ?1",
        params![into, from],
    )?;
    tx.execute("UPDATE entities SET device_id = ?1 WHERE device_id = ?2", params![into, from])?;
    tx.execute("DELETE FROM devices WHERE id = ?1", [from])?;
    // A fan combined with its light is a fan, whichever was kept.
    crate::sync::refresh_kind(&tx, into)?;
    tx.commit()?;
    load_device(conn, into)?.ok_or(EditError::NotFound)
}

/// Remember that two devices are not the same thing.
pub fn dismiss_duplicate(conn: &Connection, a: i64, b: i64) -> Result<(), EditError> {
    if a == b {
        return Err(EditError::SameDevice);
    }
    if !device_exists(conn, a)? || !device_exists(conn, b)? {
        return Err(EditError::NotFound);
    }
    conn.execute("INSERT OR IGNORE INTO not_duplicates (a, b) VALUES (?1, ?2)", params![a.min(b), a.max(b)])?;
    Ok(())
}

/// Forget every "not the same" answer, so look-alikes are suggested again.
/// Merged devices stay merged.
pub fn forget_dismissed(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM not_duplicates", [])?;
    Ok(())
}

/// Attributes that move with what a device is doing. Two routes to one bulb
/// can describe its abilities differently (supported modes, kelvin range),
/// but report the same brightness and color.
const LEVELS: [&str; 8] = [
    "brightness",
    "color_temp_kelvin",
    "hs_color",
    "current_position",
    "temperature",
    "current_temperature",
    "percentage",
    "volume_level",
];

/// At least two levels are reported by both, and every level both report is
/// the same. One alone matches by chance: a lamp and a plug are often both at
/// full brightness, or set to one level together with their room. A level only
/// one route reports says nothing either way.
fn same_levels(x: &arbitrator_api::State, y: &arbitrator_api::State) -> bool {
    let mut shared = 0;
    for k in LEVELS {
        match (x.attributes.get(k), y.attributes.get(k)) {
            (Some(p), Some(q)) if p == q => shared += 1,
            (Some(_), Some(_)) => return false,
            _ => {}
        }
    }
    shared > 1
}

/// A ceiling fan and its light listed as two devices ("Loft Fan" and "Loft
/// Fan Light"): one is a fan, the other a light, and their names match once
/// the words fan and light are left out.
fn is_fan_and_light(a: &Device, b: &Device) -> bool {
    let kinds = [a.kind.as_str(), b.kind.as_str()];
    if !(kinds.contains(&"fan") && kinds.contains(&"light")) {
        return false;
    }
    let words = |n: &str| -> std::collections::BTreeSet<String> {
        n.split(|c: char| !c.is_alphanumeric())
            .map(str::to_lowercase)
            .filter(|w| !w.is_empty() && !matches!(w.as_str(), "fan" | "fans" | "light" | "lights" | "lamp" | "the"))
            .collect()
    };
    let (x, y) = (words(&a.name), words(&b.name));
    !x.is_empty() && x == y
}

/// Two devices reached through different integrations (Hue and Control4,
/// say) or different connectors. One integration does not list one bulb
/// twice, so a row of sockets from one integration that happen to sit at the
/// same brightness is not a duplicate. An unknown route counts as no.
fn different_routes(x: &arbitrator_api::Entity, y: &arbitrator_api::Entity) -> bool {
    if x.source != y.source {
        return true;
    }
    match (x.via.first(), y.via.first()) {
        (Some(p), Some(q)) => !p.eq_ignore_ascii_case(q),
        _ => false,
    }
}

/// The same name: the same characters in the same order, ignoring case and
/// surrounding spaces. No similarity matching, so "SmartLight1Socket" and
/// "SmartLight2Socket" are different names.
fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Device pairs that look like one thing reached two ways: same room and
/// kind, and either the same name or, for devices reached through different
/// integrations, an identical state with at least two equal levels
/// (brightness, color temperature...), which rarely match by chance.
/// Also a fan and a light that look like parts of one fixture (`parts`).
/// Pairs someone dismissed are left out. Visible devices only.
pub fn find_duplicates(conn: &Connection) -> rusqlite::Result<Vec<Duplicate>> {
    let home = crate::home::load_home(conn, false)?;
    let mut dismissed = std::collections::HashSet::new();
    let mut stmt = conn.prepare("SELECT a, b FROM not_duplicates")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
        dismissed.insert(row?);
    }
    let main = |d: &Device| d.entities.iter().find(|e| e.domain == d.kind && e.state.is_some()).cloned();
    let mut out = Vec::new();
    let devices: Vec<&Device> =
        home.devices.iter().filter(|d| d.room_id.is_some() && arbitrator_api::is_combinable_kind(&d.kind)).collect();
    for (i, a) in devices.iter().enumerate() {
        for b in &devices[i + 1..] {
            if a.room_id != b.room_id || dismissed.contains(&(a.id.min(b.id), a.id.max(b.id))) {
                continue;
            }
            if a.kind != b.kind {
                if is_fan_and_light(a, b) {
                    out.push(Duplicate { a: a.id.min(b.id), b: a.id.max(b.id), reason: "parts".into() });
                }
                continue;
            }
            let reason = if same_name(&a.name, &b.name) {
                "same_name"
            } else {
                let (Some(ea), Some(eb)) = (main(a), main(b)) else { continue };
                let (Some(x), Some(y)) = (&ea.state, &eb.state) else { continue };
                if different_routes(&ea, &eb) && x.value == y.value && x.value != "unavailable" && same_levels(x, y) {
                    "same_state"
                } else {
                    continue;
                }
            };
            out.push(Duplicate { a: a.id.min(b.id), b: a.id.max(b.id), reason: reason.into() });
        }
    }
    Ok(out)
}
