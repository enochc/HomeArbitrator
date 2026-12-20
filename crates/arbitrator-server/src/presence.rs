//! `GET /v1/presence`: who is in which room.
//!
//! The BLE room scanners report to MeatHandler, which still owns room presence
//! (it moves here in a later step of the design doc). Until then this route
//! asks MeatHandler once per request and reshapes the answer, so the app needs
//! only its Arbitrator token. Nothing polls: the app asks when it loads or the
//! person presses Refresh.

use std::{sync::Arc, time::Duration};

use arbitrator_api::{codes, PersonPresence, Presence, PresenceForget, PresenceName, PresenceRoom, RoomChange, ScannerReading, ScannerStatus};
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::IntoResponse,
    response::Response,
    Json,
};
use serde::Deserialize;
use serde_json::Value;

use crate::{bad_body, error, App};

/// Where MeatHandler answers `GET /api/voice/presence`, and its voice token.
/// From `ARB_MEATHANDLER_URL` and `ARB_MEATHANDLER_TOKEN` (see config.rs).
#[derive(Debug, Clone)]
pub struct PresenceSource {
    pub url: String,
    pub token: String,
}

pub async fn get_presence(State(app): State<Arc<App>>) -> Response {
    let Some(src) = app.voice_config().presence.clone() else {
        return error(StatusCode::NOT_FOUND, codes::PRESENCE_OFF);
    };
    match tokio::task::spawn_blocking(move || fetch(&src)).await {
        Ok(Ok(p)) => Json(p).into_response(),
        Ok(Err(code)) => error(StatusCode::BAD_GATEWAY, code),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, codes::INTERNAL),
    }
}

/// `POST /v1/presence/room {beacon, room}`: put a person in a room by hand
/// (MeatHandler's `POST /api/voice/presence/here`). Answers `204`.
pub async fn post_room(State(app): State<Arc<App>>, body: Result<Json<PresenceRoom>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.beacon.trim().is_empty() || req.room.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    let Some(src) = app.voice_config().presence.clone() else {
        return error(StatusCode::NOT_FOUND, codes::PRESENCE_OFF);
    };
    match tokio::task::spawn_blocking(move || set_room(&src, &req)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(code)) => error(StatusCode::BAD_GATEWAY, code),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, codes::INTERNAL),
    }
}

/// `POST /v1/presence/forget {beacon}`: drop a stale phone from the list
/// (MeatHandler's `POST /api/voice/presence/forget`). Answers `204`.
pub async fn post_forget(State(app): State<Arc<App>>, body: Result<Json<PresenceForget>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.beacon.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    forward(app, "forget", serde_json::json!({ "beacon": req.beacon.trim() })).await
}

/// `POST /v1/presence/name {beacon, name}`: rename a phone by hand
/// (MeatHandler's `POST /api/voice/presence/name`). Answers `204`.
pub async fn post_name(State(app): State<Arc<App>>, body: Result<Json<PresenceName>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.beacon.trim().is_empty() || req.name.trim().chars().count() > 40 {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    forward(app, "name", serde_json::json!({ "beacon": req.beacon.trim(), "name": req.name.trim() })).await
}

// ---------- The phone's own reports ----------
//
// The app on the phone advertises a BLE beacon and watches its motion and
// stairs. These pass its reports on to MeatHandler, so the phone needs only
// its Arbitrator token. Each answers `204`.

#[derive(Debug, Deserialize)]
pub struct PhoneRegister {
    beacon: String,
    person: String,
}

#[derive(Debug, Deserialize)]
pub struct PhoneMotion {
    beacon: String,
    /// `None` when the phone can't tell (no permission or no sensor).
    #[serde(default)]
    moving: Option<bool>,
    /// Metres climbed (negative: down) since the last report, from the barometer.
    #[serde(default)]
    climb_m: Option<f64>,
}

#[derive(Debug, Deserialize)]
pub struct PhoneAway {
    beacon: String,
}

/// `POST /v1/presence/register {beacon, person}`: this phone's beacon is this person.
pub async fn post_register(State(app): State<Arc<App>>, body: Result<Json<PhoneRegister>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let (beacon, person) = (req.beacon.trim(), req.person.trim());
    if beacon.is_empty() || person.is_empty() || person.len() > 60 {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    forward(app, "register", serde_json::json!({ "beacon": beacon, "person": person })).await
}

/// `POST /v1/presence/motion {beacon, moving, climb_m}`: the phone started or
/// stopped moving, or climbed stairs.
pub async fn post_motion(State(app): State<Arc<App>>, body: Result<Json<PhoneMotion>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.beacon.trim().is_empty() || req.climb_m.is_some_and(|c| !c.is_finite() || c.abs() > 100.0) {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    let mut body = serde_json::json!({ "beacon": req.beacon.trim(), "moving": req.moving });
    if let Some(c) = req.climb_m {
        body["climb_m"] = c.into();
    }
    forward(app, "motion", body).await
}

/// `POST /v1/presence/away {beacon}`: the phone left home Wi-Fi.
pub async fn post_away(State(app): State<Arc<App>>, body: Result<Json<PhoneAway>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.beacon.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    forward(app, "away", serde_json::json!({ "beacon": req.beacon.trim() })).await
}

async fn forward(app: Arc<App>, what: &'static str, body: Value) -> Response {
    let Some(src) = app.voice_config().presence.clone() else {
        return error(StatusCode::NOT_FOUND, codes::PRESENCE_OFF);
    };
    match tokio::task::spawn_blocking(move || send(&src, what, &body)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(code)) => error(StatusCode::BAD_GATEWAY, code),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, codes::INTERNAL),
    }
}

fn set_room(src: &PresenceSource, req: &PresenceRoom) -> Result<(), &'static str> {
    send(src, "here", &serde_json::json!({ "beacon": req.beacon.trim(), "room": req.room.trim() }))
}

/// `POST /api/voice/presence/{what}` on MeatHandler.
fn send(src: &PresenceSource, what: &str, body: &Value) -> Result<(), &'static str> {
    let url = format!("{}/api/voice/presence/{what}", src.url.trim_end_matches('/'));
    match ureq::post(&url)
        .timeout(Duration::from_secs(5))
        .set("Authorization", &format!("Bearer {}", src.token))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string())
    {
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(401, _)) => Err(codes::AUTH_FAILED),
        Err(ureq::Error::Status(s, _)) => {
            // 404: a MeatHandler from before this route.
            tracing::warn!(status = s, what, "presence: MeatHandler refused the report");
            Err(codes::SOURCE_ERROR)
        }
        Err(e) => {
            tracing::warn!("presence: MeatHandler unreachable: {e}");
            Err(codes::SOURCE_UNREACHABLE)
        }
    }
}

fn fetch(src: &PresenceSource) -> Result<Presence, &'static str> {
    let url = format!("{}/api/voice/presence?all=1", src.url.trim_end_matches('/'));
    let res = ureq::get(&url)
        .timeout(Duration::from_secs(5))
        .set("Authorization", &format!("Bearer {}", src.token))
        .call();
    let text = match res {
        Ok(r) => r.into_string().map_err(|_| codes::SOURCE_UNREACHABLE)?,
        Err(ureq::Error::Status(401, _)) => {
            tracing::warn!("presence: MeatHandler refused ARB_MEATHANDLER_TOKEN");
            return Err(codes::AUTH_FAILED);
        }
        Err(ureq::Error::Status(s, _)) => {
            tracing::warn!(status = s, "presence: MeatHandler answered with an error");
            return Err(codes::SOURCE_ERROR);
        }
        Err(e) => {
            tracing::warn!("presence: MeatHandler unreachable: {e}");
            return Err(codes::SOURCE_UNREACHABLE);
        }
    };
    let v: Value = serde_json::from_str(&text).map_err(|_| codes::SOURCE_ERROR)?;
    Ok(parse(&v))
}

/// MeatHandler's `?all=1` answer, `{"people": [...]}`. An older MeatHandler
/// ignores `all` and sends one phone's snapshot; its `occupants` map (name to
/// room) still says who is where, just without scanner readings.
pub fn parse(v: &Value) -> Presence {
    if let Some(list) = v.get("people").and_then(Value::as_array) {
        let people = list
            .iter()
            .map(|p| PersonPresence {
                beacon: str_of(p, "beacon").unwrap_or_default(),
                name: str_of(p, "person"),
                room: str_of(p, "room"),
                last_heard_s: p.get("last_heard_s").and_then(Value::as_u64),
                scanners: p
                    .get("scanners")
                    .and_then(Value::as_array)
                    .map(|s| {
                        s.iter()
                            .filter_map(|r| {
                                Some(ScannerReading {
                                    room: str_of(r, "room")?,
                                    rssi: r.get("rssi").and_then(Value::as_f64)?,
                                    age_s: r.get("age_s").and_then(Value::as_u64).unwrap_or(0),
                                    fresh: r.get("fresh").and_then(Value::as_bool).unwrap_or(false),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect();
        let list = |key: &str| v.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        let scanners = list("scanners")
            .iter()
            .filter_map(|s| {
                Some(ScannerStatus {
                    room: str_of(s, "room")?,
                    last_report_s: s.get("last_report_s").and_then(Value::as_u64).unwrap_or(0),
                    reports: s.get("reports").and_then(Value::as_u64).unwrap_or(0),
                    beacon: str_of(s, "beacon").unwrap_or_default(),
                    name: str_of(s, "person"),
                    rssi: s.get("rssi").and_then(Value::as_f64).unwrap_or(0.0),
                })
            })
            .collect();
        let changes = list("changes")
            .iter()
            .map(|c| RoomChange {
                ago_s: c.get("ago_s").and_then(Value::as_u64).unwrap_or(0),
                beacon: str_of(c, "beacon").unwrap_or_default(),
                name: str_of(c, "person"),
                from: str_of(c, "from"),
                to: str_of(c, "to"),
            })
            .collect();
        return Presence { people, scanners, changes };
    }
    let mut people: Vec<PersonPresence> = v
        .get("occupants")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .map(|(name, room)| PersonPresence {
                    name: Some(name.clone()),
                    room: room.as_str().map(str::to_string),
                    ..Default::default()
                })
                .collect()
        })
        .unwrap_or_default();
    people.sort_by(|a, b| a.name.cmp(&b.name));
    Presence { people, ..Default::default() }
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_every_phone_with_scanners() {
        let v = json!({ "people": [
            { "beacon": "1111-2222", "person": "Enoch", "room": "Office", "last_heard_s": 3,
              "scanners": [ { "room": "Office", "rssi": -54.0, "age_s": 3, "fresh": true },
                            { "room": "Loft", "rssi": -81.5, "age_s": 50, "fresh": false } ] },
            { "beacon": "3333-4444", "person": null, "room": null, "last_heard_s": null, "scanners": [] }
        ],
          "scanners": [ { "room": "Office", "last_report_s": 3, "reports": 120, "beacon": "1111-2222", "person": "Enoch", "rssi": -54.0 } ],
          "changes": [ { "ago_s": 60, "beacon": "1111-2222", "person": "Enoch", "from": "Family Room", "to": "Office" },
                       { "ago_s": 900, "beacon": "1111-2222", "person": "Enoch", "from": "Office", "to": null } ]
        });
        let p = parse(&v);
        assert_eq!(p.people.len(), 2);
        assert_eq!(p.people[0].name.as_deref(), Some("Enoch"));
        assert_eq!(p.people[0].scanners[1].room, "Loft");
        assert!(!p.people[0].scanners[1].fresh);
        assert_eq!(p.people[1].name, None);
        assert_eq!(p.people[1].room, None);
        assert_eq!(p.scanners[0].reports, 120);
        assert_eq!(p.scanners[0].name.as_deref(), Some("Enoch"));
        assert_eq!(p.changes[0].to.as_deref(), Some("Office"));
        assert_eq!(p.changes[1].to, None);
    }

    #[test]
    fn older_meathandler_still_says_who_is_where() {
        let v = json!({ "room": "Office", "beacon": "1111-2222", "occupants": { "Sarah": "Kitchen", "Enoch": "Office" } });
        let p = parse(&v);
        let names: Vec<_> = p.people.iter().map(|x| (x.name.clone().unwrap(), x.room.clone().unwrap())).collect();
        assert_eq!(names, vec![("Enoch".into(), "Office".into()), ("Sarah".into(), "Kitchen".into())]);
        assert!(p.people[0].scanners.is_empty());
    }
}
