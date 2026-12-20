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
    /// Usually one. Each source belongs to a house.
    #[serde(default)]
    pub houses: Vec<House>,
    /// Sorted by house, then level (lowest first), then name.
    #[serde(default)]
    pub floors: Vec<Floor>,
    pub rooms: Vec<Room>,
    /// Visible devices, sorted by room then name. Hidden devices and devices
    /// whose source no longer reports them are left out.
    pub devices: Vec<Device>,
    /// Unix seconds of the most recent successful sync of any source.
    pub synced_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct House {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Floor {
    pub id: i64,
    pub house_id: i64,
    pub name: String,
    /// 0 ground, 1 up, -1 basement. None when the source doesn't say.
    pub level: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Room {
    pub id: i64,
    pub name: String,
    #[serde(default = "first_house")]
    pub house_id: i64,
    #[serde(default)]
    pub floor_id: Option<i64>,
    /// The floor's name, for clients that only show it.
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
    /// The route inside the source, e.g. `["control4", "Philips"]` for a
    /// Hue bulb Home Assistant reaches through Control4. Empty when unknown.
    #[serde(default)]
    pub via: Vec<String>,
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
    /// Which entity (its `id`) to use first when the device has more than
    /// one route to the same thing, e.g. after a merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_entity: Option<String>,
}

/// `PATCH /v1/rooms/{id}`. Leave a field out to keep it; `name: null` goes
/// back to the source's name, `floor_id: null` takes it off any floor.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoomPatch {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub name: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub floor_id: Option<Option<i64>>,
}

/// `POST /v1/floors` makes a floor; `PATCH /v1/floors/{id}` changes one
/// (leave a field out to keep it, `name: null` goes back to the source's).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FloorPatch {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub name: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub level: Option<Option<i64>>,
    /// Only for `POST`: which house. Defaults to the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub house_id: Option<i64>,
}

/// `PATCH /v1/houses/{id}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HousePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

fn first_house() -> i64 {
    1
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
/// `POST /v1/devices/{id}/action`. Answered with the device as it is after
/// the action (waiting briefly for the source to report the new state).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActionRequest {
    /// `turn_on`, `turn_off`, `toggle`, `set_brightness` (percent),
    /// `set_temperature` (degrees), `set_volume` (percent), `set_color` (hue,
    /// 0 to 360, with `saturation`), `set_color_temp` (kelvin), `open`,
    /// `close`, `lock`, `unlock`, `trigger`.
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// Saturation percent for `set_color`; full when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saturation: Option<f64>,
    /// Which of the device's entities. Left out, the one that matches the
    /// device's kind and accepts the action is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
}

/// `GET /v1/duplicates`: two devices that look like one thing reached by two
/// routes. `reason` is `same_state` (same room and kind, identical state and
/// attributes) or `same_name` (same room, kind and name).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Duplicate {
    pub a: i64,
    pub b: i64,
    pub reason: String,
}

/// `POST /v1/devices/{id}/merge`: move `from`'s entities into this device and
/// delete `from`. `POST /v1/duplicates/dismiss` takes the same shape as
/// [`Duplicate`] without `reason`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeRequest {
    pub from: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DevicePair {
    pub a: i64,
    pub b: i64,
}

/// `GET /v1/presence`: who is in which room, from the BLE room scanners.
/// Rooms and last heard times are kept in memory only, so they start empty
/// after the server restarts; phone names are saved.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    pub people: Vec<PersonPresence>,
    /// Every scanner that has reported since the server started, by room
    /// name. A scanner that is missing here hasn't reported since then.
    #[serde(default)]
    pub scanners: Vec<ScannerStatus>,
    /// Recent room changes, newest first.
    #[serde(default)]
    pub changes: Vec<RoomChange>,
}

/// `POST /v1/presence/room`: "this person is in this room", when the
/// scanners got it wrong. `room` is a scanner room name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresenceRoom {
    pub beacon: String,
    pub room: String,
}

/// `POST /v1/presence/forget`: drop a phone from the People list, such as
/// one from an old app install. A phone that is still around comes back the
/// next time a scanner hears it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresenceForget {
    pub beacon: String,
}

/// `POST /v1/presence/name`: rename a phone by hand. The name sticks over
/// the one the phone registers; an empty `name` hands naming back to the
/// phone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresenceName {
    pub beacon: String,
    pub name: String,
}

/// One scanner's last report.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScannerStatus {
    pub room: String,
    /// Seconds since its last report.
    pub last_report_s: u64,
    /// Reports since the server started.
    pub reports: u64,
    /// The phone in that last report, and its person when known.
    #[serde(default)]
    pub beacon: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub rssi: f64,
}

/// Someone moved rooms (`to` is `None` when they left home).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoomChange {
    pub ago_s: u64,
    #[serde(default)]
    pub beacon: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
}

/// One tracked phone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersonPresence {
    /// The phone's beacon id (`major-minor`). Empty when the presence source
    /// only reported a name.
    #[serde(default)]
    pub beacon: String,
    /// The person the phone belongs to, once the phone has registered a name.
    #[serde(default)]
    pub name: Option<String>,
    /// The room as the scanners call it. `None` when no scanner has placed them
    /// (or they left home).
    #[serde(default)]
    pub room: Option<String>,
    /// Seconds since any scanner last heard the phone, `None` when none has
    /// since the presence source started.
    #[serde(default)]
    pub last_heard_s: Option<u64>,
    /// What each scanner last heard, strongest first.
    #[serde(default)]
    pub scanners: Vec<ScannerReading>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScannerReading {
    /// The scanner's room.
    pub room: String,
    /// Smoothed signal strength in dBm (closer to 0 is nearer).
    pub rssi: f64,
    /// Seconds since this scanner last heard the phone.
    pub age_s: u64,
    /// Heard recently enough to count when choosing the room.
    pub fresh: bool,
}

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
    pub const UNSUPPORTED_ACTION: &str = "unsupported_action";
    pub const UNKNOWN_FLOOR: &str = "unknown_floor";
    pub const UNKNOWN_ENTITY: &str = "unknown_entity";
    pub const SAME_DEVICE: &str = "same_device";
    pub const SAME_ROOM: &str = "same_room";
    /// `GET /v1/presence` on an older server with no presence source set up.
    pub const PRESENCE_OFF: &str = "presence_off";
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
