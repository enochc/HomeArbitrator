//! `GET /v1/presence`: who is in which room.
//!
//! The BLE room scanners report to MeatHandler, which still owns room presence
//! (it moves here in a later step of the design doc). Until then this route
//! asks MeatHandler once per request and reshapes the answer, so the app needs
//! only its Arbitrator token. Nothing polls: the app asks when it loads or the
//! person presses Refresh.

use std::{sync::Arc, time::Duration};

use arbitrator_api::{codes, PersonPresence, Presence, ScannerReading};
use axum::{extract::State, http::StatusCode, response::IntoResponse, response::Response, Json};
use serde_json::Value;

use crate::{error, App};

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
        return Presence { people };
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
    Presence { people }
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
        ]});
        let p = parse(&v);
        assert_eq!(p.people.len(), 2);
        assert_eq!(p.people[0].name.as_deref(), Some("Enoch"));
        assert_eq!(p.people[0].scanners[1].room, "Loft");
        assert!(!p.people[0].scanners[1].fresh);
        assert_eq!(p.people[1].name, None);
        assert_eq!(p.people[1].room, None);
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
