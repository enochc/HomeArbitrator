//! The read model behind `GET /v1/home`.

use std::collections::HashMap;

use arbitrator_api::{Device, Entity, Home, Room, State};
use rusqlite::{Connection, Result};
use serde_json::Value;

fn json_list(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

/// Rooms, visible devices and their current state.
pub fn load_home(conn: &Connection) -> Result<Home> {
    let mut stmt = conn.prepare_cached("SELECT id, name, floor, aliases FROM rooms ORDER BY name COLLATE NOCASE, id")?;
    let rooms: Vec<Room> = stmt
        .query_map([], |r| {
            Ok(Room { id: r.get(0)?, name: r.get(1)?, floor: r.get(2)?, aliases: json_list(&r.get::<_, String>(3)?) })
        })?
        .collect::<Result<_>>()?;

    // Devices that are visible and still have at least one present entity,
    // ordered by room name (no room last), then device name.
    let mut stmt = conn.prepare_cached(
        "SELECT d.id, d.name, d.aliases, d.room_id, d.kind
         FROM devices d LEFT JOIN rooms r ON r.id = d.room_id
         WHERE d.hidden = 0 AND EXISTS (SELECT 1 FROM entities e WHERE e.device_id = d.id AND e.present = 1)
         ORDER BY r.name IS NULL, r.name COLLATE NOCASE, d.name COLLATE NOCASE, d.id",
    )?;
    let mut devices: Vec<Device> = stmt
        .query_map([], |r| {
            Ok(Device {
                id: r.get(0)?,
                name: r.get(1)?,
                aliases: json_list(&r.get::<_, String>(2)?),
                room_id: r.get(3)?,
                kind: r.get(4)?,
                entities: Vec::new(),
            })
        })?
        .collect::<Result<_>>()?;
    let index: HashMap<i64, usize> = devices.iter().enumerate().map(|(i, d)| (d.id, i)).collect();

    let mut stmt = conn.prepare_cached(
        "SELECT e.device_id, e.external_id, e.source_id, e.name, e.domain, e.actions,
                s.value, s.attributes, s.changed
         FROM entities e LEFT JOIN state s ON s.entity_id = e.id
         WHERE e.present = 1
         ORDER BY e.device_id, e.external_id",
    )?;
    let rows = stmt.query_map([], |r| {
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

    let synced_at: Option<i64> = conn.query_row("SELECT max(last_sync) FROM sources", [], |r| r.get(0))?;
    Ok(Home { rooms, devices, synced_at })
}
