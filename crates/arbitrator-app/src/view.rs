//! Turning a [`Home`] into what the screens show. Pure functions with no Slint
//! types, so they are tested headless and shared by every platform.
//!
//! Text is not built here: each tile carries a `status` code and numbers, and
//! the Slint side formats them with `@tr()` so they can be translated.

use arbitrator_api::{Device, Entity, Home};
use serde_json::Value;

/// The room id used for devices that have no room.
pub const NO_ROOM: i64 = 0;

#[derive(Debug, Clone, PartialEq)]
pub struct RoomView {
    pub id: i64,
    /// Empty for [`NO_ROOM`]; the UI shows a translated label.
    pub name: String,
    pub devices: usize,
    /// Devices that are on, open or unlocked.
    pub active: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FloorView {
    /// Empty for rooms on no floor.
    pub name: String,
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
    pub can_open_close: bool,
    pub can_lock: bool,
    pub can_run: bool,
    pub can_set_temp: bool,
    /// The light takes a hue (`set_color`).
    pub can_color: bool,
    /// The light takes a white temperature (`set_color_temp`); the range in
    /// kelvin the light reports.
    pub warmth: Option<(i32, i32)>,
}

/// The house to show: the chosen one if it exists, else the first.
pub fn current_house(home: &Home, chosen: Option<i64>) -> i64 {
    let first = home.houses.first().map(|h| h.id).unwrap_or(1);
    chosen.filter(|id| home.houses.iter().any(|h| h.id == *id)).unwrap_or(first)
}

fn visible(home: &Home) -> impl Iterator<Item = &Device> {
    home.devices.iter().filter(|d| !d.hidden)
}

/// Rooms of one house grouped by floor, in the server's floor order (by
/// level, then name). Rooms on no floor come after, then devices with no room.
pub fn floors(home: &Home, house: i64) -> Vec<FloorView> {
    let room_view = |id: i64, name: &str| {
        let tiles: Vec<Tile> = visible(home).filter(|d| d.room_id.unwrap_or(NO_ROOM) == id).map(tile).collect();
        RoomView { id, name: name.to_string(), devices: tiles.len(), active: tiles.iter().filter(|t| t.on).count() }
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

    let mut out: Vec<FloorView> = home
        .floors
        .iter()
        .filter(|f| f.house_id == house)
        .map(|f| FloorView { name: f.name.clone(), rooms: rooms_on(Some(f.id)) })
        .filter(|f| !f.rooms.is_empty())
        .collect();
    let mut loose = rooms_on(None);
    // Devices with no room belong to no house yet; show them with the first.
    let first_house = home.houses.first().map(|h| h.id).unwrap_or(1);
    if house == first_house && visible(home).any(|d| d.room_id.is_none()) {
        loose.push(room_view(NO_ROOM, ""));
    }
    if !loose.is_empty() {
        out.push(FloorView { name: String::new(), rooms: loose });
    }
    out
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
    let mut out: Vec<Tile> = visible(home).filter(|d| d.room_id.unwrap_or(NO_ROOM) == room).map(tile).collect();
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
    let can = |a: &str| d.entities.iter().any(|e| e.actions.iter().any(|x| x == a));
    let Some(e) = main_entity(d) else {
        t.status = "unknown".into();
        return t;
    };
    let raw = e.state.as_ref().map(|s| s.value.as_str()).unwrap_or("unknown");
    t.can_toggle = can("turn_on") && can("turn_off") && !matches!(e.domain.as_str(), "climate" | "scene" | "script");
    t.can_dim = can("set_brightness");
    t.can_open_close = can("open") && can("close");
    t.can_lock = can("lock") && can("unlock");
    t.can_set_temp = can("set_temperature");
    t.can_run = matches!(e.domain.as_str(), "scene" | "script") && can("turn_on");

    t.status = match (e.domain.as_str(), raw) {
        (_, "unavailable") => "unavailable",
        (_, "unknown") if !t.can_run => "unknown",
        ("scene" | "script", _) => "scene",
        ("climate", _) => "climate",
        ("cover", s @ ("open" | "closed" | "opening" | "closing")) => s,
        ("lock", s @ ("locked" | "unlocked")) => s,
        (_, s @ ("on" | "off")) => s,
        _ => "value",
    }
    .to_string();
    t.on = matches!(t.status.as_str(), "on" | "open" | "opening" | "unlocked")
        || (t.status == "climate" && !matches!(raw, "off" | "unavailable"));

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
        "cover" => t.level = num(e, "current_position").map(|p| p.round() as i32),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::home;

    #[test]
    fn rooms_group_by_floor_with_loose_rooms_last() {
        let h = home();
        let f = floors(&h, 1);
        let names: Vec<&str> = f.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Main", "Upstairs", ""]);
        assert_eq!(f[0].rooms.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Kitchen", "Living Room"]);
        let living = &f[0].rooms[1];
        assert_eq!((living.devices, living.active), (4, 2), "hidden devices are left out; heating counts as active");
        assert_eq!(f[2].rooms.last().unwrap().id, NO_ROOM);
        assert_eq!(current_room(&f, None), Some(f[0].rooms[0].id));
        assert_eq!(current_room(&f, Some(999)), Some(f[0].rooms[0].id));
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
    }

    #[test]
    fn house_choice_falls_back_to_the_first() {
        let h = home();
        assert_eq!(current_house(&h, Some(42)), 1);
        assert_eq!(current_house(&h, None), 1);
    }
}
