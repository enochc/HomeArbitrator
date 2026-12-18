//! Room and floor edits made in Arbitrator go back to the source the room
//! came from (Home Assistant's area and floor registries), so both show the
//! same house. Best effort: the edit is saved here either way, and a failure
//! is only logged. A floor made in Arbitrator is created in the source the
//! first time a room from that source is put on it.

use std::sync::Arc;

use arbitrator_api::{FloorPatch, RoomPatch};
use arbitrator_connectors::{Connector, ConnectorError};
use arbitrator_core::{edit::RoomOrigin, LayoutChange};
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

fn connector<'a>(app: &'a App, source: &str) -> Option<&'a Arc<dyn Connector>> {
    app.connectors.iter().find(|c| c.id() == source)
}

async fn send(c: &Arc<dyn Connector>, change: LayoutChange) -> Option<Option<String>> {
    match c.change_layout(&change).await {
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

/// After `PATCH /v1/rooms/{id}`: rename the area and move it to the floor.
pub async fn room_changed(app: &Arc<App>, room: i64, p: &RoomPatch) {
    let Ok(Some((source, area, floor))) = app.db(move |c| room_link(c, room)).await else { return };
    let Some(conn) = connector(app, &source) else { return };
    if let Some(Some(name)) = &p.name {
        send(conn, LayoutChange::RenameArea { area: area.clone(), name: name.trim().to_string() }).await;
    }
    if p.floor_id.is_some() {
        let target = match floor {
            None => None,
            Some(f) => match source_floor(app, conn, &source, f).await {
                Some(id) => Some(id),
                // The floor couldn't be made there: leave the area alone.
                None => return,
            },
        };
        send(conn, LayoutChange::AreaFloor { area, floor: target }).await;
    }
}

/// After `POST /v1/rooms/{id}/merge`: fold the old area into the kept one
/// when both came from the same source, and put the kept area on the floor
/// it inherited. A room from elsewhere (or made here) has nothing to merge
/// there; sync still maps the old area to the kept room.
pub async fn rooms_merged(app: &Arc<App>, into: i64, kept: &RoomOrigin, old: &RoomOrigin, names: Vec<String>) {
    let (Some(source), Some(from), Some(into_area)) = (&old.source, &old.external, &kept.external) else { return };
    if kept.source.as_ref() != Some(source) {
        return;
    }
    let Some(conn) = connector(app, source) else { return };
    send(conn, LayoutChange::MergeArea { from: from.clone(), into: into_area.clone(), names }).await;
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
    let Ok(Some(f)) = app.db(move |c| floor_link(c, floor)).await else { return };
    let (Some(source), Some(external)) = (f.source, f.external) else { return };
    let Some(conn) = connector(app, &source) else { return };
    send(conn, LayoutChange::UpdateFloor { floor: external, name, level }).await;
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
