//! Wire types for the Arbitrator HTTP API (`/v1`).
//!
//! The server and every client (the Slint app, scripts) compile against these,
//! so a change here is a change to the API. Add fields as `Option` or with
//! `#[serde(default)]` so older clients keep working.
//!
//! Errors are returned as an [`ApiError`] with a stable machine `code`. Clients
//! turn the code into translated text; the server never sends prose meant for
//! people.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `GET /v1/home`: everything the app needs for its first screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Home {
    pub rooms: Vec<Room>,
    /// Visible devices, sorted by room then name. Hidden devices and devices
    /// whose source no longer reports them are left out.
    pub devices: Vec<Device>,
    /// Unix seconds of the most recent successful sync of any source.
    pub synced_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Room {
    pub id: i64,
    pub name: String,
    pub floor: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub room_id: Option<i64>,
    /// What the device mostly is, from its entities: `light`, `climate`,
    /// `cover` and so on.
    pub kind: String,
    /// Hidden devices only appear with `GET /v1/home?include_hidden=true` or
    /// `GET /v1/devices/{id}`.
    #[serde(default)]
    pub hidden: bool,
    pub entities: Vec<Entity>,
}

/// One thing a source exposes, with its latest known state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entity {
    /// The source's own ID, e.g. `light.office_lamp` for Home Assistant.
    pub id: String,
    /// The connector instance it came from, e.g. `ha_main`.
    pub source: String,
    pub name: String,
    pub domain: String,
    /// Actions this entity accepts, e.g. `turn_on`, `set_brightness`.
    #[serde(default)]
    pub actions: Vec<String>,
    pub state: Option<State>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The source's state string: `on`, `off`, `21.5`, `heat`, `unavailable`.
    pub value: String,
    /// A small, source-filtered set of attributes (brightness, temperatures,
    /// position, volume and similar). Never the source's full attribute dump.
    #[serde(default)]
    pub attributes: Map<String, Value>,
    /// When the source says the value last changed, as the source wrote it.
    pub changed: Option<String>,
}

/// `PATCH /v1/devices/{id}`. Leave a field out to keep it. A name or room set
/// here wins over the source from then on.
///
/// - `name: null` goes back to the source's name and lets sync update it again.
/// - `room_id: null` takes the device out of any room.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DevicePatch {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub name: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub room_id: Option<Option<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
}

/// `PATCH /v1/rooms/{id}`. Leave a field out to keep it; `name: null` goes
/// back to the source's name.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoomPatch {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub name: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub floor: Option<Option<String>>,
}

/// `GET /v1/facts`, and the body of `PUT /v1/facts` (where `max_chars` is ignored).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Facts {
    /// One fact per entry, in order.
    pub facts: Vec<String>,
    /// Limit on all facts together, counted with a newline between each. They
    /// go into the model's prompt, so every character costs time on the EVK.
    #[serde(default)]
    pub max_chars: usize,
}

/// `POST /v1/refresh`: what each source's discovery changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RefreshReport {
    pub sources: Vec<SourceReport>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SourceReport {
    pub source: String,
    pub ok: bool,
    /// Machine code when `ok` is false, e.g. `source_unreachable`, `auth_failed`.
    pub error: Option<String>,
    pub rooms_added: u32,
    pub devices_added: u32,
    pub entities_added: u32,
    pub entities_removed: u32,
    pub states_changed: u32,
}

/// Body of every non-2xx response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiError {
    pub code: String,
}

/// Stable error codes. Clients translate these.
pub mod codes {
    pub const UNAUTHORIZED: &str = "unauthorized";
    pub const INTERNAL: &str = "internal";
    pub const REFRESH_BUSY: &str = "refresh_busy";
    pub const SOURCE_UNREACHABLE: &str = "source_unreachable";
    pub const AUTH_FAILED: &str = "auth_failed";
    pub const SOURCE_ERROR: &str = "source_error";
    pub const NOT_FOUND: &str = "not_found";
    pub const INVALID_REQUEST: &str = "invalid_request";
    pub const UNKNOWN_ROOM: &str = "unknown_room";
    pub const EMPTY_NAME: &str = "empty_name";
    pub const FACTS_TOO_LONG: &str = "facts_too_long";
}

/// Tells a missing field (`None`) apart from an explicit `null` (`Some(None)`).
mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<T: Serialize, S: Serializer>(v: &Option<Option<T>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(inner) => inner.serialize(s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(d).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_tells_missing_from_null() {
        let p: DevicePatch = serde_json::from_str(r#"{"room_id": null, "aliases": ["lamp"]}"#).unwrap();
        assert_eq!(p.room_id, Some(None));
        assert_eq!(p.name, None);
        assert_eq!(p.aliases, Some(vec!["lamp".to_string()]));
        let p: DevicePatch = serde_json::from_str(r#"{"name": "Reading lamp", "room_id": 3}"#).unwrap();
        assert_eq!(p.name, Some(Some("Reading lamp".to_string())));
        assert_eq!(p.room_id, Some(Some(3)));
        let back = serde_json::to_value(&DevicePatch { name: Some(None), ..Default::default() }).unwrap();
        assert_eq!(back, serde_json::json!({ "name": null }));
    }
}
