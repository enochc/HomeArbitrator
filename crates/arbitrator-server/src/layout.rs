//! Layout edits made in Arbitrator (rooms, floors, which room a device is
//! in) go back to the source they came from, so both show the same house.
//!
//! This module only knows Arbitrator's side: which source a room, floor or
//! device belongs to and that source's ids for it. It hands each change to
//! the connector's [`LayoutSync`](arbitrator_connectors::LayoutSync) as a
//! generic [`LayoutChange`]; what that means in the source (Home Assistant's
//! area, floor, device and entity registries) is the connector's business.
//! Sources without layout sync, or with it turned off, are skipped.
//!
//! Best effort: the edit is saved here either way, and a failure is only
//! logged. A room or floor made in Arbitrator is created in a source the
//! first time something from that source is put in it.

use std::{collections::BTreeMap, sync::Arc};

use arbitrator_api::{DevicePatch, FloorPatch, RoomPatch};
use arbitrator_connectors::{Connector, ConnectorError};
use arbitrator_core::{edit::RoomOrigin, LayoutChange, MovedEntity};
use rusqlite::{params, Connection, OptionalExtension};

use crate::App;

/// The source a room came from and its id there, plus the room's floor.
fn room_link(c: &Connection, room: i64) -> rusqlite::Result<Option<(String, String, Option<i64>)>> {
    c.query_row(
        "SELECT source_id, external_id, floor_id FROM rooms WHERE id = ?1 AND source_id IS NOT NULL AND external_id IS NOT NULL",
        [room],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
}

struct FloorLink {
    source: Option<String>,
    external: Option<String>,
    name: String,
    level: Option<i64>,
}

fn floor_link(c: &Connection, floor: i64) -> rusqlite::Result<Option<FloorLink>> {
    c.query_row("SELECT source_id, external_id, name, level FROM floors WHERE id = ?1", [floor], |r| {
        Ok(FloorLink { source: r.get(0)?, external: r.get(1)?, name: r.get(2)?, level: r.get(3)? })
    })
    .optional()
}

/// A device's room and its present entities, grouped by source.
type DeviceLinks = (Option<i64>, BTreeMap<String, Vec<MovedEntity>>);

fn device_links(c: &Connection, device: i64) -> rusqlite::Result<Option<DeviceLinks>> {
    let Some(room) = c.query_row("SELECT room_id FROM devices WHERE id = ?1", [device], |r| r.get(0)).optional()?
    else {
        return Ok(None);
    };
    // A source grouping is whole when no other Arbitrator device has a
    // present entity in it.
    let mut stmt = c.prepare(
        "SELECT e.source_id, e.external_id, e.external_device,
                NOT EXISTS (SELECT 1 FROM entities o
                            WHERE o.source_id = e.source_id AND o.external_device = e.external_device
                              AND o.device_id <> e.device_id AND o.present = 1)
         FROM entities e WHERE e.device_id = ?1 AND e.present = 1 ORDER BY e.source_id, e.external_id",
    )?;
    let mut by_source: BTreeMap<String, Vec<MovedEntity>> = BTreeMap::new();
    for row in stmt.query_map([device], |r| {
        let group: Option<String> = r.get(2)?;
        let whole: bool = r.get(3)?;
        Ok((
            r.get::<_, String>(0)?,
            MovedEntity { external_id: r.get(1)?, whole_group: whole && group.is_some(), group },
        ))
    })? {
        let (source, e) = row?;
        by_source.entry(source).or_default().push(e);
    }
    Ok(Some((room, by_source)))
}

/// The connector for `source`, when it takes layout changes.
fn syncing<'a>(app: &'a App, source: &str) -> Option<&'a Arc<dyn Connector>> {
    app.connectors.iter().find(|c| c.id() == source && c.layout().is_some())
}

/// Hands one change to the connector. `Some` with the created id (if any)
/// when it went through, `None` when it was skipped or failed.
async fn send(c: &Arc<dyn Connector>, change: LayoutChange) -> Option<Option<String>> {
    let sync = c.layout()?;
    match sync.apply_layout(&change).await {
        Ok(id) => {
            tracing::info!(source = c.id(), ?change, "layout written back");
            Some(id)
        }
        Err(ConnectorError::Unsupported) => None,
        Err(e) => {
            tracing::warn!(source = c.id(), ?change, "layout write-back failed: {e}");
            None
        }
    }
}

/// After `PATCH /v1/rooms/{id}`: rename the room and move it to the floor.
pub async fn room_changed(app: &Arc<App>, room: i64, p: &RoomPatch) {
    let Ok(Some((source, ext, floor))) = app.db(move |c| room_link(c, room)).await else {
        return;
    };
    let Some(conn) = syncing(app, &source) else {
        return;
    };
    if let Some(Some(name)) = &p.name {
        send(conn, LayoutChange::RenameRoom { room: ext.clone(), name: name.trim().to_string() }).await;
    }
    if p.floor_id.is_some() {
        put_on_floor(app, conn, &source, ext, floor).await;
    }
}

/// Put the source's room `ext` on Arbitrator floor `floor`, creating the
/// floor there when it was made in Arbitrator. Leaves the room alone when
/// the floor belongs to another source or couldn't be made.
async fn put_on_floor(app: &Arc<App>, conn: &Arc<dyn Connector>, source: &str, ext: String, floor: Option<i64>) {
    let target = match floor {
        None => None,
        Some(f) => match source_floor(app, conn, source, f).await {
            Some(id) => Some(id),
            None => return,
        },
    };
    send(conn, LayoutChange::RoomFloor { room: ext, floor: target }).await;
}

/// After `POST /v1/rooms/{id}/merge`: fold the old room into the kept one
/// when both came from the same source, and put the kept room on the floor
/// it inherited. A room from elsewhere (or made here) has nothing to merge
/// there; sync still maps the old room to the kept one.
pub async fn rooms_merged(app: &Arc<App>, into: i64, kept: &RoomOrigin, old: &RoomOrigin, names: Vec<String>) {
    let (Some(source), Some(from), Some(into_ext)) = (&old.source, &old.external, &kept.external) else {
        return;
    };
    if kept.source.as_ref() != Some(source) {
        return;
    }
    let Some(conn) = syncing(app, source) else {
        return;
    };
    send(conn, LayoutChange::MergeRooms { from: from.clone(), into: into_ext.clone(), names }).await;
    if kept.floor_id.is_none() && old.floor_id.is_some() {
        let p = RoomPatch { floor_id: Some(old.floor_id), ..Default::default() };
        room_changed(app, into, &p).await;
    }
}

/// After `PATCH /v1/floors/{id}`: rename the floor or change its level there.
pub async fn floor_changed(app: &Arc<App>, floor: i64, p: &FloorPatch) {
    let name = p.name.clone().flatten().map(|n| n.trim().to_string());
    let level = p.level.flatten();
    if name.is_none() && level.is_none() {
        return;
    }
    let Ok(Some(f)) = app.db(move |c| floor_link(c, floor)).await else {
        return;
    };
    let (Some(source), Some(external)) = (f.source, f.external) else {
        return;
    };
    let Some(conn) = syncing(app, &source) else {
        return;
    };
    send(conn, LayoutChange::UpdateFloor { floor: external, name, level }).await;
}

/// After `PATCH /v1/devices/{id}` with a `room_id`: tell each source the
/// device has entities in where it lives now. A source only hears about it
/// when the room is its own, or was made in Arbitrator (then it is created
/// there first). A room from another source means nothing to it.
pub async fn device_moved(app: &Arc<App>, device: i64, p: &DevicePatch) {
    if p.room_id.is_none() {
        return;
    }
    let Ok(Some((room, by_source))) = app.db(move |c| device_links(c, device)).await else {
        return;
    };
    for (source, entities) in by_source {
        let Some(conn) = syncing(app, &source) else {
            continue;
        };
        let target = match room {
            None => None,
            Some(r) => match source_room(app, conn, &source, r).await {
                Some(id) => Some(id),
                None => continue,
            },
        };
        send(conn, LayoutChange::MoveDevice { entities, room: target }).await;
    }
}

/// The source's id for Arbitrator room `room`, creating it there (on its
/// floor) when it was made in Arbitrator. `None` when it belongs to another
/// source or couldn't be created.
async fn source_room(app: &Arc<App>, conn: &Arc<dyn Connector>, source: &str, room: i64) -> Option<String> {
    let r = app.db(move |c| arbitrator_core::edit::room_origin(c, room)).await.ok()??;
    match (r.source.as_deref(), r.external) {
        (Some(s), Some(ext)) if s == source => Some(ext),
        (None, _) => {
            let created = send(conn, LayoutChange::CreateRoom { name: r.name.clone() }).await??;
            let (src, ext, name) = (source.to_string(), created.clone(), r.name);
            let linked = app
                .db(move |c| {
                    c.execute(
                        "UPDATE rooms SET source_id = ?2, external_id = ?3, source_name = ?4 WHERE id = ?1",
                        params![room, src, ext, name],
                    )
                })
                .await;
            if let Err(e) = linked {
                tracing::warn!(room, "could not link the new room: {e:#}");
            }
            if r.floor_id.is_some() {
                put_on_floor(app, conn, source, created.clone(), r.floor_id).await;
            }
            Some(created)
        }
        _ => None,
    }
}

/// The source's id for Arbitrator floor `floor`, creating it there when it
/// was made in Arbitrator. `None` when it belongs to another source or
/// couldn't be created.
async fn source_floor(app: &Arc<App>, conn: &Arc<dyn Connector>, source: &str, floor: i64) -> Option<String> {
    let f = app.db(move |c| floor_link(c, floor)).await.ok()??;
    match (f.source.as_deref(), f.external) {
        (Some(s), Some(ext)) if s == source => Some(ext),
        (None, _) => {
            let created = send(conn, LayoutChange::CreateFloor { name: f.name.clone(), level: f.level }).await??;
            let (src, ext, name) = (source.to_string(), created.clone(), f.name);
            let linked = app
                .db(move |c| {
                    c.execute(
                        "UPDATE floors SET source_id = ?2, external_id = ?3, source_name = ?4 WHERE id = ?1",
                        params![floor, src, ext, name],
                    )
                })
                .await;
            if let Err(e) = linked {
                tracing::warn!(floor, "could not link the new floor: {e:#}");
            }
            Some(created)
        }
        _ => None,
    }
}
