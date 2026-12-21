//! Turning a [`Home`] into what the screens show. Pure functions with no Slint
//! types, so they are tested headless and shared by every platform.
//!
//! Text is not built here: each tile carries a `status` code and numbers, and
//! the Slint side formats them with `@tr()` so they can be translated.

use std::collections::HashMap;

use arbitrator_api::{Device, Duplicate, Entity, Home, PersonPresence, Presence};
use serde_json::Value;

/// The room id used for devices that have no room.
pub const NO_ROOM: i64 = 0;
/// Home Assistant automations, wherever they are. They are rules, not
/// devices, so they get their own list rather than a room.
pub const AUTOMATIONS: i64 = -1;
/// Scripts that are in no room.
pub const SCRIPTS: i64 = -2;
/// Scenes that are in no room.
pub const SCENES: i64 = -3;

/// The room id a device is listed under: its room, or one of the routine
/// lists ([`AUTOMATIONS`], [`SCRIPTS`], [`SCENES`]), or [`NO_ROOM`]. A scene
/// or script placed in a room ("Movie Time") stays in that room.
pub fn group(d: &Device) -> i64 {
    match (d.kind.as_str(), d.room_id) {
        ("automation", _) => AUTOMATIONS,
        (_, Some(room)) => room,
        ("script", None) => SCRIPTS,
        ("scene", None) => SCENES,
        (_, None) => NO_ROOM,
    }
}

/// A routine list rather than a room: nothing to rename or merge.
pub fn is_routines(room: i64) -> bool {
    matches!(room, AUTOMATIONS | SCRIPTS | SCENES)
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoomView {
    pub id: i64,
    /// Empty for [`NO_ROOM`] and the routine lists; the UI shows a
    /// translated label for those.
    pub name: String,
    pub devices: usize,
    /// Devices that are on, open or unlocked.
    pub active: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FloorView {
    /// `None` for rooms on no floor and for routines.
    pub id: Option<i64>,
    /// Empty for rooms on no floor and for routines.
    pub name: String,
    /// The automations, scripts and scenes section, last of all.
    pub routines: bool,
    /// Whether it can move up / down in the house's order ([`move_floor`]).
    pub can_up: bool,
    pub can_down: bool,
    pub rooms: Vec<RoomView>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Tile {
    pub id: i64,
    pub name: String,
    pub kind: String,
    /// `on`, `off`, `open`, `closed`, `opening`, `closing`, `locked`,
    /// `unlocked`, `climate`, `value`, `scene`, `unavailable` or `unknown`.
    pub status: String,
    /// Brightness or cover position, 0 to 100, when known.
    pub level: Option<i32>,
    pub target: Option<f32>,
    pub current: Option<f32>,
    /// Raw state plus unit, for `value` tiles (sensors).
    pub value: String,
    pub on: bool,
    pub can_toggle: bool,
    pub can_dim: bool,
    /// Cover buttons to show. A garage door, gate or door offers the one
    /// move that makes sense now (Open when closed, Close when open) plus Stop
    /// while it moves; blinds and shades offer every move they support.
    pub show_open: bool,
    pub show_close: bool,
    pub show_stop: bool,
    pub can_lock: bool,
    pub can_run: bool,
    pub can_set_temp: bool,
    /// The light takes a hue (`set_color`).
    pub can_color: bool,
    /// The light takes a white temperature (`set_color_temp`); the range in
    /// kelvin the light reports.
    pub warmth: Option<(i32, i32)>,
    /// A light built into a device of another kind (a ceiling fan's light).
    pub light: Option<PartLight>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PartLight {
    pub entity_id: String,
    pub on: bool,
    pub level: Option<i32>,
    pub can_dim: bool,
}

/// The house to show: the chosen one if it exists, else the first.
pub fn current_house(home: &Home, chosen: Option<i64>) -> i64 {
    let first = home.houses.first().map(|h| h.id).unwrap_or(1);
    chosen.filter(|id| home.houses.iter().any(|h| h.id == *id)).unwrap_or(first)
}

fn visible(home: &Home) -> impl Iterator<Item = &Device> {
    home.devices.iter().filter(|d| !d.hidden)
}

/// Compute the status code and whether the entity counts as "active" (on,
/// open, opening, unlocked, or heating/cooling climate).
fn status_and_active(e: &Entity) -> (&'static str, bool) {
    let can = |a: &str| e.actions.iter().any(|x| x == a);
    let can_run = (matches!(e.domain.as_str(), "scene" | "script") && can("turn_on"))
        || (e.domain == "automation" && can("trigger"));
    let raw = e.state.as_ref().map(|s| s.value.as_str()).unwrap_or("unknown");
    let status = match (e.domain.as_str(), raw) {
        (_, "unavailable") => "unavailable",
        (_, "unknown") if !can_run => "unknown",
        ("scene" | "script", _) => "scene",
        ("climate", _) => "climate",
        ("cover", "open") => "open",
        ("cover", "closed") => "closed",
        ("cover", "opening") => "opening",
        ("cover", "closing") => "closing",
        ("lock", "locked") => "locked",
        ("lock", "unlocked") => "unlocked",
        (_, "on") => "on",
        (_, "off") => "off",
        _ => "value",
    };
    let active = matches!(status, "on" | "open" | "opening" | "unlocked")
        || (status == "climate" && !matches!(raw, "off" | "unavailable"));
    (status, active)
}

fn is_active(d: &Device) -> bool {
    main_entity(d).is_some_and(|e| status_and_active(e).1)
}

/// Rooms of one house grouped by floor, top floor first (highest level, as
/// people picture a house; floors with no level after, in the server's
/// order). Rooms on no floor come after, then devices with no room, then
/// automations, scripts and scenes in a section of their own.
pub fn floors(home: &Home, house: i64) -> Vec<FloorView> {
    let mut counts: HashMap<i64, (usize, usize)> = HashMap::new();
    for d in visible(home) {
        let entry = counts.entry(group(d)).or_insert((0, 0));
        entry.0 += 1;
        if is_active(d) {
            entry.1 += 1;
        }
    }
    let room_view = |id: i64, name: &str| {
        let (devices, active) = counts.get(&id).copied().unwrap_or((0, 0));
        RoomView { id, name: name.to_string(), devices, active }
    };
    let rooms_on = |floor: Option<i64>| {
        let mut rooms: Vec<RoomView> = home
            .rooms
            .iter()
            .filter(|r| r.house_id == house && r.floor_id == floor)
            .map(|r| room_view(r.id, &r.name))
            .collect();
        rooms.sort_by_key(|r| r.name.to_lowercase());
        rooms
    };

    let order = floor_order(home, house);
    let n = order.len();
    let move_flags: HashMap<i64, (bool, bool)> = order
        .iter()
        .enumerate()
        .map(|(i, f)| (f.id, (i + 1 < n, i > 0)))
        .collect();

    let mut house_floors: Vec<&arbitrator_api::Floor> = home.floors.iter().filter(|f| f.house_id == house).collect();
    house_floors.sort_by_key(|f| (f.level.is_none(), std::cmp::Reverse(f.level.unwrap_or(0))));
    let mut out: Vec<FloorView> = house_floors
        .into_iter()
        .map(|f| {
            let (can_up, can_down) = move_flags.get(&f.id).copied().unwrap_or((false, false));
            FloorView {
                id: Some(f.id),
                name: f.name.clone(),
                routines: false,
                can_up,
                can_down,
                rooms: rooms_on(Some(f.id)),
            }
        })
        .filter(|f| !f.rooms.is_empty())
        .collect();
    let mut loose = rooms_on(None);
    // Devices with no room belong to no house yet; show them with the first.
    let first_house = home.houses.first().map(|h| h.id).unwrap_or(1);
    let has = |id: i64| house == first_house && counts.get(&id).is_some_and(|c| c.0 > 0);
    if has(NO_ROOM) {
        loose.push(room_view(NO_ROOM, ""));
    }
    if !loose.is_empty() {
        out.push(FloorView { id: None, name: String::new(), routines: false, can_up: false, can_down: false, rooms: loose });
    }
    // Routines aren't tied to a house either; listed with the first.
    let routines: Vec<RoomView> =
        [AUTOMATIONS, SCRIPTS, SCENES].into_iter().filter(|id| has(*id)).map(|id| room_view(id, "")).collect();
    if !routines.is_empty() {
        out.push(FloorView { id: None, name: String::new(), routines: true, can_up: false, can_down: false, rooms: routines });
    }
    out
}

/// The other rooms of `room`'s house, by name, for "Merge into" in the room
/// menu.
pub fn merge_choices(home: &Home, room: i64) -> Vec<(i64, String)> {
    let Some(r) = home.rooms.iter().find(|r| r.id == room) else { return Vec::new() };
    let mut out: Vec<(i64, String)> =
        home.rooms.iter().filter(|o| o.house_id == r.house_id && o.id != room).map(|o| (o.id, o.name.clone())).collect();
    out.sort_by_key(|(_, n)| n.to_lowercase());
    out
}

/// One floor as the room menu lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct FloorChoice {
    pub id: i64,
    pub name: String,
    /// The floor the room is on now.
    pub current: bool,
    /// Whether "up" / "down" can move it in the house's order.
    pub can_up: bool,
    pub can_down: bool,
}

/// Every floor of `room`'s house, top floor first (how people picture a
/// house), marking the one the room is on. Empty when the room is unknown.
pub fn floor_choices(home: &Home, room: i64) -> Vec<FloorChoice> {
    let Some(r) = home.rooms.iter().find(|r| r.id == room) else { return Vec::new() };
    let order = floor_order(home, r.house_id);
    let n = order.len();
    order
        .iter()
        .enumerate()
        .rev()
        .map(|(i, f)| FloorChoice {
            id: f.id,
            name: f.name.clone(),
            current: r.floor_id == Some(f.id),
            can_up: i + 1 < n,
            can_down: i > 0,
        })
        .collect()
}

/// A house's floors from the bottom up: by level (floors with no level
/// last), then the server's order.
fn floor_order(home: &Home, house: i64) -> Vec<&arbitrator_api::Floor> {
    let mut floors: Vec<&arbitrator_api::Floor> = home.floors.iter().filter(|f| f.house_id == house).collect();
    floors.sort_by_key(|f| (f.level.is_none(), f.level.unwrap_or(0)));
    floors
}

/// The level changes that move `floor` one place up (or down) in its house.
/// Every floor of the house gets a distinct level, ground (0) being the
/// lowest floor that was at 0 or above, so presence can tell up from down
/// even when the source never said. Returns `(floor id, new level)` for the
/// floors whose level changes; empty when it can't move.
pub fn move_floor(home: &Home, floor: i64, up: bool) -> Vec<(i64, i64)> {
    let Some(f) = home.floors.iter().find(|f| f.id == floor) else { return Vec::new() };
    let mut order: Vec<(i64, Option<i64>)> = floor_order(home, f.house_id).iter().map(|f| (f.id, f.level)).collect();
    let Some(i) = order.iter().position(|(id, _)| *id == floor) else { return Vec::new() };
    let j = if up { i + 1 } else { i.wrapping_sub(1) };
    if j >= order.len() {
        return Vec::new();
    }
    let below_ground = order.iter().filter(|(_, l)| l.is_some_and(|l| l < 0)).count() as i64;
    let old: HashMap<i64, Option<i64>> = order.iter().copied().collect();
    order.swap(i, j);
    order
        .iter()
        .enumerate()
        .map(|(k, (id, _))| (*id, k as i64 - below_ground))
        .filter(|(id, level)| old.get(id).copied().flatten() != Some(*level))
        .collect()
}

/// The first room to show when none is chosen yet, or the chosen one is gone.
pub fn current_room(floors: &[FloorView], chosen: Option<i64>) -> Option<i64> {
    let mut all = floors.iter().flat_map(|f| &f.rooms);
    match chosen {
        Some(id) if floors.iter().flat_map(|f| &f.rooms).any(|r| r.id == id) => Some(id),
        _ => all.next().map(|r| r.id),
    }
}

/// Tiles for one room, sorted with controllable devices first, then by name.
pub fn tiles(home: &Home, room: i64) -> Vec<Tile> {
    let mut out: Vec<Tile> = visible(home).filter(|d| group(d) == room).map(tile).collect();
    out.sort_by_key(|t| (t.status == "value", t.name.to_lowercase()));
    out
}

/// The entity that speaks for the device: one of its kind's domain with a
/// state, else any with a state, else the first.
fn main_entity(d: &Device) -> Option<&Entity> {
    d.entities
        .iter()
        .find(|e| e.domain == d.kind && e.state.is_some())
        .or_else(|| d.entities.iter().find(|e| e.state.is_some()))
        .or_else(|| d.entities.first())
}

fn num(e: &Entity, key: &str) -> Option<f64> {
    e.state.as_ref()?.attributes.get(key).and_then(Value::as_f64)
}

pub fn tile(d: &Device) -> Tile {
    let mut t = Tile { id: d.id, name: d.name.clone(), kind: d.kind.clone(), ..Tile::default() };
    let Some(e) = main_entity(d) else {
        t.status = "unknown".into();
        return t;
    };
    // Controls come from the main entity only: a fan's light must not give
    // the fan a brightness slider. Its own controls follow below.
    let can = |a: &str| e.actions.iter().any(|x| x == a);
    if e.domain != "light" {
        t.light = d
            .entities
            .iter()
            .filter(|l| l.domain == "light" && l.actions.iter().any(|a| a == "turn_on"))
            .find(|l| l.state.as_ref().is_none_or(|s| s.value != "unavailable"))
            .map(|l| {
                let on = l.state.as_ref().is_some_and(|s| s.value == "on");
                PartLight {
                    entity_id: l.id.clone(),
                    on,
                    level: num(l, "brightness").filter(|_| on).map(|b| (b / 255.0 * 100.0).round() as i32),
                    can_dim: l.actions.iter().any(|a| a == "set_brightness"),
                }
            });
    }
    let raw = e.state.as_ref().map(|s| s.value.as_str()).unwrap_or("unknown");
    t.can_toggle = can("turn_on") && can("turn_off") && !matches!(e.domain.as_str(), "climate" | "scene" | "script");
    t.can_dim = can("set_brightness");
    t.can_lock = can("lock") && can("unlock");
    t.can_set_temp = can("set_temperature");
    // An automation runs its actions with `trigger`; its switch turns the
    // automation itself on and off.
    t.can_run = (matches!(e.domain.as_str(), "scene" | "script") && can("turn_on"))
        || (e.domain == "automation" && can("trigger"));

    let (status, active) = status_and_active(e);
    t.status = status.to_string();
    t.on = active;

    match e.domain.as_str() {
        "light" => {
            t.level = num(e, "brightness").filter(|_| t.on).map(|b| (b / 255.0 * 100.0).round() as i32);
            // Home Assistant lists what the bulb can do; white-only bulbs
            // report `brightness` or `onoff` and get no color controls.
            let modes: Vec<&str> = e
                .state
                .as_ref()
                .and_then(|s| s.attributes.get("supported_color_modes"))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            t.can_color = can("set_color") && modes.iter().any(|m| matches!(*m, "hs" | "xy" | "rgb" | "rgbw" | "rgbww"));
            if can("set_color_temp") && modes.contains(&"color_temp") {
                let lo = num(e, "min_color_temp_kelvin").unwrap_or(2700.0) as i32;
                let hi = num(e, "max_color_temp_kelvin").unwrap_or(6500.0) as i32;
                t.warmth = Some((lo.min(hi), hi.max(lo)));
            }
        }
        "cover" => {
            t.level = num(e, "current_position").map(|p| p.round() as i32);
            let class = e.state.as_ref().and_then(|s| s.attributes.get("device_class")).and_then(Value::as_str);
            let door = matches!(class, Some("garage" | "gate" | "door"));
            let (open, close) = match (door, t.status.as_str()) {
                (true, "closed") => (true, false),
                (true, "open") => (false, true),
                // Moving: the way back, so a person can reverse it.
                (true, "opening") => (false, true),
                (true, "closing") => (true, false),
                (true, "unavailable") => (false, false),
                _ => (true, true),
            };
            t.show_open = open && can("open");
            t.show_close = close && can("close");
            t.show_stop = can("stop") && (!door || matches!(t.status.as_str(), "opening" | "closing"));
        }
        "climate" => {
            t.target = num(e, "temperature").map(|v| v as f32);
            t.current = num(e, "current_temperature").map(|v| v as f32);
        }
        _ => {}
    }
    if t.status == "value" {
        let unit = e.state.as_ref().and_then(|s| s.attributes.get("unit_of_measurement")).and_then(Value::as_str);
        t.value = match unit {
            Some("%") => format!("{raw}%"),
            Some(u) => format!("{raw} {u}"),
            None => raw.to_string(),
        };
    }
    t
}

/// One way the device can be reached, as people read it.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteView {
    pub entity_id: String,
    /// "Home Assistant → Control4 → Philips". Proper names, not translated.
    pub label: String,
    /// The route used first.
    pub first: bool,
}

fn pretty_source(source: &str) -> String {
    if source == "ha" || source.starts_with("ha_") || source.starts_with("home_assistant") {
        "Home Assistant".into()
    } else {
        source.to_string()
    }
}

/// Home Assistant integration ids as their makers write them.
fn pretty_step(step: &str) -> String {
    match step {
        "hue" => "Hue".into(),
        "control4" => "Control4".into(),
        "zha" => "ZHA".into(),
        "zwave_js" => "Z-Wave".into(),
        "mqtt" => "MQTT".into(),
        "matter" => "Matter".into(),
        "tuya" => "Tuya".into(),
        "esphome" => "ESPHome".into(),
        "homekit_controller" => "HomeKit".into(),
        "alexa_devices" | "alexa" => "Alexa".into(),
        s if s.chars().all(|c| c.is_ascii_lowercase() || c == '_') => {
            let mut c = s.replace('_', " ").chars().collect::<Vec<_>>();
            if let Some(f) = c.first_mut() {
                *f = f.to_ascii_uppercase();
            }
            c.into_iter().collect()
        }
        s => s.to_string(),
    }
}

/// The device's routes to what it mainly is (its kind), first route first.
/// Entities of other kinds on the same device (a fan's light, a battery
/// sensor) are parts of it, not routes, and are left out.
pub fn routes(d: &Device) -> Vec<RouteView> {
    let main: Vec<&Entity> = d.entities.iter().filter(|e| e.domain == d.kind).collect();
    let main = if main.is_empty() { d.entities.iter().take(1).collect() } else { main };
    main.iter()
        .enumerate()
        .map(|(i, e)| {
            let mut parts = vec![pretty_source(&e.source)];
            parts.extend(e.via.iter().map(|s| pretty_step(s)));
            RouteView { entity_id: e.id.clone(), label: parts.join(" → "), first: i == 0 }
        })
        .collect()
}

/// Hidden devices, for Settings to show again. By name.
pub fn hidden(home: &Home) -> Vec<(i64, String)> {
    let mut out: Vec<(i64, String)> = home.devices.iter().filter(|d| d.hidden).map(|d| (d.id, d.name.clone())).collect();
    out.sort_by_key(|(_, n)| n.to_lowercase());
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct DupView {
    pub keep: i64,
    pub keep_name: String,
    pub from: i64,
    pub from_name: String,
    /// A fan and its light rather than one thing reached twice.
    pub parts: bool,
}

/// A suggested duplicate in this room. By default the older device is kept
/// (it usually holds the route the home was set up with), or the fan when
/// it is a fan and its light. The person can pick the other name.
pub fn duplicate_in(home: &Home, dups: &[Duplicate], room: i64) -> Option<DupView> {
    let find = |id: i64| visible(home).find(|d| d.id == id);
    dups.iter().find_map(|p| {
        let (a, b) = (find(p.a)?, find(p.b)?);
        if group(a) != room {
            return None;
        }
        let parts = p.reason == "parts";
        let a_first = if parts { a.kind == "fan" } else { a.id < b.id };
        let (keep, from) = if a_first { (a, b) } else { (b, a) };
        Some(DupView { keep: keep.id, keep_name: keep.name.clone(), from: from.id, from_name: from.name.clone(), parts })
    })
}

/// The other visible devices in a device's room, by name, for "Combine
/// with" in the device menu.
pub fn room_mates(home: &Home, device: i64) -> Vec<(i64, String)> {
    let Some(room) = home.devices.iter().find(|d| d.id == device).map(|d| d.room_id) else { return vec![] };
    let mut out: Vec<(i64, String)> =
        visible(home).filter(|d| d.id != device && d.room_id == room).map(|d| (d.id, d.name.clone())).collect();
    out.sort_by_key(|(_, n)| n.to_lowercase());
    out
}

/// How a room name compares: case, spaces and punctuation ignored, so a
/// scanner set to "family room" lands in "Family Room".
fn room_key(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The Arbitrator room a scanner's room name means, by name or alias.
pub fn match_room(home: &Home, name: &str) -> Option<i64> {
    let key = room_key(name);
    if key.is_empty() {
        return None;
    }
    home.rooms
        .iter()
        .find(|r| room_key(&r.name) == key)
        .or_else(|| home.rooms.iter().find(|r| r.aliases.iter().any(|a| room_key(a) == key)))
        .map(|r| r.id)
}

/// The `(house_id, room_id)` for the room `person` is currently placed in,
/// verified to be renderable by [`floors`].
pub fn person_room(home: &Home, presence: &Presence, person: &str) -> Option<(i64, i64)> {
    let room_name = crate::voice::room_for(presence, person)?;
    let room_id = match_room(home, &room_name)?;
    let room = home.rooms.iter().find(|r| r.id == room_id)?;
    let house_ok = home.houses.iter().any(|h| h.id == room.house_id);
    let floor_ok = room.floor_id.is_none_or(|fid| home.floors.iter().any(|f| f.id == fid && f.house_id == room.house_id));
    if house_ok && floor_ok {
        Some((room.house_id, room.id))
    } else {
        None
    }
}

/// What to call a tracked phone: its person's name, else its beacon id.
pub fn person_label(p: &PersonPresence) -> String {
    p.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| p.beacon.clone())
}

/// Who is in each Arbitrator room, names sorted.
pub fn people_by_room(home: &Home, presence: &Presence) -> HashMap<i64, Vec<String>> {
    let mut out: HashMap<i64, Vec<String>> = HashMap::new();
    for p in &presence.people {
        if let Some(id) = p.room.as_deref().and_then(|r| match_room(home, r)) {
            out.entry(id).or_default().push(person_label(p));
        }
    }
    for names in out.values_mut() {
        names.sort_by_key(|n| n.to_lowercase());
    }
    out
}

/// The "Who's where" list: people placed in a room first, named phones
/// before ones without a name yet, then by name.
pub fn people_list(presence: &Presence) -> Vec<&PersonPresence> {
    let mut out: Vec<&PersonPresence> = presence.people.iter().collect();
    out.sort_by_key(|p| (p.room.is_none(), p.name.as_deref().is_none_or(str::is_empty), person_label(p).to_lowercase()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::home;

    #[test]
    fn rooms_group_by_floor_with_loose_rooms_last() {
        let h = home();
        let f = floors(&h, 1);
        let names: Vec<&str> = f.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Upstairs", "Main", "", ""], "top floor first, routines last");
        assert_eq!((f[0].can_up, f[0].can_down, f[1].can_up, f[1].can_down), (false, true, true, false));
        assert_eq!((f[2].id, f[2].can_up), (None, false));
        assert_eq!(f[1].rooms.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Kitchen", "Living Room"]);
        let living = &f[1].rooms[1];
        assert_eq!((living.devices, living.active), (5, 3), "hidden devices are left out; heating counts as active");
        assert_eq!(f[2].rooms.last().unwrap().id, NO_ROOM);
        assert_eq!(current_room(&f, None), Some(f[0].rooms[0].id));
        assert_eq!(current_room(&f, Some(999)), Some(f[0].rooms[0].id));
    }

    #[test]
    fn automations_get_their_own_section_not_a_room() {
        let h = home();
        let f = floors(&h, 1);
        let last = f.last().unwrap();
        assert!(last.routines && !f[f.len() - 2].routines);
        assert_eq!(last.rooms.iter().map(|r| (r.id, r.devices)).collect::<Vec<_>>(), [(AUTOMATIONS, 2)]);
        assert!(tiles(&h, NO_ROOM).iter().all(|t| t.kind != "automation"), "not in No room any more");
        let autos = tiles(&h, AUTOMATIONS);
        assert_eq!(autos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Arriving home", "Leaving home"]);
        assert!(autos[0].can_run && autos[0].can_toggle && autos[0].on, "run it, or switch it off");
        // A scene in a room stays there.
        assert!(tiles(&h, 2).iter().any(|t| t.name == "Movie Time"));
        assert!(is_routines(AUTOMATIONS) && !is_routines(NO_ROOM));
    }

    #[test]
    fn merge_choices_are_the_other_rooms_of_the_house() {
        let h = home();
        let names: Vec<String> = merge_choices(&h, 2).into_iter().map(|(_, n)| n).collect();
        assert!(!names.contains(&"Living Room".to_string()) && names.contains(&"Kitchen".to_string()), "{names:?}");
        assert!(merge_choices(&h, AUTOMATIONS).is_empty());
    }

    #[test]
    fn floor_choices_list_top_floor_first() {
        let h = home();
        let c = floor_choices(&h, 3);
        let names: Vec<&str> = c.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Upstairs", "Main"]);
        assert!(c[0].current && !c[1].current);
        assert!(!c[0].can_up && c[0].can_down);
        assert!(c[1].can_up && !c[1].can_down);
        assert!(floor_choices(&h, 999).is_empty());
    }

    #[test]
    fn moving_floors_swaps_levels_and_fills_missing_ones() {
        let mut h = home();
        assert_eq!(move_floor(&h, 1, true), vec![(2, 0), (1, 1)]);
        assert!(move_floor(&h, 2, true).is_empty(), "already on top");
        // A floor added by hand has no level yet, so it starts on top.
        h.floors.push(arbitrator_api::Floor { id: 3, house_id: 1, name: "Den".into(), level: None });
        h.floors[0].level = Some(-1);
        h.floors[1].level = Some(0);
        // Down once: below Upstairs. Levels become -1, 0, 1 bottom up.
        let moves = move_floor(&h, 3, false);
        assert_eq!(moves, vec![(3, 0), (2, 1)]);
    }

    #[test]
    fn tiles_describe_state_and_controls() {
        let h = home();
        let lamp = tile(h.devices.iter().find(|d| d.name == "Lamp").unwrap());
        assert_eq!((lamp.status.as_str(), lamp.on, lamp.level), ("on", true, Some(50)));
        assert!(lamp.can_toggle && lamp.can_dim && !lamp.can_lock);
        assert!(lamp.can_color && lamp.warmth == Some((2000, 6500)));
        let ceiling = tile(h.devices.iter().find(|d| d.name == "Ceiling Light").unwrap());
        assert!(!ceiling.can_color && ceiling.warmth.is_none(), "white-only bulbs get no color controls");

        let stat = tile(h.devices.iter().find(|d| d.name == "Thermostat").unwrap());
        assert_eq!((stat.status.as_str(), stat.target, stat.current), ("climate", Some(21.0), Some(20.5)));
        assert!(stat.can_set_temp && !stat.can_toggle);

        let temp = tile(h.devices.iter().find(|d| d.name == "Living Room Temperature").unwrap());
        assert_eq!((temp.status.as_str(), temp.value.as_str()), ("value", "21.4 °C"));

        let scene = tile(h.devices.iter().find(|d| d.name == "Movie Time").unwrap());
        assert!(scene.can_run && !scene.can_toggle);

        let living = tiles(&h, 2);
        assert_eq!(living.last().unwrap().status, "value", "sensors sort after controls");

        let blinds = tile(h.devices.iter().find(|d| d.name == "Blinds").unwrap());
        assert_eq!((blinds.show_open, blinds.show_close, blinds.show_stop), (true, true, false));
    }

    #[test]
    fn a_garage_door_offers_the_move_that_fits_its_state() {
        let h = home();
        let garage = h.devices.iter().find(|d| d.name == "Garage Door").unwrap();
        let t = tile(garage);
        assert_eq!(t.kind, "cover");
        assert_eq!((t.status.as_str(), t.on), ("closed", false));
        assert_eq!((t.show_open, t.show_close, t.show_stop), (true, false, false));
        let light = t.light.expect("the opener's light is a part of it");
        assert_eq!(light.entity_id, "light.garage_door_light");

        let with_state = |v: &str| {
            let mut d = garage.clone();
            d.entities[0].state.as_mut().unwrap().value = v.into();
            let t = tile(&d);
            (t.show_open, t.show_close, t.show_stop)
        };
        assert_eq!(with_state("open"), (false, true, false));
        assert_eq!(with_state("opening"), (false, true, true));
        assert_eq!(with_state("closing"), (true, false, true));
        assert_eq!(with_state("unknown"), (true, true, false));
        assert_eq!(with_state("unavailable"), (false, false, false));
        assert!(tile(&{
            let mut d = garage.clone();
            d.entities[0].state.as_mut().unwrap().value = "open".into();
            d
        })
        .on, "an open garage door stands out like a light left on");
    }

    #[test]
    fn routes_duplicates_and_hidden_devices() {
        let mut h = home();
        let lamp = h.devices.iter_mut().find(|d| d.name == "Lamp").unwrap();
        let mut c4 = lamp.entities[0].clone();
        c4.id = "light.office_office".into();
        c4.via = vec!["control4".into(), "Philips".into()];
        lamp.entities.push(c4);
        let r = routes(h.devices.iter().find(|d| d.name == "Lamp").unwrap());
        assert_eq!(r.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["Home Assistant → Hue", "Home Assistant → Control4 → Philips"]);
        assert!(r[0].first && !r[1].first);

        let dups = vec![Duplicate { a: 12, b: 3, reason: "same_state".into() }];
        let d = duplicate_in(&h, &dups, 2).unwrap();
        assert_eq!((d.keep, d.from, d.parts), (3, 12, false));
        assert_eq!(duplicate_in(&h, &dups, 1), None);
        // A fan and its light: the fan is kept whatever the ids.
        let parts = vec![Duplicate { a: 8, b: 13, reason: "parts".into() }];
        let d = duplicate_in(&h, &parts, 3).unwrap();
        assert_eq!((d.keep, d.from, d.parts), (13, 8, true));
        assert_eq!(room_mates(&h, 13).iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(), ["Bedside Lamp", "Blinds"]);
        assert_eq!(hidden(&h), [(9, "Old Plug".to_string())]);
    }

    #[test]
    fn a_fan_with_a_light_gets_both_controls() {
        let h = home();
        let fan = tile(h.devices.iter().find(|d| d.name == "Loft Fan").unwrap());
        assert_eq!((fan.status.as_str(), fan.on, fan.can_dim), ("on", true, false), "the fan has no slider");
        let light = fan.light.unwrap();
        assert_eq!((light.entity_id.as_str(), light.on, light.level, light.can_dim), ("light.loft_fan_light", true, Some(40), true));
        assert!(tile(h.devices.iter().find(|d| d.name == "Lamp").unwrap()).light.is_none());
    }

    #[test]
    fn house_choice_falls_back_to_the_first() {
        let h = home();
        assert_eq!(current_house(&h, Some(42)), 1);
        assert_eq!(current_house(&h, None), 1);
    }

    #[test]
    fn people_land_in_rooms_by_name_or_alias() {
        use arbitrator_api::PersonPresence;
        let mut h = home();
        let living = h.rooms.iter().position(|r| r.name == "Living Room").unwrap();
        h.rooms[living].aliases = vec!["Den".into()];
        let person = |name: Option<&str>, beacon: &str, room: Option<&str>| PersonPresence {
            beacon: beacon.into(),
            name: name.map(str::to_string),
            room: room.map(str::to_string),
            ..Default::default()
        };
        let presence = Presence {
            people: vec![
                person(Some("Sarah"), "3333-4444", Some("den")),
                person(Some("Enoch"), "1111-2222", Some("living room")),
                person(None, "5555-6666", Some("kitchen")),
                person(Some("Guest"), "7777-8888", Some("Attic")),
                person(Some("Away"), "9999-0000", None),
            ],
            ..Default::default()
        };
        let by_room = people_by_room(&h, &presence);
        let id = |n: &str| h.rooms.iter().find(|r| r.name == n).unwrap().id;
        assert_eq!(by_room[&id("Living Room")], ["Enoch", "Sarah"]);
        assert_eq!(by_room[&id("Kitchen")], ["5555-6666"]);
        assert_eq!(by_room.len(), 2, "a scanner room Arbitrator doesn't know lands nowhere");
        let order: Vec<String> = people_list(&presence).into_iter().map(person_label).collect();
        assert_eq!(order, ["Enoch", "Guest", "Sarah", "5555-6666", "Away"]);
    }

    #[test]
    fn person_room_resolves_house_and_room_by_name_or_alias() {
        use arbitrator_api::PersonPresence;
        let mut h = home();
        let living = h.rooms.iter().position(|r| r.name == "Living Room").unwrap();
        h.rooms[living].aliases = vec!["Den".into()];
        let living_id = h.rooms[living].id;
        let kitchen_id = h.rooms.iter().find(|r| r.name == "Kitchen").unwrap().id;
        let person = |name: Option<&str>, beacon: &str, room: Option<&str>| PersonPresence {
            beacon: beacon.into(),
            name: name.map(str::to_string),
            room: room.map(str::to_string),
            ..Default::default()
        };
        let presence = Presence {
            people: vec![
                person(Some("Sarah"), "3333-4444", Some("den")),
                person(Some("Enoch"), "1111-2222", Some("living room")),
                person(Some("Alex"), "2222-3333", Some("KITCHEN")),
                person(Some("Guest"), "7777-8888", Some("Attic")),
                person(Some("Away"), "9999-0000", None),
            ],
            ..Default::default()
        };
        assert_eq!(person_room(&h, &presence, "enoch"), Some((1, living_id)));
        assert_eq!(person_room(&h, &presence, "Sarah"), Some((1, living_id)));
        assert_eq!(person_room(&h, &presence, "  alex "), Some((1, kitchen_id)));
        assert_eq!(person_room(&h, &presence, "Guest"), None);
        assert_eq!(person_room(&h, &presence, "Away"), None);
        assert_eq!(person_room(&h, &presence, "Nobody"), None);
        assert_eq!(person_room(&h, &presence, ""), None);
        assert_eq!(person_room(&h, &presence, "   "), None);
    }
}
