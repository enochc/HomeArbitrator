//! The read model behind `GET /v1/home`.

use std::collections::{HashMap, HashSet};

use arbitrator_api::{Device, Entity, Floor, Home, House, Room, State};
use rusqlite::{Connection, Result};
use serde_json::Value;

fn json_list(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

/// The columns [`room_row`] reads, from `rooms r LEFT JOIN floors f`. The
/// last one gathers the names of rooms merged into this one.
pub(crate) const ROOM_COLUMNS: &str = "r.id, r.name, r.house_id, r.floor_id, f.name, r.aliases,
    (SELECT json_group_array(n.value ORDER BY m.id, n.key) FROM room_merges m, json_each(m.names) n WHERE m.room_id = r.id)";

pub(crate) fn room_row(r: &rusqlite::Row) -> Result<Room> {
    let name: String = r.get(1)?;
    // A merged room's old names stay spoken aliases, whatever the source says.
    let mut aliases = json_list(&r.get::<_, String>(5)?);
    aliases.extend(json_list(&r.get::<_, Option<String>>(6)?.unwrap_or_default()));
    let aliases = crate::edit::clean_aliases(&aliases).into_iter().filter(|a| !a.eq_ignore_ascii_case(&name)).collect();
    Ok(Room { id: r.get(0)?, name, house_id: r.get(2)?, floor_id: r.get(3)?, floor: r.get(4)?, aliases, lights: Vec::new() })
}

pub fn load_houses(conn: &Connection) -> Result<Vec<House>> {
    let mut stmt = conn.prepare_cached("SELECT id, name FROM houses ORDER BY id")?;
    let houses = stmt.query_map([], |r| Ok(House { id: r.get(0)?, name: r.get(1)? }))?.collect();
    houses
}

pub fn load_floors(conn: &Connection) -> Result<Vec<Floor>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, house_id, name, level, height_m FROM floors
         ORDER BY house_id, level IS NULL, level, name COLLATE NOCASE, id",
    )?;
    let floors = stmt
        .query_map([], |r| {
            Ok(Floor { id: r.get(0)?, house_id: r.get(1)?, name: r.get(2)?, level: r.get(3)?, height_m: r.get(4)? })
        })?
        .collect();
    floors
}

pub fn load_floor(conn: &Connection, id: i64) -> Result<Option<Floor>> {
    Ok(load_floors(conn)?.into_iter().find(|f| f.id == id))
}

/// Houses, floors, rooms, devices and their current state. Hidden devices
/// only with `include_hidden`.
pub fn load_home(conn: &Connection, include_hidden: bool) -> Result<Home> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {ROOM_COLUMNS} FROM rooms r LEFT JOIN floors f ON f.id = r.floor_id
         ORDER BY r.name COLLATE NOCASE, r.id"
    ))?;
    let rooms: Vec<Room> = stmt.query_map([], room_row)?.collect::<Result<_>>()?;

    let devices = load_devices(conn, None, include_hidden)?;
    let synced_at: Option<i64> = conn.query_row("SELECT max(last_sync) FROM sources", [], |r| r.get(0))?;
    Ok(Home { houses: load_houses(conn)?, floors: load_floors(conn)?, rooms, devices, synced_at })
}

/// One device, hidden or not, if it exists and its source still reports it.
pub fn load_device(conn: &Connection, id: i64) -> Result<Option<Device>> {
    Ok(load_devices(conn, Some(id), true)?.into_iter().next())
}

/// The devices a person put in (`true`) or took out of (`false`) the "Lights
/// follow people" rule. The others go by their kind and name.
pub fn lights_follow(conn: &Connection) -> Result<HashMap<i64, bool>> {
    conn.prepare_cached("SELECT id, lights_follow FROM devices WHERE lights_follow IS NOT NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

/// The rooms where "Lights follow people" leaves the lights alone at sunset,
/// even with someone there.
pub fn no_lights_at_sunset(conn: &Connection) -> Result<HashSet<i64>> {
    conn.prepare_cached("SELECT id FROM rooms WHERE lights_at_sunset = 0")?.query_map([], |r| r.get(0))?.collect()
}

/// The rooms where "Lights follow people" leaves the lights off while the TV is
/// on, and whoever comes in is welcomed on its screen instead.
pub fn tv_welcome(conn: &Connection) -> Result<HashSet<i64>> {
    conn.prepare_cached("SELECT id FROM rooms WHERE tv_welcome = 1")?.query_map([], |r| r.get(0))?.collect()
}

fn load_devices(conn: &Connection, only: Option<i64>, include_hidden: bool) -> Result<Vec<Device>> {
    // Devices that still have at least one present entity, ordered by room
    // name (no room last), then device name.
    let mut stmt = conn.prepare_cached(
        "SELECT d.id, d.name, d.aliases, d.room_id, d.kind, d.hidden
         FROM devices d LEFT JOIN rooms r ON r.id = d.room_id
         WHERE (?1 OR d.hidden = 0) AND (?2 IS NULL OR d.id = ?2)
           AND EXISTS (SELECT 1 FROM entities e WHERE e.device_id = d.id AND e.present = 1)
         ORDER BY r.name IS NULL, r.name COLLATE NOCASE, d.name COLLATE NOCASE, d.id",
    )?;
    let mut devices: Vec<Device> = stmt
        .query_map(rusqlite::params![include_hidden, only], |r| {
            Ok(Device {
                id: r.get(0)?,
                name: r.get(1)?,
                aliases: json_list(&r.get::<_, String>(2)?),
                room_id: r.get(3)?,
                kind: r.get(4)?,
                hidden: r.get(5)?,
                entities: Vec::new(),
            })
        })?
        .collect::<Result<_>>()?;
    let index: HashMap<i64, usize> = devices.iter().enumerate().map(|(i, d)| (d.id, i)).collect();

    let mut stmt = conn.prepare_cached(
        "SELECT e.device_id, e.external_id, e.source_id, e.name, e.domain, e.actions,
                s.value, s.attributes, s.changed, e.via, e.controls
         FROM entities e LEFT JOIN state s ON s.entity_id = e.id
         JOIN devices d ON d.id = e.device_id
         WHERE e.present = 1 AND (?1 IS NULL OR e.device_id = ?1)
         ORDER BY e.device_id, e.id IS NOT d.preferred_entity, e.id",
    )?;
    let rows = stmt.query_map([only], |r| {
        let value: Option<String> = r.get(6)?;
        let state = match value {
            Some(value) => {
                let attrs: Option<String> = r.get(7)?;
                let attributes = attrs
                    .and_then(|a| serde_json::from_str::<Value>(&a).ok())
                    .and_then(|v| match v {
                        Value::Object(m) => Some(m),
                        _ => None,
                    })
                    .unwrap_or_default();
                Some(State { value, attributes, changed: r.get(8)? })
            }
            None => None,
        };
        Ok((
            r.get::<_, i64>(0)?,
            Entity {
                id: r.get(1)?,
                source: r.get(2)?,
                name: r.get(3)?,
                domain: r.get(4)?,
                actions: json_list(&r.get::<_, String>(5)?),
                via: json_list(&r.get::<_, String>(9)?),
                controls: serde_json::from_str(&r.get::<_, String>(10)?).unwrap_or_default(),
                state,
            },
        ))
    })?;
    for row in rows {
        let (device_id, entity) = row?;
        if let Some(&i) = index.get(&device_id) {
            devices[i].entities.push(entity);
        }
    }
    Ok(devices)
}
