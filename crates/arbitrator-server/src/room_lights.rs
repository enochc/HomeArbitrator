//! A room's lights as one: the lights a person sees as "the light" of the
//! room, and switching them together.
//!
//! Which lights those are is the choice behind the "Lights follow people" rule
//! (automations/room_rules.rs), so the rule, voice and the app all mean the
//! same ones.

use std::sync::Arc;

use arbitrator_api::{codes, ActionRequest, Device, Entity, Home, RoomLight, RoomLightsReply};
use arbitrator_core::{home, Action};
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::Connection;

use crate::{action_error, automations::room_rules, bad_body, error, internal, settle, App, Asked};

/// [`home::load_home`], with each room's lights filled in.
pub fn load_home(conn: &Connection, include_hidden: bool) -> rusqlite::Result<Home> {
    let mut home = home::load_home(conn, include_hidden)?;
    let choices = home::lights_follow(conn)?;
    let mut lights: Vec<Vec<RoomLight>> = home.rooms.iter().map(|r| room_rules::room_lights(&home, &choices, r.id)).collect();
    for (room, lights) in home.rooms.iter_mut().zip(&mut lights) {
        room.lights = std::mem::take(lights);
    }
    Ok(home)
}

/// One of a room's lights, with its device.
type Light<'a> = (&'a Device, &'a Entity);

/// The lights to send the action to: for on and off those not already so,
/// because some remotes only toggle and a repeated "off" would turn one on. A
/// level goes to those that can dim and are on, or to all that can dim when
/// none of them is. `None` when no light can do it.
fn plan<'a>(app: &App, lights: &[Light<'a>], action: &str) -> Option<Vec<Light<'a>>> {
    let able: Vec<_> = lights.iter().copied().filter(|(_, e)| e.actions.iter().any(|a| a == action)).collect();
    if able.is_empty() {
        return None;
    }
    let on = |e: &Entity| e.state.as_ref().is_some_and(|s| s.value == "on");
    Some(match action.strip_prefix("turn_") {
        Some(value) => able.into_iter().filter(|(_, e)| !app.is_already(e, value)).collect(),
        None if able.iter().any(|(_, e)| on(e)) => able.into_iter().filter(|(_, e)| on(e)).collect(),
        None => able,
    })
}

/// `POST /v1/rooms/{id}/lights`: `turn_on`, `turn_off` or `set_brightness` for
/// the room's lights together. Answers with all of them once their saved
/// states show what was asked for, 2 s at most, and with those that failed.
/// An error only when every one did.
pub async fn post_room_lights(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    body: Result<Json<ActionRequest>, JsonRejection>,
) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    match req.action.as_str() {
        "turn_on" | "turn_off" => {}
        "set_brightness" if req.value.is_some_and(|v| (0.0..=100.0).contains(&v)) => {}
        "set_brightness" => return error(StatusCode::UNPROCESSABLE_ENTITY, codes::INVALID_REQUEST),
        _ => return error(StatusCode::UNPROCESSABLE_ENTITY, codes::UNSUPPORTED_ACTION),
    }
    let home = match app.db(|c| load_home(c, false)).await {
        Ok(h) => h,
        Err(e) => return internal(e),
    };
    let Some(room) = home.rooms.iter().find(|r| r.id == id) else {
        return error(StatusCode::NOT_FOUND, codes::NOT_FOUND);
    };
    let lights: Vec<Light> = room
        .lights
        .iter()
        .filter_map(|l| {
            let device = home.devices.iter().find(|d| d.id == l.device_id)?;
            Some((device, device.entities.iter().find(|e| e.id == l.entity_id)?))
        })
        .collect();
    if lights.is_empty() {
        return error(StatusCode::UNPROCESSABLE_ENTITY, codes::NO_LIGHTS);
    }
    let Some(sent) = plan(&app, &lights, &req.action) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, codes::UNSUPPORTED_ACTION);
    };

    let actions: Vec<(&str, Action)> = sent
        .iter()
        .map(|(_, e)| {
            let action = Action { external_id: e.id.clone(), action: req.action.clone(), value: req.value, ..Default::default() };
            (e.source.as_str(), action)
        })
        .collect();
    let answers = app.execute_all(&actions).await;
    let (mut failed, mut asked, mut why) = (Vec::new(), Vec::new(), None);
    for ((device, entity), answer) in sent.iter().zip(answers) {
        match answer {
            Ok(_) => asked.push(Asked::of(device.id, entity)),
            Err(e) => {
                tracing::warn!(room = id, entity = %entity.id, action = %req.action, "action failed: {e}");
                failed.push(device.id);
                why = Some(e);
            }
        }
    }
    if let Some(e) = why.filter(|_| asked.is_empty()) {
        return action_error(&e);
    }
    tracing::info!(room = id, lights = asked.len(), failed = failed.len(), action = %req.action, value = ?req.value, "room lights");
    match settle(&app, &req, asked, lights.iter().map(|(d, _)| d.id).collect()).await {
        Ok(devices) => Json(RoomLightsReply { devices, failed }).into_response(),
        Err(e) => internal(e),
    }
}
