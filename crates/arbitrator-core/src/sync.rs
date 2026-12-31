//! Folding a source's discovery into the database.
//!
//! One call is one transaction, so a refresh is a single batch of writes. State
//! rows are rewritten only when the value or attributes actually differ, so an
//! unchanged refresh writes almost nothing to the SD card. `events` logs what
//! devices did (a light went off, a lock opened): not their attributes, and
//! not sensors, the sun or the weather, which change all day.

use std::collections::{HashMap, HashSet};

use arbitrator_api::SourceReport;
use rusqlite::{params, Connection, OptionalExtension, Result};

use crate::model::{device_kind, only_reports, Discovery, DiscoveredEntity, EntityState};

/// Default event retention, in days.
pub const DEFAULT_EVENT_DAYS: i64 = 30;

/// Make sure a source row exists. Safe to call on every start.
pub fn ensure_source(conn: &Connection, id: &str, kind: &str) -> Result<()> {
    conn.execute("INSERT INTO sources (id, kind) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET kind = ?2", params![id, kind])?;
    Ok(())
}

/// Record that a discovery attempt failed, without touching any other rows.
pub fn record_failure(conn: &Connection, source: &str, code: &str) -> Result<()> {
    conn.execute("UPDATE sources SET status = 'error', last_error = ?2 WHERE id = ?1", params![source, code])?;
    Ok(())
}

/// Apply a full discovery from `source` at time `now`.
///
/// Entities the source no longer reports are marked absent rather than
/// deleted, so a device keeps its Arbitrator name and room if it comes back.
pub fn apply_discovery(conn: &mut Connection, source: &str, found: &Discovery, now: i64) -> Result<SourceReport> {
    let tx = conn.transaction()?;
    let mut report = SourceReport { source: source.to_string(), ok: true, ..Default::default() };

    let rooms = sync_rooms(&tx, source, found, &mut report)?;

    let mut seen = HashSet::new();
    let mut touched_devices = HashSet::new();
    for e in &found.entities {
        seen.insert(e.external_id.as_str());
        let (entity_id, device_id, existed) = upsert_entity(&tx, source, e, &rooms, now, &mut report)?;
        touched_devices.insert(device_id);
        if let Some(s) = &e.state {
            if write_state(&tx, entity_id, &e.domain, s, now)? && existed {
                report.states_changed += 1;
            }
        }
    }

    // Anything present before but missing now is gone from the source.
    let mut stmt = tx.prepare("SELECT id, external_id, device_id FROM entities WHERE source_id = ?1 AND present = 1")?;
    let gone: Vec<(i64, i64)> = stmt
        .query_map([source], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?
        .filter_map(|r| r.ok())
        .filter(|(_, ext, _)| !seen.contains(ext.as_str()))
        .map(|(id, _, dev)| (id, dev))
        .collect();
    drop(stmt);
    for (id, dev) in gone {
        tx.execute("UPDATE entities SET present = 0 WHERE id = ?1", [id])?;
        touched_devices.insert(dev);
        report.entities_removed += 1;
    }

    for dev in touched_devices {
        refresh_kind(&tx, dev)?;
    }

    tx.execute(
        "UPDATE sources SET status = 'ok', last_error = NULL, last_sync = ?2 WHERE id = ?1",
        params![source, now],
    )?;
    tx.commit()?;
    Ok(report)
}

/// A pushed change that was saved.
#[derive(Debug, Clone, PartialEq)]
pub struct Changed {
    pub device: i64,
    pub domain: String,
    /// The value changed, not only the attributes.
    pub value: bool,
}

/// Apply pushed state changes from `source` in one transaction. Changes for
/// entities the database doesn't know (or that are absent) are ignored: new
/// devices arrive through discovery. Returns the states that changed.
pub fn apply_state_changes(
    conn: &mut Connection,
    source: &str,
    changes: &[(String, EntityState)],
    now: i64,
) -> Result<Vec<Changed>> {
    let tx = conn.transaction()?;
    let mut changed = Vec::new();
    for (external_id, state) in changes {
        let known: Option<(i64, String, i64, Option<String>)> = tx
            .query_row(
                "SELECT e.id, e.domain, e.device_id, s.value FROM entities e LEFT JOIN state s ON s.entity_id = e.id
                 WHERE e.source_id = ?1 AND e.external_id = ?2 AND e.present = 1",
                params![source, external_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        if let Some((id, domain, device, before)) = known {
            if write_state(&tx, id, &domain, state, now)? {
                changed.push(Changed { device, domain, value: before.as_ref() != Some(&state.value) });
            }
        }
    }
    tx.commit()?;
    Ok(changed)
}

/// Drop events older than `days`. Returns how many went.
pub fn trim_events(conn: &Connection, now: i64, days: i64) -> Result<usize> {
    conn.execute("DELETE FROM events WHERE at < ?1", [now - days * 86_400])
}

/// How long the voice command log is kept.
pub const COMMAND_DAYS: i64 = 365;

/// Drop voice commands older than [`COMMAND_DAYS`].
pub fn trim_commands(conn: &Connection, now: i64) -> Result<usize> {
    conn.execute("DELETE FROM commands WHERE at < ?1", [now - COMMAND_DAYS * 86_400])
}

/// Floors from the source, by its floor ID. A floor a person made with the
/// same name in the same house is adopted rather than duplicated (that is
/// also how floors carried over from the old text column get linked).
fn sync_floors(tx: &Connection, source: &str, house: i64, found: &Discovery) -> Result<HashMap<String, i64>> {
    let mut map = HashMap::new();
    for f in &found.floors {
        let existing: Option<i64> = tx
            .query_row(
                "SELECT id FROM floors WHERE source_id = ?1 AND external_id = ?2",
                params![source, f.external_id],
                |r| r.get(0),
            )
            .optional()?;
        let adopt = || -> Result<Option<i64>> {
            tx.query_row(
                "SELECT id FROM floors WHERE source_id IS NULL AND house_id = ?1 AND lower(name) = lower(?2) ORDER BY id",
                params![house, f.name],
                |r| r.get(0),
            )
            .optional()
        };
        let id = match existing.map(Ok).or_else(|| adopt().transpose()).transpose()? {
            Some(id) => {
                tx.execute(
                    "UPDATE floors SET
                        source_id = ?2, external_id = ?3, source_name = ?4, house_id = ?6,
                        name = CASE WHEN name_set_by_user THEN name ELSE ?4 END,
                        level = CASE WHEN level_set_by_user THEN level ELSE ?5 END
                     WHERE id = ?1",
                    params![id, source, f.external_id, f.name, f.level, house],
                )?;
                id
            }
            None => {
                tx.execute(
                    "INSERT INTO floors (house_id, name, source_name, level, source_id, external_id)
                     VALUES (?1, ?2, ?2, ?3, ?4, ?5)",
                    params![house, f.name, f.level, source, f.external_id],
                )?;
                tx.last_insert_rowid()
            }
        };
        map.insert(f.external_id.clone(), id);
    }
    Ok(map)
}

fn sync_rooms(
    tx: &Connection,
    source: &str,
    found: &Discovery,
    report: &mut SourceReport,
) -> Result<HashMap<String, i64>> {
    let house: i64 = tx.query_row("SELECT house_id FROM sources WHERE id = ?1", [source], |r| r.get(0))?;
    let floors = sync_floors(tx, source, house, found)?;
    let mut map = HashMap::new();
    for a in &found.areas {
        let floor = a.floor.as_ref().and_then(|f| floors.get(f)).copied();
        let aliases = serde_json::to_string(&a.aliases).unwrap_or_else(|_| "[]".into());
        // An area whose room was merged into another lands in that one.
        let merged: Option<i64> = tx
            .query_row(
                "SELECT room_id FROM room_merges WHERE source_id = ?1 AND external_id = ?2",
                params![source, a.external_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(room) = merged {
            map.insert(a.external_id.clone(), room);
            continue;
        }
        let existing: Option<i64> = tx
            .query_row(
                "SELECT id FROM rooms WHERE source_id = ?1 AND external_id = ?2",
                params![source, a.external_id],
                |r| r.get(0),
            )
            .optional()?;
        let id = match existing {
            Some(id) => {
                // Each field follows the source until a person sets it.
                tx.execute(
                    "UPDATE rooms SET
                        source_name = ?2,
                        name = CASE WHEN name_set_by_user THEN name ELSE ?2 END,
                        floor_id = CASE WHEN floor_set_by_user THEN floor_id ELSE ?3 END,
                        aliases = CASE WHEN aliases_set_by_user THEN aliases ELSE ?4 END,
                        house_id = ?5
                     WHERE id = ?1",
                    params![id, a.name, floor, aliases, house],
                )?;
                id
            }
            None => {
                tx.execute(
                    "INSERT INTO rooms (name, source_name, floor_id, aliases, source_id, external_id, house_id)
                     VALUES (?1, ?1, ?2, ?3, ?4, ?5, ?6)",
                    params![a.name, floor, aliases, source, a.external_id, house],
                )?;
                report.rooms_added += 1;
                tx.last_insert_rowid()
            }
        };
        map.insert(a.external_id.clone(), id);
    }
    Ok(map)
}

/// Returns (entity row id, device id, whether the entity row already existed).
fn upsert_entity(
    tx: &Connection,
    source: &str,
    e: &DiscoveredEntity,
    rooms: &HashMap<String, i64>,
    now: i64,
    report: &mut SourceReport,
) -> Result<(i64, i64, bool)> {
    let actions = serde_json::to_string(&e.actions).unwrap_or_else(|_| "[]".into());
    let via = serde_json::to_string(&e.via).unwrap_or_else(|_| "[]".into());
    let ext_device = e.device.as_ref().map(|d| d.external_id.as_str());
    let device_name = e.device.as_ref().map_or(e.name.as_str(), |d| d.name.as_str());
    // The device's area wins for the device; an entity in another area than
    // its device still lands with the device. Fall back to the entity's area.
    let area = e.device.as_ref().and_then(|d| d.area.as_ref()).or(e.area.as_ref());
    let room = area.and_then(|a| rooms.get(a)).copied();

    let existing: Option<(i64, i64)> = tx
        .query_row(
            "SELECT id, device_id FROM entities WHERE source_id = ?1 AND external_id = ?2",
            params![source, e.external_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let controls = e.controls.as_ref().map(|c| serde_json::to_string(c).unwrap_or_else(|_| "{}".into()));
    if let Some((id, device_id)) = existing {
        tx.execute(
            "UPDATE entities SET name = ?2, domain = ?3, actions = ?4, external_device = ?5, via = ?6, present = 1,
                    controls = coalesce(?7, controls)
             WHERE id = ?1",
            params![id, e.name, e.domain, actions, ext_device, via, controls],
        )?;
        // A merged device holds entities from more than one route. Only the
        // route it started from (its oldest entity's grouping) names and
        // places it, so two sources don't take turns renaming it.
        const LEADS: &str = "NOT EXISTS (SELECT 1 FROM entities o WHERE o.device_id = ?1 AND o.id < ?3
                                AND (o.source_id <> ?4 OR o.external_device IS NOT ?5 OR o.external_device IS NULL))";
        tx.execute(
            &format!("UPDATE devices SET source_name = ?2 WHERE id = ?1 AND source_name IS NOT ?2 AND {LEADS}"),
            params![device_id, device_name, id, source, ext_device],
        )?;
        tx.execute(
            &format!("UPDATE devices SET name = ?2 WHERE id = ?1 AND name_set_by_user = 0 AND name <> ?2 AND {LEADS}"),
            params![device_id, device_name, id, source, ext_device],
        )?;
        tx.execute(
            &format!("UPDATE devices SET room_id = ?2 WHERE id = ?1 AND room_set_by_user = 0 AND room_id IS NOT ?2 AND {LEADS}"),
            params![device_id, room, id, source, ext_device],
        )?;
        return Ok((id, device_id, true));
    }

    // New entity: join the device its siblings already belong to, if any.
    let sibling_device: Option<i64> = match ext_device {
        Some(d) => tx
            .query_row(
                "SELECT device_id FROM entities WHERE source_id = ?1 AND external_device = ?2 LIMIT 1",
                params![source, d],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };
    let device_id = match sibling_device {
        Some(d) => d,
        None => {
            tx.execute(
                "INSERT INTO devices (name, source_name, room_id, kind, hidden, created_at) VALUES (?1, ?1, ?2, ?3, ?4, ?5)",
                params![device_name, room, e.domain, e.hidden, now],
            )?;
            report.devices_added += 1;
            tx.last_insert_rowid()
        }
    };
    tx.execute(
        "INSERT INTO entities (device_id, source_id, external_id, external_device, name, domain, actions, via, controls)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, coalesce(?9, '{}'))",
        params![device_id, source, e.external_id, ext_device, e.name, e.domain, actions, via, controls],
    )?;
    report.entities_added += 1;
    Ok((tx.last_insert_rowid(), device_id, false))
}

/// Write the state if it differs, and log it when a device did something.
/// Returns whether anything changed.
fn write_state(tx: &Connection, entity_id: i64, domain: &str, s: &EntityState, now: i64) -> Result<bool> {
    // serde_json's Map is sorted by key, so this string is canonical.
    let attrs = serde_json::to_string(&s.attributes).unwrap_or_else(|_| "{}".into());
    let old: Option<(String, String)> = tx
        .query_row("SELECT value, attributes FROM state WHERE entity_id = ?1", [entity_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    match old {
        Some((v, a)) if v == s.value && a == attrs => Ok(false),
        Some((v, _)) => {
            tx.execute(
                "UPDATE state SET value = ?2, attributes = ?3, changed = ?4, updated_at = ?5 WHERE entity_id = ?1",
                params![entity_id, s.value, attrs, s.changed, now],
            )?;
            if v != s.value && !only_reports(domain) {
                let data = serde_json::json!({ "from": v, "to": s.value }).to_string();
                tx.execute(
                    "INSERT INTO events (at, kind, entity_id, data) VALUES (?1, 'state', ?2, ?3)",
                    params![now, entity_id, data],
                )?;
            }
            Ok(true)
        }
        None => {
            tx.execute(
                "INSERT INTO state (entity_id, value, attributes, changed, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![entity_id, s.value, attrs, s.changed, now],
            )?;
            Ok(true)
        }
    }
}

pub(crate) fn refresh_kind(tx: &Connection, device_id: i64) -> Result<()> {
    let mut stmt = tx.prepare_cached("SELECT domain FROM entities WHERE device_id = ?1 AND present = 1 ORDER BY id")?;
    let domains: Vec<String> = stmt.query_map([device_id], |r| r.get(0))?.collect::<Result<_>>()?;
    if domains.is_empty() {
        return Ok(());
    }
    let kind = device_kind(domains.iter().map(String::as_str));
    tx.execute("UPDATE devices SET kind = ?2 WHERE id = ?1 AND kind <> ?2", params![device_id, kind])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;
    use crate::home::load_home;
    use crate::model::{DiscoveredArea, DiscoveredDevice};
    use serde_json::json;

    fn entity(id: &str, device: Option<(&str, &str)>, area: Option<&str>, value: &str) -> DiscoveredEntity {
        DiscoveredEntity {
            external_id: id.into(),
            name: id.into(),
            domain: id.split('.').next().unwrap().into(),
            device: device.map(|(d, n)| DiscoveredDevice { external_id: d.into(), name: n.into(), area: None }),
            area: area.map(Into::into),
            actions: vec!["turn_on".into()],
            via: vec![],
            hidden: false,
            controls: None,
            state: Some(EntityState { value: value.into(), attributes: Default::default(), changed: None }),
        }
    }

    fn discovery(value: &str) -> Discovery {
        Discovery {
            floors: vec![],
            areas: vec![DiscoveredArea { external_id: "office".into(), name: "Office".into(), floor: None, aliases: vec![] }],
            entities: vec![
                entity("light.a", Some(("dev1", "Desk")), Some("office"), value),
                entity("switch.a", Some(("dev1", "Desk")), None, "off"),
                entity("climate.b", None, None, "heat"),
            ],
        }
    }

    fn setup() -> Connection {
        let c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        c
    }

    #[test]
    fn first_sync_creates_rooms_devices_and_state() {
        let mut c = setup();
        let r = apply_discovery(&mut c, "ha_main", &discovery("on"), 100).unwrap();
        assert_eq!((r.rooms_added, r.devices_added, r.entities_added), (1, 2, 3));
        assert_eq!(r.states_changed, 0, "first sighting is not a change");

        let home = load_home(&c, false).unwrap();
        assert_eq!(home.rooms[0].name, "Office");
        assert_eq!(home.synced_at, Some(100));
        assert_eq!(home.devices.len(), 2);
        // Room-assigned devices sort before unassigned ones.
        let desk = &home.devices[0];
        assert_eq!(desk.name, "Desk");
        assert_eq!(desk.kind, "light", "light outranks switch");
        assert_eq!(desk.room_id, Some(home.rooms[0].id));
        assert_eq!(desk.entities.len(), 2);
        assert_eq!(home.devices[1].kind, "climate");
        assert_eq!(home.devices[1].room_id, None);
    }

    #[test]
    fn controls_are_stored_and_kept_when_the_source_cannot_say() {
        let mut c = setup();
        let mut d = discovery("on");
        let mut controls = crate::Controls::default();
        controls.options.insert("set_mode".into(), vec!["heat".into(), "off".into()]);
        controls.ranges.insert("set_temperature".into(), crate::ValueRange { min: 7.0, max: 35.0, step: Some(0.5) });
        d.entities[2].controls = Some(controls.clone());
        apply_discovery(&mut c, "ha_main", &d, 100).unwrap();
        let stat = |c: &Connection| {
            let home = load_home(c, false).unwrap();
            home.devices.iter().find(|d| d.kind == "climate").unwrap().entities[0].controls.clone()
        };
        assert_eq!(stat(&c), controls);

        // Unavailable at the next refresh: the source says nothing, keep them.
        d.entities[2].controls = None;
        apply_discovery(&mut c, "ha_main", &d, 200).unwrap();
        assert_eq!(stat(&c), controls);

        // The source now reports none: cleared.
        d.entities[2].controls = Some(Default::default());
        apply_discovery(&mut c, "ha_main", &d, 300).unwrap();
        assert!(stat(&c).is_empty());
    }

    #[test]
    fn unchanged_refresh_writes_no_events_and_changes_are_logged() {
        let mut c = setup();
        apply_discovery(&mut c, "ha_main", &discovery("on"), 100).unwrap();
        let r = apply_discovery(&mut c, "ha_main", &discovery("on"), 200).unwrap();
        assert_eq!(r, SourceReport { source: "ha_main".into(), ok: true, ..Default::default() });
        let events: i64 = c.query_row("SELECT count(*) FROM events", [], |r| r.get(0)).unwrap();
        assert_eq!(events, 0);

        let r = apply_discovery(&mut c, "ha_main", &discovery("off"), 300).unwrap();
        assert_eq!(r.states_changed, 1);
        let data: String = c.query_row("SELECT data FROM events", [], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&data).unwrap(), json!({ "from": "on", "to": "off" }));
    }

    #[test]
    fn vanished_entities_are_hidden_and_return_to_the_same_device() {
        let mut c = setup();
        apply_discovery(&mut c, "ha_main", &discovery("on"), 100).unwrap();
        let mut d = discovery("on");
        d.entities.retain(|e| e.external_id != "climate.b");
        let r = apply_discovery(&mut c, "ha_main", &d, 200).unwrap();
        assert_eq!(r.entities_removed, 1);
        assert_eq!(load_home(&c, false).unwrap().devices.len(), 1);

        let before: i64 = c.query_row("SELECT device_id FROM entities WHERE external_id='climate.b'", [], |r| r.get(0)).unwrap();
        let r = apply_discovery(&mut c, "ha_main", &discovery("on"), 300).unwrap();
        assert_eq!((r.entities_added, r.devices_added), (0, 0));
        let after: i64 = c.query_row("SELECT device_id FROM entities WHERE external_id='climate.b'", [], |r| r.get(0)).unwrap();
        assert_eq!(before, after);
        assert_eq!(load_home(&c, false).unwrap().devices.len(), 2);
    }

    #[test]
    fn user_names_and_rooms_survive_a_sync() {
        let mut c = setup();
        apply_discovery(&mut c, "ha_main", &discovery("on"), 100).unwrap();
        c.execute("UPDATE devices SET name = 'Reading lamp', name_set_by_user = 1, room_id = NULL, room_set_by_user = 1 WHERE name = 'Desk'", []).unwrap();
        c.execute("UPDATE rooms SET name = 'Study', name_set_by_user = 1", []).unwrap();
        apply_discovery(&mut c, "ha_main", &discovery("on"), 200).unwrap();
        let home = load_home(&c, false).unwrap();
        assert_eq!(home.rooms[0].name, "Study");
        let lamp = home.devices.iter().find(|d| d.name == "Reading lamp").expect("rename kept");
        assert_eq!(lamp.room_id, None);
    }

    #[test]
    fn hidden_devices_stay_out_of_home() {
        let mut c = setup();
        let mut d = discovery("on");
        d.entities[2].hidden = true;
        apply_discovery(&mut c, "ha_main", &d, 100).unwrap();
        assert_eq!(load_home(&c, false).unwrap().devices.len(), 1);
    }

    #[test]
    fn pushed_changes_update_known_entities_only() {
        let mut c = setup();
        apply_discovery(&mut c, "ha_main", &discovery("on"), 100).unwrap();
        let off = EntityState { value: "off".into(), attributes: Default::default(), changed: None };
        let changes = vec![
            ("light.a".to_string(), off.clone()),
            ("light.a".to_string(), off.clone()),
            ("light.unknown".to_string(), off.clone()),
        ];
        assert_eq!(apply_state_changes(&mut c, "ha_main", &changes, 200).unwrap().len(), 1);
        let home = load_home(&c, false).unwrap();
        let a = home.devices.iter().flat_map(|d| &d.entities).find(|e| e.id == "light.a").unwrap();
        assert_eq!(a.state.as_ref().unwrap().value, "off");
        let events: i64 = c.query_row("SELECT count(*) FROM events", [], |r| r.get(0)).unwrap();
        assert_eq!(events, 1);
    }

    #[test]
    fn events_leave_out_sensors_and_attribute_changes() {
        let mut c = setup();
        let mut d = discovery("on");
        d.entities.push(entity("sensor.power", None, None, "10"));
        apply_discovery(&mut c, "ha_main", &d, 100).unwrap();
        let st = |value: &str, brightness: i64| {
            let attributes = json!({ "brightness": brightness }).as_object().unwrap().clone();
            EntityState { value: value.into(), attributes, changed: None }
        };
        let changes = [
            ("sensor.power".to_string(), st("11", 0)),
            ("light.a".to_string(), st("on", 90)),
            ("light.a".to_string(), st("off", 0)),
        ];
        assert_eq!(apply_state_changes(&mut c, "ha_main", &changes, 200).unwrap().len(), 3, "all three are saved");
        let logged: Vec<String> =
            c.prepare("SELECT data FROM events").unwrap().query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(logged, [r#"{"from":"on","to":"off"}"#]);
    }

    #[test]
    fn old_events_are_trimmed() {
        let mut c = setup();
        apply_discovery(&mut c, "ha_main", &discovery("on"), 0).unwrap();
        apply_discovery(&mut c, "ha_main", &discovery("off"), 10).unwrap();
        assert_eq!(trim_events(&c, 10 + 31 * 86_400, DEFAULT_EVENT_DAYS).unwrap(), 1);
    }
}

#[cfg(test)]
mod edit_tests {
    use super::*;
    use crate::db::open_in_memory;
    use crate::edit::{merge_rooms, patch_device, patch_room, EditError};
    use crate::home::{load_device, load_floor, load_home};
    use crate::edit::{add_floor, patch_floor};
    use crate::model::{DiscoveredArea, DiscoveredDevice, DiscoveredFloor};
    use arbitrator_api::{DevicePatch, FloorPatch, RoomPatch};

    fn discovery(device_name: &str, area_aliases: &[&str]) -> Discovery {
        Discovery {
            floors: vec![DiscoveredFloor { external_id: "main".into(), name: "Main".into(), level: Some(0) }],
            areas: vec![DiscoveredArea {
                external_id: "office".into(),
                name: "Office".into(),
                floor: Some("main".into()),
                aliases: area_aliases.iter().map(|s| s.to_string()).collect(),
            }],
            entities: vec![DiscoveredEntity {
                external_id: "light.hue".into(),
                name: device_name.into(),
                domain: "light".into(),
                device: Some(DiscoveredDevice { external_id: "d".into(), name: device_name.into(), area: Some("office".into()) }),
                area: None,
                actions: vec![],
                via: vec![],
                hidden: false,
                controls: None,
                state: None,
            }],
        }
    }

    fn setup() -> (Connection, i64, i64) {
        let mut c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        apply_discovery(&mut c, "ha_main", &discovery("Philips Hue Light (OS 3.3.0+) Hue lamp", &[]), 1).unwrap();
        let home = load_home(&c, false).unwrap();
        (c, home.devices[0].id, home.rooms[0].id)
    }

    /// Home Assistant seeing one Hue bulb twice: once through the Hue
    /// integration and once through Control4, as happened in a real office.
    fn two_routes(control4_name: &str, brightness: i64) -> Discovery {
        let light = |id: &str, dev: &str, name: &str, via: &[&str]| DiscoveredEntity {
            external_id: id.into(),
            name: name.into(),
            domain: "light".into(),
            device: Some(DiscoveredDevice { external_id: dev.into(), name: name.into(), area: Some("office".into()) }),
            area: None,
            actions: vec!["turn_on".into()],
            via: via.iter().map(|s| s.to_string()).collect(),
            hidden: false,
            controls: None,
            state: Some(EntityState {
                value: "on".into(),
                attributes: serde_json::json!({ "brightness": brightness, "color_temp_kelvin": 3205 })
                    .as_object()
                    .cloned()
                    .unwrap(),
                changed: None,
            }),
        };
        let mut d = discovery("unused", &[]);
        d.entities = vec![
            light("light.office_color_lamp", "hue_dev", "Color lamp", &["hue", "Signify"]),
            light("light.office_office", "c4_dev", control4_name, &["control4", "Philips"]),
        ];
        d
    }

    #[test]
    fn duplicates_are_found_merged_and_stay_merged() {
        use crate::edit::{find_duplicates, merge_devices};
        let mut c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        apply_discovery(&mut c, "ha_main", &two_routes("Office", 207), 1).unwrap();
        let home = load_home(&c, false).unwrap();
        let id = |n: &str| home.devices.iter().find(|d| d.name == n).unwrap().id;
        let (lamp, office) = (id("Color lamp"), id("Office"));
        assert_eq!(home.devices[0].entities[0].via.len(), 2, "routes are stored");

        let dups = find_duplicates(&c).unwrap();
        assert_eq!(dups.len(), 1);
        assert_eq!((dups[0].a, dups[0].b, dups[0].reason.as_str()), (lamp.min(office), lamp.max(office), "same_state"));

        let merged = merge_devices(&mut c, lamp, office).unwrap();
        assert_eq!(merged.name, "Color lamp");
        assert_eq!(merged.aliases, ["Office"]);
        assert_eq!(merged.entities.len(), 2);
        assert_eq!(merged.entities[0].id, "light.office_color_lamp", "the kept device's route stays first");
        assert!(load_device(&c, office).unwrap().is_none());
        assert!(find_duplicates(&c).unwrap().is_empty());

        // A later sync neither splits it again nor lets Control4 rename it.
        apply_discovery(&mut c, "ha_main", &two_routes("Office Lamp C4", 100), 2).unwrap();
        let home = load_home(&c, false).unwrap();
        assert_eq!(home.devices.len(), 1);
        assert_eq!(home.devices[0].name, "Color lamp");

        // Prefer the other route.
        let p = DevicePatch { preferred_entity: Some("light.office_office".into()), ..Default::default() };
        let d = patch_device(&mut c, lamp, &p).unwrap();
        assert_eq!(d.entities[0].id, "light.office_office");
        let bad = DevicePatch { preferred_entity: Some("light.nope".into()), ..Default::default() };
        assert_eq!(patch_device(&mut c, lamp, &bad).unwrap_err().code(), "unknown_entity");
        assert_eq!(merge_devices(&mut c, lamp, lamp).unwrap_err().code(), "same_device");
    }

    #[test]
    fn merging_incompatible_device_kinds_is_rejected() {
        use crate::edit::merge_devices;
        let mut c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        let mut d = two_routes("Office", 207);
        let template = d.entities[0].clone();
        let mk = |id: &str, domain: &str| {
            let mut e = template.clone();
            e.external_id = id.into();
            e.domain = domain.into();
            e.name = id.into();
            e.device = None;
            e.area = None;
            e
        };
        d.entities.push(mk("automation.arriving_home", "automation"));
        d.entities.push(mk("cover.blinds", "cover"));
        d.entities.push(mk("fan.loft", "fan"));
        apply_discovery(&mut c, "ha_main", &d, 1).unwrap();
        let home = load_home(&c, false).unwrap();
        let id = |n: &str| home.devices.iter().find(|d| d.entities[0].id == n).unwrap().id;
        let (lamp, auto, cover, fan) = (
            id("light.office_color_lamp"),
            id("automation.arriving_home"),
            id("cover.blinds"),
            id("fan.loft"),
        );
        assert_eq!(merge_devices(&mut c, auto, lamp).unwrap_err().code(), "incompatible_devices");
        assert_eq!(merge_devices(&mut c, lamp, auto).unwrap_err().code(), "incompatible_devices");
        assert_eq!(merge_devices(&mut c, fan, cover).unwrap_err().code(), "incompatible_devices");
    }

    #[test]
    fn a_fan_and_its_light_are_suggested_and_combine_into_a_fan() {
        use crate::edit::{find_duplicates, merge_devices};
        let mut c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        let mut d = two_routes("Office", 207);
        d.entities[0].name = "Loft Fan Light".into();
        d.entities[0].device.as_mut().unwrap().name = "Loft Fan Light".into();
        d.entities[1].external_id = "fan.loft".into();
        d.entities[1].domain = "fan".into();
        d.entities[1].name = "Loft Fan".into();
        d.entities[1].device.as_mut().unwrap().name = "Loft Fan".into();
        apply_discovery(&mut c, "ha_main", &d, 1).unwrap();
        let home = load_home(&c, false).unwrap();
        let id = |n: &str| home.devices.iter().find(|d| d.name == n).unwrap().id;
        let (light, fan) = (id("Loft Fan Light"), id("Loft Fan"));
        let dups = find_duplicates(&c).unwrap();
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].reason, "parts");
        // Keep the light's record: the combined device is still a fan.
        let merged = merge_devices(&mut c, light, fan).unwrap();
        assert_eq!(merged.kind, "fan");
        assert_eq!(merged.entities.len(), 2);
    }

    #[test]
    fn numbered_sockets_from_one_integration_are_not_duplicates() {
        use crate::edit::find_duplicates;
        let mut c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        // Three sockets from one integration, all on at the same brightness.
        let mut d = two_routes("Office", 207);
        let template = d.entities[0].clone();
        d.entities = (1..=3)
            .map(|n| {
                let mut e = template.clone();
                e.external_id = format!("light.smartlight{n}");
                e.name = format!("SmartLight{n}Socket");
                e.via = vec!["tuya".into()];
                let dev = e.device.as_mut().unwrap();
                dev.external_id = format!("tuya_{n}");
                dev.name = e.name.clone();
                e
            })
            .collect();
        apply_discovery(&mut c, "ha_main", &d, 1).unwrap();
        assert!(find_duplicates(&c).unwrap().is_empty(), "similar names and equal levels are not enough");

        // The same characters in the same order (case aside) still match.
        d.entities[1].name = "smartlight1socket".into();
        d.entities[1].device.as_mut().unwrap().name = "smartlight1socket".into();
        apply_discovery(&mut c, "ha_main", &d, 2).unwrap();
        let dups = find_duplicates(&c).unwrap();
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].reason, "same_name");
    }

    #[test]
    fn a_lamp_and_a_plug_at_the_same_brightness_are_not_duplicates() {
        use crate::edit::find_duplicates;
        let mut c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        let mut d = two_routes("Smart plug", 255);
        d.entities[1].via = vec!["tuya".into()];
        d.entities[1].state.as_mut().unwrap().attributes.remove("color_temp_kelvin");
        apply_discovery(&mut c, "ha_main", &d, 1).unwrap();
        assert!(find_duplicates(&c).unwrap().is_empty());
    }

    #[test]
    fn dismissed_duplicates_stay_dismissed_until_forgotten() {
        use crate::edit::{dismiss_duplicate, find_duplicates, forget_dismissed};
        let mut c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        apply_discovery(&mut c, "ha_main", &two_routes("Office", 207), 1).unwrap();
        let d = find_duplicates(&c).unwrap().remove(0);
        dismiss_duplicate(&c, d.b, d.a).unwrap();
        assert!(find_duplicates(&c).unwrap().is_empty());
        apply_discovery(&mut c, "ha_main", &two_routes("Office", 100), 2).unwrap();
        assert!(find_duplicates(&c).unwrap().is_empty(), "a sync doesn't ask again");
        forget_dismissed(&c).unwrap();
        assert_eq!(find_duplicates(&c).unwrap(), [d]);
    }

    #[test]
    fn rename_survives_sync_and_null_goes_back_to_the_source_name() {
        let (mut c, dev, _) = setup();
        let p = DevicePatch { name: Some(Some("  hue   lamp ".into())), aliases: Some(vec!["Lamp".into(), "lamp".into(), " ".into()]), ..Default::default() };
        let d = patch_device(&mut c, dev, &p).unwrap();
        assert_eq!(d.name, "hue lamp");
        assert_eq!(d.aliases, ["Lamp"]);

        apply_discovery(&mut c, "ha_main", &discovery("Hue lamp v2", &[]), 2).unwrap();
        assert_eq!(load_device(&c, dev).unwrap().unwrap().name, "hue lamp");

        let d = patch_device(&mut c, dev, &DevicePatch { name: Some(None), ..Default::default() }).unwrap();
        assert_eq!(d.name, "Hue lamp v2", "back to the latest source name");
        apply_discovery(&mut c, "ha_main", &discovery("Hue lamp v3", &[]), 3).unwrap();
        assert_eq!(load_device(&c, dev).unwrap().unwrap().name, "Hue lamp v3", "sync names it again");
    }

    #[test]
    fn room_moves_hiding_and_bad_input() {
        let (mut c, dev, room) = setup();
        let d = patch_device(&mut c, dev, &DevicePatch { room_id: Some(None), hidden: Some(true), ..Default::default() }).unwrap();
        assert_eq!((d.room_id, d.hidden), (None, true));
        assert!(load_home(&c, false).unwrap().devices.is_empty());
        assert_eq!(load_home(&c, true).unwrap().devices.len(), 1);
        apply_discovery(&mut c, "ha_main", &discovery("Hue", &[]), 2).unwrap();
        assert_eq!(load_device(&c, dev).unwrap().unwrap().room_id, None, "a room set by a person sticks");

        let d = patch_device(&mut c, dev, &DevicePatch { room_id: Some(Some(room)), ..Default::default() }).unwrap();
        assert_eq!(d.room_id, Some(room));
        let bad = |p: DevicePatch, c: &mut Connection| patch_device(c, dev, &p).unwrap_err().code();
        assert_eq!(bad(DevicePatch { room_id: Some(Some(999)), ..Default::default() }, &mut c), "unknown_room");
        assert_eq!(bad(DevicePatch { name: Some(Some("   ".into())), ..Default::default() }, &mut c), "empty_name");
        assert!(matches!(patch_device(&mut c, 999, &DevicePatch::default()), Err(EditError::NotFound)));
    }

    #[test]
    fn room_fields_follow_the_source_until_set() {
        let (mut c, _, room) = setup();
        apply_discovery(&mut c, "ha_main", &discovery("Hue", &["study"]), 2).unwrap();
        assert_eq!(load_home(&c, false).unwrap().rooms[0].aliases, ["study"]);

        assert_eq!(load_home(&c, false).unwrap().rooms[0].floor.as_deref(), Some("Main"));
        let p = RoomPatch { name: Some(Some("Den".into())), aliases: Some(vec!["work room".into()]), floor_id: Some(None), ..Default::default() };
        let r = patch_room(&mut c, room, &p).unwrap();
        assert_eq!((r.name.as_str(), r.floor.as_deref()), ("Den", None));
        apply_discovery(&mut c, "ha_main", &discovery("Hue", &["study", "office"]), 3).unwrap();
        let r = &load_home(&c, false).unwrap().rooms[0];
        assert_eq!((r.name.as_str(), r.floor.as_deref(), r.aliases.clone()), ("Den", None, vec!["work room".to_string()]));

        let r = patch_room(&mut c, room, &RoomPatch { name: Some(None), ..Default::default() }).unwrap();
        assert_eq!(r.name, "Office");
    }

    #[test]
    fn a_renamed_room_keeps_its_old_name_as_an_alias() {
        let (mut c, _, room) = setup();
        let rename = |n: &str| RoomPatch { name: Some(Some(n.into())), ..Default::default() };
        assert_eq!(patch_room(&mut c, room, &rename("Den")).unwrap().aliases, ["Office"]);
        // A sync doesn't drop it, and renaming back leaves no alias of itself.
        apply_discovery(&mut c, "ha_main", &discovery("Hue", &[]), 3).unwrap();
        assert_eq!(load_home(&c, false).unwrap().rooms[0].aliases, ["Office"]);
        assert_eq!(patch_room(&mut c, room, &rename("Office")).unwrap().aliases, ["Den"]);
    }

    #[test]
    fn floors_sync_sort_and_keep_what_people_set() {
        let (mut c, _, room) = setup();
        let home = load_home(&c, false).unwrap();
        assert_eq!(home.houses.len(), 1);
        assert_eq!(home.floors.len(), 1);
        let main = home.floors[0].clone();
        assert_eq!((main.name.as_str(), main.level, main.house_id), ("Main", Some(0), 1));
        assert_eq!(home.rooms[0].floor_id, Some(main.id));

        // A floor a person adds, and a room moved onto it, survive sync.
        let up = add_floor(&c, &FloorPatch { name: Some(Some("Upstairs".into())), level: Some(Some(1)), ..Default::default() }).unwrap();
        let r = patch_room(&mut c, room, &RoomPatch { floor_id: Some(Some(up.id)), ..Default::default() }).unwrap();
        assert_eq!(r.floor.as_deref(), Some("Upstairs"));
        apply_discovery(&mut c, "ha_main", &discovery("Hue", &[]), 2).unwrap();
        let home = load_home(&c, false).unwrap();
        assert_eq!(home.rooms[0].floor_id, Some(up.id));
        assert_eq!(home.floors.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Main", "Upstairs"], "by level");

        // A level set here wins over the source.
        patch_floor(&mut c, main.id, &FloorPatch { level: Some(Some(5)), ..Default::default() }).unwrap();
        apply_discovery(&mut c, "ha_main", &discovery("Hue", &[]), 3).unwrap();
        assert_eq!(load_home(&c, false).unwrap().floors[1].level, Some(5));

        // A height is Arbitrator's own: kept through sync, checked, clearable.
        patch_floor(&mut c, main.id, &FloorPatch { height_m: Some(Some(2.437)), ..Default::default() }).unwrap();
        apply_discovery(&mut c, "ha_main", &discovery("Hue", &[]), 4).unwrap();
        assert_eq!(load_floor(&c, main.id).unwrap().unwrap().height_m, Some(2.44));
        let bad = patch_floor(&mut c, main.id, &FloorPatch { height_m: Some(Some(0.2)), ..Default::default() });
        assert_eq!(bad.unwrap_err().code(), "bad_height");
        patch_floor(&mut c, main.id, &FloorPatch { height_m: Some(None), ..Default::default() }).unwrap();
        assert_eq!(load_floor(&c, main.id).unwrap().unwrap().height_m, None);

        let bad = patch_room(&mut c, room, &RoomPatch { floor_id: Some(Some(999)), ..Default::default() });
        assert_eq!(bad.unwrap_err().code(), "unknown_floor");
    }

    #[test]
    fn old_floor_names_become_floors_linked_by_name() {
        let mut c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        // As if migration 0003 turned a room's old floor text into a floor.
        c.execute("INSERT INTO floors (house_id, name, source_name) VALUES (1, 'main', 'main')", []).unwrap();
        apply_discovery(&mut c, "ha_main", &discovery("Hue", &[]), 1).unwrap();
        let home = load_home(&c, false).unwrap();
        assert_eq!(home.floors.len(), 1, "adopted, not duplicated");
        assert_eq!(home.floors[0].name, "Main");
    }

    /// Home Assistant with the same room twice: "Family Room" on the main
    /// floor and "Living Room" on none, each with a light.
    fn two_rooms() -> Discovery {
        let light = |id: &str, dev: &str, area: &str| DiscoveredEntity {
            external_id: id.into(),
            name: id.into(),
            domain: "light".into(),
            device: Some(DiscoveredDevice { external_id: dev.into(), name: id.into(), area: Some(area.into()) }),
            area: None,
            actions: vec![],
            via: vec![],
            hidden: false,
            controls: None,
            state: None,
        };
        Discovery {
            floors: vec![DiscoveredFloor { external_id: "main".into(), name: "Main".into(), level: Some(0) }],
            areas: vec![
                DiscoveredArea { external_id: "family_room".into(), name: "Family Room".into(), floor: None, aliases: vec![] },
                DiscoveredArea {
                    external_id: "living_room".into(),
                    name: "Living Room".into(),
                    floor: Some("main".into()),
                    aliases: vec!["lounge".into()],
                },
            ],
            entities: vec![light("light.fan", "d1", "family_room"), light("light.lamp", "d2", "living_room")],
        }
    }

    #[test]
    fn lights_at_sunset_are_on_until_switched_off_and_stay_off_in_a_merge() {
        let mut c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        apply_discovery(&mut c, "ha_main", &two_rooms(), 1).unwrap();
        let home = load_home(&c, false).unwrap();
        let id = |n: &str| home.rooms.iter().find(|r| r.name == n).unwrap().id;
        let (family, living) = (id("Family Room"), id("Living Room"));
        let off = |c: &Connection| crate::home::no_lights_at_sunset(c).unwrap().into_iter().collect::<Vec<_>>();
        let set = |on| RoomPatch { lights_at_sunset: Some(on), ..Default::default() };
        assert!(off(&c).is_empty());
        patch_room(&mut c, living, &set(false)).unwrap();
        assert_eq!(off(&c), [living]);
        patch_room(&mut c, living, &set(true)).unwrap();
        assert!(off(&c).is_empty());

        patch_room(&mut c, living, &set(false)).unwrap();
        apply_discovery(&mut c, "ha_main", &two_rooms(), 2).unwrap();
        assert_eq!(off(&c), [living], "a sync leaves it alone");
        merge_rooms(&mut c, family, living, 3).unwrap();
        assert_eq!(off(&c), [family]);
    }

    #[test]
    fn the_tv_welcome_is_off_until_switched_on_and_stays_on_in_a_merge() {
        let mut c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        apply_discovery(&mut c, "ha_main", &two_rooms(), 1).unwrap();
        let home = load_home(&c, false).unwrap();
        let id = |n: &str| home.rooms.iter().find(|r| r.name == n).unwrap().id;
        let (family, living) = (id("Family Room"), id("Living Room"));
        let on = |c: &Connection| crate::home::tv_welcome(c).unwrap().into_iter().collect::<Vec<_>>();
        assert!(on(&c).is_empty());
        patch_room(&mut c, living, &RoomPatch { tv_welcome: Some(true), ..Default::default() }).unwrap();
        apply_discovery(&mut c, "ha_main", &two_rooms(), 2).unwrap();
        assert_eq!(on(&c), [living], "a sync leaves it alone");
        merge_rooms(&mut c, family, living, 3).unwrap();
        assert_eq!(on(&c), [family]);
    }

    #[test]
    fn merged_rooms_stay_merged_through_sync() {
        let mut c = open_in_memory().unwrap();
        ensure_source(&c, "ha_main", "home_assistant").unwrap();
        apply_discovery(&mut c, "ha_main", &two_rooms(), 1).unwrap();
        let home = load_home(&c, false).unwrap();
        let id = |n: &str| home.rooms.iter().find(|r| r.name == n).unwrap().id;
        let (family, living) = (id("Family Room"), id("Living Room"));
        let main = home.floors[0].id;

        assert!(matches!(merge_rooms(&mut c, family, family, 2), Err(EditError::SameRoom)));
        assert!(matches!(merge_rooms(&mut c, family, 999, 2), Err(EditError::UnknownRoom)));
        assert!(matches!(merge_rooms(&mut c, 999, living, 2), Err(EditError::NotFound)));

        let r = merge_rooms(&mut c, family, living, 2).unwrap();
        assert_eq!(r.aliases, ["Living Room", "lounge"], "old names become aliases");
        assert_eq!(r.floor_id, Some(main), "a room with no floor takes the merged room's");
        let check = |c: &Connection| {
            let home = load_home(c, false).unwrap();
            assert_eq!(home.rooms.len(), 1);
            assert_eq!(home.rooms[0].aliases, ["Living Room", "lounge"]);
            assert!(home.devices.iter().all(|d| d.room_id == Some(family)), "{:?}", home.devices);
        };
        check(&c);

        // Home Assistant still has the old area (write-back off or failed):
        // its devices keep landing in the merged room, which isn't remade.
        let r = apply_discovery(&mut c, "ha_main", &two_rooms(), 3).unwrap();
        assert_eq!(r.rooms_added, 0);
        check(&c);

        // A third room merged in after: earlier merges follow along.
        c.execute("INSERT INTO rooms (name, source_name, house_id) VALUES ('Den', 'Den', 1)", []).unwrap();
        let den = c.last_insert_rowid();
        let r = merge_rooms(&mut c, den, family, 4).unwrap();
        assert_eq!(r.aliases, ["Living Room", "lounge", "Family Room"]);
        apply_discovery(&mut c, "ha_main", &two_rooms(), 5).unwrap();
        let home = load_home(&c, false).unwrap();
        assert_eq!(home.rooms.len(), 1);
        assert!(home.devices.iter().all(|d| d.room_id == Some(den)));
    }
}
