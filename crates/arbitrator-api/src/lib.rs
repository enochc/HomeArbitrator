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

/// `GET /v1/changes?cursor=...&home=...&wait_s=...`: what changed after
/// `cursor`. Held open until something does, so an app on screen stays in
/// sync without asking on a timer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Changes {
    /// Send this back next time.
    pub cursor: String,
    /// Fetch the home: it was edited, or the server can't tell what changed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reload: bool,
    /// The devices that changed, as they are now. Never a hidden one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<Device>,
    /// Who is where, when someone changed rooms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<Presence>,
    /// The look-alikes still to ask about, when someone answered one or had
    /// the answers forgotten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicates: Option<Vec<Duplicate>>,
}

/// How a room name compares: case, spaces and punctuation ignored, so a
/// scanner set to "family room" lands in "Family Room".
pub fn room_key(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

impl Home {
    /// The room a scanner's or a rule's room name means, by name, then alias.
    pub fn room_named(&self, name: &str) -> Option<&Room> {
        let key = room_key(name);
        if key.is_empty() {
            return None;
        }
        self.rooms
            .iter()
            .find(|r| room_key(&r.name) == key)
            .or_else(|| self.rooms.iter().find(|r| r.aliases.iter().any(|a| room_key(a) == key)))
    }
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
    /// Metres from this floor up to the next one, measured or typed in.
    /// Room presence uses it to tell how many flights a phone climbed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height_m: Option<f64>,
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
    /// The lights that make up "the light" of this room: the ones "Lights
    /// follow people" controls, picked in the room's settings. `POST
    /// /v1/rooms/{id}/lights` switches them together. Only `GET /v1/home`
    /// fills this in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lights: Vec<RoomLight>,
}

/// One of a room's lights: the device, and which of its entities to switch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomLight {
    pub device_id: i64,
    pub entity_id: String,
}

/// `POST /v1/rooms/{id}/lights` takes an [`ActionRequest`] with `turn_on`,
/// `turn_off` or `set_brightness`, and answers with this.
///
/// On and off go to the lights not already so. A level goes to those that can
/// dim and are on, or to all that can dim when none of them is on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomLightsReply {
    /// Every one of the room's lights, as it is after the action.
    pub devices: Vec<Device>,
    /// Devices whose command failed. All of them failing is an error instead.
    #[serde(default)]
    pub failed: Vec<i64>,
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
    /// What the entity's actions accept: the choices for each action that
    /// takes an `option`, and the range for each that takes a `value`.
    /// Empty when the entity's actions need nothing beyond their names.
    #[serde(default, skip_serializing_if = "Controls::is_empty")]
    pub controls: Controls,
    pub state: Option<State>,
}

/// The details behind an entity's actions, in Arbitrator's action words.
/// Keys are action names (`set_preset`, `set_mode`, `set_speed`, ...), so a
/// client renders a control for any action it finds here without knowing
/// which source the entity came from. Option values are the source's own
/// words (`auto`, `heat_cool`, `sleep`); clients may translate the ones they
/// know and show the rest as they are.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Controls {
    /// Choices for actions that take an `option`, in the source's order.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub options: std::collections::BTreeMap<String, Vec<String>>,
    /// Limits for actions that take a `value`, where they differ from the
    /// action's usual range (percent actions are 0 to 100 unless listed).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub ranges: std::collections::BTreeMap<String, ValueRange>,
}

impl Controls {
    pub fn is_empty(&self) -> bool {
        self.options.is_empty() && self.ranges.is_empty()
    }

    /// The choices for `action`, empty when it has none.
    pub fn options_for(&self, action: &str) -> &[String] {
        self.options.get(action).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// The values an action accepts.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ValueRange {
    pub min: f64,
    pub max: f64,
    /// The smallest change that means something, e.g. a fan with three
    /// speeds steps by 33.33 percent. Left out: any value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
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
    /// Whether the "Lights follow people" rule controls it. `null` goes back
    /// to letting its kind and name decide.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub lights_follow: Option<Option<bool>>,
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
    /// Whether "Lights follow people" also turns the lights on at sunset when
    /// someone is already in the room. On until it is switched off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lights_at_sunset: Option<bool>,
    /// Whether "Lights follow people" leaves the lights off while the room's TV
    /// is on, and whoever comes in is welcomed on its screen instead, by
    /// day too. Off until it is switched on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tv_welcome: Option<bool>,
}

/// `POST /v1/floors` makes a floor; `PATCH /v1/floors/{id}` changes one
/// (leave a field out to keep it, `name: null` goes back to the source's).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FloorPatch {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub name: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub level: Option<Option<i64>>,
    /// Metres up to the next floor ([FLOOR_HEIGHT_M]); `null` forgets it.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub height_m: Option<Option<f64>>,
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

/// The floor heights (metres, floor to next floor) a server accepts.
pub const FLOOR_HEIGHT_M: std::ops::RangeInclusive<f64> = 1.0..=10.0;

fn first_house() -> i64 {
    1
}

/// `GET /v1/facts`, and the body of `PUT /v1/facts` (where `max_chars` is ignored).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Facts {
    /// One fact per entry, in order.
    pub facts: Vec<String>,
    /// Limit on all facts together, counted with a newline between each. They
    /// go into the model's prompt, so every character costs time.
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
    /// `close`, `stop`, `set_position` and `set_tilt` (percent open), `lock`,
    /// `unlock`, `trigger`, `set_speed` (fan percent), `oscillate` and
    /// `mute` (value 1 on, 0 off), `set_humidity` (percent), `play_pause`,
    /// `next`, `previous`, and the actions that take an `option` from the
    /// entity's [`Controls`]: `set_preset`, `set_direction`, `set_mode`,
    /// `set_fan_mode`, `set_swing_mode`, `set_effect`, `select_source`,
    /// `set_sound_mode`. Two take any text as their `option`:
    /// `ask_assistant` (a request for the speaker's own assistant, such as
    /// "play some jazz") and `show_message` (a message on the TV's screen).
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// Saturation percent for `set_color`; full when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saturation: Option<f64>,
    /// The choice, for actions that take one (one of the entity's
    /// `controls.options` for the action).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
    /// Which of the device's entities. Left out, the one that matches the
    /// device's kind and accepts the action is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
}

/// `GET /v1/duplicates`: two devices that look like one thing reached by two
/// routes. `reason` is `same_state` (same room and kind, identical state and
/// at least two equal levels) or `same_name` (same room, kind and name).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Duplicate {
    pub a: i64,
    pub b: i64,
    pub reason: String,
}

/// `POST /v1/devices/{id}/merge`: move `from`'s entities into this device and
/// delete `from`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeRequest {
    pub from: i64,
}

/// `POST /v1/duplicates/dismiss`: these are not the same. Remembered for the
/// whole home, until `DELETE /v1/duplicates/dismissed` forgets every such
/// answer and lists the look-alikes to ask about again.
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
    /// Rooms with saved signal marks (see [PresenceMark]), by name.
    #[serde(default)]
    pub marks: Vec<MarkedRoom>,
    /// Scanners that seem to have a problem, by room name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub troubles: Vec<ScannerTrouble>,
    /// Every two rooms on the same floor whose edge can be set. Missing from a
    /// server without them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<RoomEdge>,
}

/// Where one room ends and the next begins, for two rooms with a scanner on the
/// same floor. Also the body of `POST /v1/presence/edge`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoomEdge {
    pub room: String,
    pub next_to: String,
    /// Added to `room`'s signal when the two are compared, so above 0 `room`
    /// reaches further. 0 is the middle: where both are heard equally well.
    pub db: f64,
}

/// The furthest an edge can be from the middle, in dB.
pub const MAX_EDGE_DB: f64 = 20.0;
/// How far ahead the other room has to be while walking, in dB. Between the two
/// ends of that a phone keeps the room it is in.
pub const EDGE_BAND_DB: f64 = 4.0;

/// `POST /v1/presence/edge/try`: which rooms the last minutes would have given
/// with this edge. Saves nothing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EdgeTry {
    pub beacon: String,
    pub edge: RoomEdge,
}

/// The answer to [EdgeTry]. Both lists start with the room at the start of the
/// recording, oldest first, and are empty when there is none.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EdgeTried {
    /// With the edges as saved.
    pub saved: Vec<RoomSince>,
    /// With the edge asked about.
    pub tried: Vec<RoomSince>,
}

/// The phone was in `room` from `ago_s` seconds ago until the next one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoomSince {
    pub room: String,
    pub ago_s: u64,
}

/// The numbers a phone's room is being decided by right now. Only sent when
/// asked for (`GET /v1/presence?why=1`), for a debug view.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoomChoice {
    /// What the phone is taken to be doing: `walking`, `just_stopped`,
    /// `carried` (it says still, but the scanners hear it move), `still`,
    /// `still_long`, `stairs` or `unknown`.
    pub phone: String,
    /// How far ahead another room has to be, and for how long. `None` while
    /// only `far_db` changes the room.
    #[serde(default)]
    pub need_db: Option<f64>,
    #[serde(default)]
    pub hold_s: Option<u64>,
    /// This far ahead wins whatever the phone says.
    pub far_db: f64,
    /// Weaker than this counts as not heard.
    pub weakest_db: f64,
    /// Every other room that hears the phone, furthest ahead first.
    #[serde(default)]
    pub rooms: Vec<RoomLead>,
    /// What decided the last change.
    #[serde(default)]
    pub why: String,
}

/// How another room compares with the one the phone is in.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoomLead {
    pub room: String,
    /// How far it is ahead (below 0: behind), its edge included.
    pub lead_db: f64,
    pub edge_db: f64,
    pub same_floor: bool,
    /// How long it has been far enough ahead, in seconds.
    #[serde(default)]
    pub ahead_s: Option<u64>,
    #[serde(default)]
    pub far_ahead_s: Option<u64>,
    /// How long it has to be `far_db` ahead.
    pub far_hold_s: u64,
}

/// A scanner that seems to have a problem. A quiet scanner isn't one by
/// itself: this one says nothing about phones it would normally hear.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScannerTrouble {
    pub room: String,
    /// It stopped reporting. Otherwise it reports, but keeps dropping out.
    pub silent: bool,
    /// How often it dropped out and came back in the last two hours.
    #[serde(default)]
    pub dropouts: u32,
    /// Seconds since its last report; `None` when there was none since the
    /// server started.
    #[serde(default)]
    pub last_report_s: Option<u64>,
}

/// `POST /v1/presence/scanner/dismiss`: stop warning about the scanner in
/// `room`, such as one unplugged on purpose.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScannerDismiss {
    pub room: String,
}

/// A room presence recognises by its saved marks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MarkedRoom {
    pub room: String,
    /// How many marks are saved.
    pub saved: u32,
}

/// `POST /v1/presence/room`: "this person is in this room", when the
/// scanners got it wrong. `room` is a scanner room name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresenceRoom {
    pub beacon: String,
    pub room: String,
}

/// `POST /v1/presence/mark`: "I just walked into this room". With a `beacon`,
/// what the scanners hear of that phone in the next 15 seconds is saved, and
/// the room is recognised by it from then on. Without one it is for the log
/// only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresenceMark {
    pub room: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beacon: Option<String>,
}

/// `POST /v1/presence/unmark`: forget a room's saved marks, such as after its
/// scanner was moved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresenceUnmark {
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

/// `GET /v1/people`: whether the people Arbitrator tracks are home, as the
/// source that follows their phones says (Home Assistant).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HomePeople {
    /// Everyone with a name in presence.
    pub people: Vec<HomePerson>,
    /// Every phone one of them could be followed by.
    pub phones: Vec<HomePhone>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HomePerson {
    pub name: String,
    /// `None`: the source doesn't know them, or not where they are.
    #[serde(default)]
    pub home: Option<bool>,
    /// The ids of the phones they are followed by.
    #[serde(default)]
    pub phones: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HomePhone {
    pub id: String,
    pub name: String,
    /// `None`: the phone doesn't say where it is.
    #[serde(default)]
    pub home: Option<bool>,
    /// Whose phone it is already, by the source's name for them.
    #[serde(default)]
    pub of: Option<String>,
}

/// `PUT /v1/presence/home-watch`: this phone will say itself when it leaves
/// and comes home, or with `on: false` no longer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HomeWatch {
    pub beacon: String,
    pub on: bool,
}

/// The answer to turning [`HomeWatch`] on: the circle for the phone to watch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HomeCircle {
    pub lat: f64,
    pub lon: f64,
    pub radius_m: f64,
}

/// `POST /v1/presence/home`: this phone came home (`true`) or left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhoneMoved {
    pub beacon: String,
    pub home: bool,
    /// How they came home. `None` when the phone isn't sure.
    #[serde(default)]
    pub by: Option<ArrivedBy>,
    /// Whether the phone was connected to the car picked on it. `None`
    /// without one. Which car stays on the phone.
    #[serde(default)]
    pub own_car: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrivedBy {
    Driving,
    Biking,
    Walking,
}

/// `PUT /v1/people/phone`: follow `name` by this phone from now on, or with
/// no `phone` by none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersonPhone {
    pub name: String,
    #[serde(default)]
    pub phone: Option<String>,
}

/// `POST /v1/clients/code`: what lets one more device in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JoinCode {
    pub code: String,
    /// How long it works, from now.
    pub valid_s: u64,
}

/// `POST /v1/clients/join`, sent without a token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Join {
    pub code: String,
    /// What the new device is called, for the list of clients.
    #[serde(default)]
    pub device: String,
}

/// The new device's own token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Joined {
    pub token: String,
}

/// How many characters a [`JoinCode`] has.
pub const JOIN_CODE_LEN: usize = 8;

/// The code someone typed, as the server made it: case, spaces and dashes
/// don't count. `None` if it can't be one, as with a client token.
pub fn join_code(typed: &str) -> Option<String> {
    let code: String = typed.chars().filter(|c| !c.is_whitespace() && *c != '-').map(|c| c.to_ascii_uppercase()).collect();
    (code.len() == JOIN_CODE_LEN && code.chars().all(|c| c.is_ascii_alphanumeric())).then_some(code)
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
    /// Whether its light blinks as it reports. Left out for a scanner whose
    /// light can't be switched from here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub led: Option<bool>,
}

/// `POST /v1/presence/scanner`: switch a scanner's light. `room` is the
/// scanner's room name. It follows with its next report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScannerLed {
    pub room: String,
    pub led: bool,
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
    /// The room a mark is being saved for with this phone right now.
    #[serde(default)]
    pub marking: Option<String>,
    /// The last mark with this phone wasn't saved: the scanners heard too little.
    #[serde(default)]
    pub mark_failed: bool,
    /// How well each marked room fits what the scanners hear now, best first.
    #[serde(default)]
    pub fits: Vec<RoomFit>,
    /// How its room is being decided, when asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<RoomChoice>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoomFit {
    pub room: String,
    /// How far off the room's closest mark is, in dB. 0 is a perfect match.
    pub off_db: f64,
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

// ---------- Automations (When / If / Then backed by Home Assistant) ----------

/// What starts an automation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutomationTrigger {
    Time {
        at: String,
    },
    Sun {
        event: String,
        #[serde(default)]
        offset_min: i32,
    },
    RoomEnter {
        person: String,
        room: String,
        #[serde(default)]
        for_s: u32,
    },
    RoomLeave {
        person: String,
        room: String,
        #[serde(default)]
        for_s: u32,
    },
    ZoneEnter {
        person_entity: String,
        #[serde(default)]
        for_s: u32,
    },
    ZoneLeave {
        person_entity: String,
        #[serde(default)]
        for_s: u32,
    },
    DeviceState {
        #[serde(default)]
        device_id: i64,
        entity_id: String,
        to: String,
        #[serde(default)]
        for_s: u32,
    },
}

/// An optional guard checked before actions run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutomationCondition {
    AfterSunset,
    BeforeSunset,
    TimeWindow {
        after: String,
        before: String,
    },
    RoomEmpty {
        room: String,
    },
    RoomOccupied {
        room: String,
    },
    DeviceIs {
        #[serde(default)]
        device_id: i64,
        entity_id: String,
        state: String,
    },
}

/// One step an automation runs when triggered and conditions pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutomationAction {
    DeviceAction {
        #[serde(default)]
        device_id: i64,
        entity_id: String,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<f64>,
    },
    Delay {
        seconds: u32,
    },
}

/// Structured When / If / Then definition stored by Arbitrator and compiled
/// into a Home Assistant automation config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub trigger: AutomationTrigger,
    #[serde(default)]
    pub conditions: Vec<AutomationCondition>,
    pub actions: Vec<AutomationAction>,
}

/// One automation shown in `GET /v1/automations`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationItem {
    /// Home Assistant config ID (`arbitrator_*`, `homevoice_*`, or HA ID /
    /// entity ID fallback).
    pub id: String,
    #[serde(default)]
    pub entity_id: Option<String>,
    #[serde(default)]
    pub device_id: Option<i64>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// `arbitrator`, `legacy_homevoice`, or `home_assistant`.
    pub origin: String,
    pub enabled: bool,
    #[serde(default)]
    pub last_triggered: Option<String>,
    #[serde(default)]
    pub spec: Option<AutomationSpec>,
}

/// A Home Assistant `person.*` entity available for arrive/leave triggers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HaPerson {
    pub entity_id: String,
    pub name: String,
}

/// `GET /v1/automations`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AutomationsResponse {
    pub automations: Vec<AutomationItem>,
    #[serde(default)]
    pub ha_people: Vec<HaPerson>,
    #[serde(default)]
    pub presence_people: Vec<String>,
    #[serde(default)]
    pub ha_configured: bool,
    /// Every ready-made rule for every room, on or off. Empty from a server
    /// without them.
    #[serde(default)]
    pub room_rules: Vec<RoomRule>,
    /// [`RuleOptions::off_after_min`] of `lights_follow`. `None` from a server
    /// without it.
    #[serde(default)]
    pub off_after_min: Option<u32>,
}

/// The ready-made rules a room can have. The app words them.
pub mod room_rules {
    /// After dark: lights on when the first person comes in, off when the
    /// last one leaves. Also on at sunset with someone already there, unless
    /// the room has that switched off.
    pub const LIGHTS_FOLLOW: &str = "lights_follow";
}

/// One ready-made rule in one room.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomRule {
    /// One of [`room_rules`].
    pub rule: String,
    pub room_id: i64,
    pub enabled: bool,
    /// Names of what it controls there. Empty: it can't be turned on.
    #[serde(default)]
    pub controls: Vec<String>,
    /// Every device there the rule could control, in it or not.
    #[serde(default)]
    pub lights: Vec<RuleLight>,
    /// Lights also come on at sunset when someone is already there. Change it
    /// with `lights_at_sunset` in [`RoomPatch`]. `None` from a server without it.
    #[serde(default)]
    pub at_sunset: Option<bool>,
    /// While the TV there is on, the lights stay off and whoever comes in is
    /// welcomed on its screen. Change it with `tv_welcome` in [`RoomPatch`].
    /// `None` in a room without a TV that can show messages, and from a server
    /// without it.
    #[serde(default)]
    pub tv_welcome: Option<bool>,
}

/// A light, or a plug that may power one, a room rule could control.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleLight {
    pub device_id: i64,
    pub name: String,
    /// The rule controls it. Change it with `lights_follow` in [`DevicePatch`].
    pub included: bool,
}

/// `PUT /v1/rooms/{id}/rules/{rule}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomRulePatch {
    pub enabled: bool,
}

/// `PUT /v1/rules/{rule}`: a ready-made rule's settings, for every room.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleOptions {
    /// Minutes the lights stay on after the last person leaves. 0: off at once.
    pub off_after_min: u32,
}

/// `POST /v1/automations/{id}/state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationStatePatch {
    pub enabled: bool,
}

/// Whether a device kind represents a physical controllable device that can be
/// combined with another route or fixture part. Excludes routines (`automation`,
/// `script`, `scene`) and read-only entities (`sensor`, `binary_sensor`, `sun`,
/// `weather`).
pub fn is_combinable_kind(kind: &str) -> bool {
    matches!(kind, "light" | "switch" | "fan" | "cover" | "lock" | "climate" | "media_player")
}

/// Whether two device kinds may be combined into one device: the same physical
/// controllable kind (two routes to one device), or a known fixture pairing
/// (a fan or cover with its built-in light, or a light controlled as a switch).
pub fn can_combine_kinds(a: &str, b: &str) -> bool {
    if !is_combinable_kind(a) || !is_combinable_kind(b) {
        return false;
    }
    a == b
        || matches!(
            (a, b),
            ("light", "switch")
                | ("switch", "light")
                | ("fan", "light")
                | ("light", "fan")
                | ("cover", "light")
                | ("light", "cover")
        )
}

pub mod codes {
    pub const UNAUTHORIZED: &str = "unauthorized";
    pub const INTERNAL: &str = "internal";
    /// A code for a new device that is wrong, used or too old.
    pub const BAD_CODE: &str = "bad_code";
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
    /// A floor height outside [super::FLOOR_HEIGHT_M].
    pub const BAD_HEIGHT: &str = "bad_height";
    /// `GET /v1/presence` on an older server with no presence source set up.
    pub const PRESENCE_OFF: &str = "presence_off";
    /// No source knows who is home.
    pub const PEOPLE_OFF: &str = "people_off";
    /// A phone says it left home, but the scanners still hear it.
    pub const STILL_HEARD: &str = "still_heard";
    /// Automation changes require Home Assistant REST access on the server.
    pub const AUTOMATIONS_OFF: &str = "automations_off";
    /// A ready-made light rule for a room with no lights.
    pub const NO_LIGHTS: &str = "no_lights";
    /// Attempted to combine two incompatible device kinds (e.g. an automation).
    pub const INCOMPATIBLE_DEVICES: &str = "incompatible_devices";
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

    #[test]
    fn automation_spec_round_trips() {
        let spec = AutomationSpec {
            name: "Loft light on".into(),
            description: "Turn on loft light after sunset.".into(),
            trigger: AutomationTrigger::RoomEnter { person: "Enoch".into(), room: "Loft".into(), for_s: 0 },
            conditions: vec![
                AutomationCondition::AfterSunset,
                AutomationCondition::DeviceIs { device_id: 4, entity_id: "light.loft".into(), state: "off".into() },
            ],
            actions: vec![
                AutomationAction::DeviceAction { device_id: 4, entity_id: "light.loft".into(), action: "turn_on".into(), value: None },
                AutomationAction::Delay { seconds: 600 },
                AutomationAction::DeviceAction { device_id: 4, entity_id: "light.loft".into(), action: "set_brightness".into(), value: Some(50.0) },
            ],
        };
        let json = serde_json::to_string(&spec).unwrap();
        let back: AutomationSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(back, spec);
        assert!(serde_json::to_value(&spec.trigger).unwrap()["kind"] == "room_enter");
        assert!(serde_json::to_value(&spec.conditions[0]).unwrap()["kind"] == "after_sunset");
        assert!(serde_json::to_value(&spec.actions[1]).unwrap()["kind"] == "delay");
    }

    #[test]
    fn combine_kinds_allows_only_compatible_physical_devices() {
        assert!(is_combinable_kind("light"));
        assert!(is_combinable_kind("fan"));
        assert!(is_combinable_kind("cover"));
        assert!(!is_combinable_kind("automation"));
        assert!(!is_combinable_kind("script"));
        assert!(!is_combinable_kind("scene"));
        assert!(!is_combinable_kind("sensor"));
        assert!(!is_combinable_kind("binary_sensor"));

        assert!(can_combine_kinds("light", "light"));
        assert!(can_combine_kinds("light", "switch"));
        assert!(can_combine_kinds("switch", "light"));
        assert!(can_combine_kinds("fan", "light"));
        assert!(can_combine_kinds("light", "fan"));
        assert!(can_combine_kinds("cover", "light"));
        assert!(can_combine_kinds("light", "cover"));

        assert!(!can_combine_kinds("automation", "automation"));
        assert!(!can_combine_kinds("automation", "light"));
        assert!(!can_combine_kinds("script", "scene"));
        assert!(!can_combine_kinds("sensor", "sensor"));
        assert!(!can_combine_kinds("fan", "cover"));
        assert!(!can_combine_kinds("climate", "light"));
        assert!(!can_combine_kinds("cover", "lock"));
    }
}
