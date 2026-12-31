//! Turning a [`Home`] into what the screens show. Pure functions with no Slint
//! types, so they are tested headless and shared by every platform.
//!
//! Text is not built here: each tile carries a `status` code and numbers, and
//! the Slint side formats them with `@tr()` so they can be translated.

use std::collections::HashMap;

use arbitrator_api::{
    room_key, ActionRequest, AutomationAction, AutomationCondition, AutomationSpec, AutomationTrigger, Device, Duplicate, Entity,
    HaPerson, Home, PersonPresence, Presence, RoomRule, ScannerStatus,
};
use serde_json::Value;

/// The room id used for devices that have no room.
pub const NO_ROOM: i64 = 0;
/// Home Assistant automations, wherever they are. They are rules, not
/// devices, so they get their own list rather than a room.
pub const AUTOMATIONS: i64 = -1;
/// Scripts and scenes that are in no room, on the Automations page too.
pub const ROUTINES: i64 = -2;

/// The room id a device is listed under: its room, or [`AUTOMATIONS`],
/// [`ROUTINES`] or [`NO_ROOM`]. A scene or script placed in a room ("Movie
/// Time") stays in that room.
pub fn group(d: &Device) -> i64 {
    match (d.kind.as_str(), d.room_id) {
        ("automation", _) => AUTOMATIONS,
        (_, Some(room)) => room,
        ("script" | "scene", None) => ROUTINES,
        (_, None) => NO_ROOM,
    }
}

/// On the Automations page rather than in a room.
pub fn is_routines(room: i64) -> bool {
    matches!(room, AUTOMATIONS | ROUTINES)
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoomView {
    pub id: i64,
    /// Empty for [`NO_ROOM`]; the UI shows a translated label for it.
    pub name: String,
    pub devices: usize,
    /// Devices that are on, open or unlocked.
    pub active: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FloorView {
    /// `None` for rooms on no floor.
    pub id: Option<i64>,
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
    /// The action of the tile's percent slider when it isn't a dimmer:
    /// `set_speed` (fan), `set_position` (blinds) or `set_volume` (media).
    /// `level` holds the value. Empty for none.
    pub slider: String,
    /// A fan with a few set speeds (Low, Medium, High): how many. The tile
    /// shows one button per speed instead of a slider. 0: any speed.
    pub speeds: i32,
    /// Which of those speeds it runs at, 1 to `speeds`; 0 when off.
    pub speed: i32,
    /// Thermostat setpoint limits and step, from the entity's controls.
    pub temp_min: f32,
    pub temp_max: f32,
    pub temp_step: f32,
    /// How many controls the device menu shows beyond the tile's own.
    pub more: usize,
}

impl Tile {
    /// Nothing on it to press or drag: shown as one line, after the tiles.
    pub fn reading(&self) -> bool {
        let covers = self.show_open || self.show_close || self.show_stop;
        let acts = self.can_toggle || self.can_dim || self.can_lock || self.can_run || self.can_set_temp || covers;
        !acts && self.slider.is_empty() && self.light.is_none()
    }

    /// Show what the person just asked for, until the server says how it
    /// went, so a switch or slider stays where they left it.
    pub fn ask(&mut self, req: &ActionRequest) {
        let percent = req.value.map(|v| v.round() as i32);
        if let Some(l) = self.light.as_mut().filter(|l| req.entity_id.as_deref() == Some(l.entity_id.as_str())) {
            match req.action.as_str() {
                "turn_on" => l.on = true,
                "turn_off" => (l.on, l.level) = (false, None),
                "set_brightness" => (l.on, l.level) = (true, percent),
                _ => {}
            }
            return;
        }
        match req.action.as_str() {
            "turn_on" => self.on = true,
            "turn_off" => {
                self.on = false;
                self.speed = 0;
                if self.can_dim {
                    self.level = None;
                }
            }
            "set_brightness" => (self.on, self.level) = (true, percent),
            "set_speed" => {
                (self.on, self.level) = (true, percent);
                if self.speeds > 0 {
                    self.speed = speed_of(req.value.unwrap_or_default(), self.speeds);
                }
            }
            "set_position" | "set_volume" => self.level = percent,
            "set_temperature" => self.target = req.value.map(|v| v as f32),
            _ => {}
        }
        if self.status == "on" || self.status == "off" {
            self.status = if self.on { "on" } else { "off" }.into();
        }
    }
}

/// Puts text on a TV's screen.
pub const SHOW_MESSAGE: &str = "show_message";

/// The part of a device that shows messages on its screen, if it has one.
pub fn message_screen(d: &Device) -> Option<&Entity> {
    d.entities.iter().find(|e| e.actions.iter().any(|a| a == SHOW_MESSAGE))
}

/// Whether a TV or player is on, whatever it is doing.
pub fn is_running(e: &Entity) -> bool {
    e.state.as_ref().is_some_and(|s| !["off", "standby", "unavailable", "unknown"].contains(&s.value.as_str()))
}

/// A room's lights as one: its main switch. Which lights those are is the
/// server's `Room::lights`, the same ones "turn off the lights" switches.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RoomLight {
    /// How many there are, leaving out any that don't respond.
    pub lights: usize,
    pub on: usize,
    /// Brightness in percent, averaged over those on that dim.
    pub level: Option<i32>,
    pub can_dim: bool,
    /// None of them responds.
    pub unavailable: bool,
}

/// The lights of a room that count, each with its device.
fn lights_of(home: &Home, room: i64) -> impl Iterator<Item = (&Device, &Entity)> {
    home.rooms.iter().filter(move |r| r.id == room).flat_map(|r| &r.lights).filter_map(|l| {
        let d = home.devices.iter().find(|d| d.id == l.device_id)?;
        Some((d, d.entities.iter().find(|e| e.id == l.entity_id)?))
    })
}

fn is_on(e: &Entity) -> bool {
    e.state.as_ref().is_some_and(|s| s.value == "on")
}

fn dims(e: &Entity) -> bool {
    e.actions.iter().any(|a| a == "set_brightness")
}

/// The room whose main switch works this device's light.
pub fn room_of_light(home: &Home, device: i64) -> Option<i64> {
    home.rooms.iter().find(|r| r.lights.iter().any(|l| l.device_id == device)).map(|r| r.id)
}

/// What a request for all of a room's lights asks of one of them, or `None`
/// when it leaves that one alone. Dimming takes the ones that are on, and all
/// of them when none is: turning one down never turns another on. The server
/// decides the same way.
pub fn light_request(home: &Home, room: i64, device: i64, req: &ActionRequest) -> Option<ActionRequest> {
    let (_, e) = lights_of(home, room).find(|(d, _)| d.id == device)?;
    if req.action == "set_brightness" {
        let any_on = lights_of(home, room).any(|(_, e)| dims(e) && is_on(e));
        if !dims(e) || (any_on && !is_on(e)) {
            return None;
        }
    }
    Some(ActionRequest { entity_id: Some(e.id.clone()), ..req.clone() })
}

/// The room's main switch, or `None` for a room without lights (or a server
/// that doesn't say which they are). `asked` is what a device was last asked,
/// shown as done until the server answers.
pub fn room_light(home: &Home, room: i64, asked: impl Fn(i64) -> Option<ActionRequest>) -> Option<RoomLight> {
    let mut out = RoomLight::default();
    let mut any = false;
    let mut levels = Vec::new();
    for (d, e) in lights_of(home, room) {
        any = true;
        out.can_dim |= dims(e);
        if e.state.as_ref().is_some_and(|s| s.value == "unavailable") {
            continue;
        }
        let mut on = is_on(e);
        let mut level = num(e, "brightness").map(|b| (b / 255.0 * 100.0).round() as i32);
        let mine = |r: &ActionRequest| match &r.entity_id {
            Some(id) => *id == e.id,
            None => main_entity(d).is_some_and(|m| m.id == e.id),
        };
        if let Some(req) = asked(d.id).filter(mine) {
            match req.action.as_str() {
                "turn_on" => on = true,
                "turn_off" => on = false,
                "set_brightness" => (on, level) = (true, req.value.map(|v| v.round() as i32)),
                _ => {}
            }
        }
        out.lights += 1;
        if on {
            out.on += 1;
            levels.extend(level.filter(|_| dims(e)));
        }
    }
    out.unavailable = out.lights == 0;
    if !levels.is_empty() {
        out.level = Some((levels.iter().sum::<i32>() as f64 / levels.len() as f64).round() as i32);
    }
    any.then_some(out)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PartLight {
    pub entity_id: String,
    pub on: bool,
    pub level: Option<i32>,
    pub can_dim: bool,
    /// Hold to dim: the device's buttons that start the light ramping bright
    /// to dim and back, and stop it (a Bond fan remote). Both or neither.
    pub hold: Option<(String, String)>,
    /// The device's button that steps the light to its next white.
    pub white: Option<String>,
}

/// A light built into a device of another kind (a ceiling fan's light),
/// for the tile's light row.
fn part_light_view(d: &Device) -> Option<PartLight> {
    part_light(d).map(|l| {
        let on = is_on(l);
        PartLight {
            entity_id: l.id.clone(),
            on,
            level: num(l, "brightness").filter(|_| on).map(|b| (b / 255.0 * 100.0).round() as i32),
            can_dim: dims(l),
            hold: button_for(d, "start_dimming").zip(button_for(d, "stop_dimming")),
            white: button_for(d, "cycle_white"),
        }
    })
}

/// The device's first button entity that does `action`.
fn button_for(d: &Device, action: &str) -> Option<String> {
    d.entities
        .iter()
        .find(|b| b.domain == "button" && b.actions.iter().any(|a| a == action))
        .filter(|b| b.state.as_ref().is_none_or(|s| s.value != "unavailable"))
        .map(|b| b.id.clone())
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
        ("media_player", "playing") => "playing",
        ("media_player", "paused") => "paused",
        ("media_player", "idle" | "buffering") => "on",
        ("media_player", "standby") => "off",
        (_, "on") => "on",
        (_, "off") => "off",
        _ => "value",
    };
    let active = matches!(status, "on" | "open" | "opening" | "unlocked" | "playing" | "paused")
        || (status == "climate" && !matches!(raw, "off" | "unavailable"));
    (status, active)
}

fn is_active(d: &Device) -> bool {
    main_entity(d).is_some_and(|e| status_and_active(e).1)
}

/// Rooms of one house grouped by floor, top floor first (highest level, as
/// people picture a house; floors with no level after, in the server's
/// order). Rooms on no floor come after, then devices with no room.
/// Automations, and scripts and scenes in no room, have a page of their own.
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

    let mut house_floors: Vec<&arbitrator_api::Floor> = home.floors.iter().filter(|f| f.house_id == house).collect();
    house_floors.sort_by_key(|f| (f.level.is_none(), std::cmp::Reverse(f.level.unwrap_or(0))));
    let mut out: Vec<FloorView> = house_floors
        .into_iter()
        .map(|f| FloorView { id: Some(f.id), name: f.name.clone(), rooms: rooms_on(Some(f.id)) })
        .filter(|f| !f.rooms.is_empty())
        .collect();
    let mut loose = rooms_on(None);
    // Devices with no room belong to no house yet; show them with the first.
    let first_house = home.houses.first().map(|h| h.id).unwrap_or(1);
    if house == first_house && counts.get(&NO_ROOM).is_some_and(|c| c.0 > 0) {
        loose.push(room_view(NO_ROOM, ""));
    }
    if !loose.is_empty() {
        out.push(FloorView { id: None, name: String::new(), rooms: loose });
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

/// One room a device can move to, for "Move to room" in the device menu.
#[derive(Debug, Clone, PartialEq)]
pub struct MoveChoice {
    pub id: i64,
    pub name: String,
    /// Its floor's name, empty when it is on none.
    pub floor: String,
}

/// The rooms a device can move to: the other rooms of its house (or of
/// `house` when it is in no room yet), top floor first like the room menu,
/// then by name, rooms on no floor last.
pub fn move_choices(home: &Home, device: i64, house: Option<i64>) -> Vec<MoveChoice> {
    let Some(d) = home.devices.iter().find(|d| d.id == device) else { return Vec::new() };
    let current = d.room_id.and_then(|id| home.rooms.iter().find(|r| r.id == id));
    let Some(house) = current.map(|r| r.house_id).or(house).or_else(|| home.houses.first().map(|h| h.id)) else {
        return Vec::new();
    };
    let order = floor_order(home, house);
    // Top floor first; no floor after every floor.
    let rank = |f: Option<i64>| match f.and_then(|f| order.iter().position(|o| o.id == f)) {
        Some(i) => order.len() - 1 - i,
        None => order.len(),
    };
    let mut rooms: Vec<&arbitrator_api::Room> =
        home.rooms.iter().filter(|r| r.house_id == house && Some(r.id) != d.room_id).collect();
    rooms.sort_by_cached_key(|r| (rank(r.floor_id), r.name.to_lowercase()));
    rooms
        .into_iter()
        .map(|r| MoveChoice {
            id: r.id,
            name: r.name.clone(),
            floor: r.floor_id.and_then(|f| order.iter().find(|o| o.id == f)).map(|f| f.name.clone()).unwrap_or_default(),
        })
        .collect()
}

/// One floor as the room menu lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct FloorChoice {
    pub id: i64,
    pub name: String,
    /// The floor the room is on now.
    pub current: bool,
}

/// Every floor of `room`'s house, top floor first (how people picture a
/// house), marking the one the room is on. Empty when the room is unknown.
pub fn floor_choices(home: &Home, room: i64) -> Vec<FloorChoice> {
    let Some(r) = home.rooms.iter().find(|r| r.id == room) else { return Vec::new() };
    floor_order(home, r.house_id)
        .iter()
        .rev()
        .map(|f| FloorChoice { id: f.id, name: f.name.clone(), current: r.floor_id == Some(f.id) })
        .collect()
}

/// One floor on the Floors and stairs page.
#[derive(Debug, Clone, PartialEq)]
pub struct FloorRow {
    pub id: i64,
    pub name: String,
    /// The rooms on it, by name.
    pub rooms: Vec<String>,
    /// The floor right above, whose stairs `height_m` measures. `None` on top.
    pub above: Option<String>,
    /// Metres up to the floor above, when measured or typed in.
    pub height_m: Option<f64>,
}

/// Every floor of a house, top floor first.
pub fn floor_rows(home: &Home, house: i64) -> Vec<FloorRow> {
    let order = floor_order(home, house);
    order
        .iter()
        .enumerate()
        .rev()
        .map(|(i, f)| {
            let mut rooms: Vec<String> = home.rooms.iter().filter(|r| r.floor_id == Some(f.id)).map(|r| r.name.clone()).collect();
            rooms.sort_by_key(|n| n.to_lowercase());
            FloorRow { id: f.id, name: f.name.clone(), rooms, above: order.get(i + 1).map(|a| a.name.clone()), height_m: f.height_m }
        })
        .collect()
}

/// Returned by [`parse_height`] when text is not a valid floor height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadHeight;

/// A floor height as typed: metres, with a comma or a point, an optional
/// "m". `Ok(None)` for an empty box (forget the height); `Err` for anything
/// that isn't a sensible height.
pub fn parse_height(text: &str) -> Result<Option<f64>, BadHeight> {
    let t = text.trim().trim_end_matches('m').trim().replace(',', ".");
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<f64>() {
        Ok(h) if arbitrator_api::FLOOR_HEIGHT_M.contains(&h) => Ok(Some(h)),
        _ => Err(BadHeight),
    }
}

/// A height for the box and labels: "2.43".
pub fn height_text(h: f64) -> String {
    format!("{h:.2}")
}

/// A house's floors from the bottom up: by level (floors with no level
/// last), then the server's order.
fn floor_order(home: &Home, house: i64) -> Vec<&arbitrator_api::Floor> {
    let mut floors: Vec<&arbitrator_api::Floor> = home.floors.iter().filter(|f| f.house_id == house).collect();
    floors.sort_by_key(|f| (f.level.is_none(), f.level.unwrap_or(0)));
    floors
}

/// The level changes that put `floor` at row `row` of [`floor_rows`]
/// (top floor first), as a drag and drop leaves it. Every floor of the house
/// gets a distinct level, ground (0) being the lowest floor that was at 0 or
/// above, so presence can tell up from down even when the source never said.
/// Returns `(floor id, new level)` for the floors whose level changes; empty
/// when it is already there.
pub fn place_floor(home: &Home, floor: i64, row: usize) -> Vec<(i64, i64)> {
    let Some(f) = home.floors.iter().find(|f| f.id == floor) else { return Vec::new() };
    let mut order: Vec<(i64, Option<i64>)> = floor_order(home, f.house_id).iter().map(|f| (f.id, f.level)).collect();
    let Some(i) = order.iter().position(|(id, _)| *id == floor) else { return Vec::new() };
    let j = (order.len() - 1).saturating_sub(row);
    if j == i {
        return Vec::new();
    }
    let below_ground = order.iter().filter(|(_, l)| l.is_some_and(|l| l < 0)).count() as i64;
    let old: HashMap<i64, Option<i64>> = order.iter().copied().collect();
    let moved = order.remove(i);
    order.insert(j, moved);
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
    out.sort_by_key(|t| (t.reading(), t.name.to_lowercase()));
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
        t.light = part_light_view(d);
    }
    let raw = e.state.as_ref().map(|s| s.value.as_str()).unwrap_or("unknown");
    t.can_toggle = can("turn_on") && can("turn_off") && !matches!(e.domain.as_str(), "climate" | "scene" | "script");
    t.can_dim = can("set_brightness");
    t.can_lock = can("lock") && can("unlock");
    t.can_set_temp = can("set_temperature");
    t.slider = match e.domain.as_str() {
        "fan" if can("set_speed") => "set_speed",
        "cover" if can("set_position") => "set_position",
        "media_player" if can("set_volume") => "set_volume",
        _ => "",
    }
    .into();
    let temps = e.controls.ranges.get("set_temperature");
    t.temp_min = temps.map(|r| r.min as f32).unwrap_or(-100.0);
    t.temp_max = temps.map(|r| r.max as f32).unwrap_or(100.0);
    t.temp_step = temps.and_then(|r| r.step).map(|s| s as f32).unwrap_or(0.5);
    t.more = controls(d)
        .iter()
        .filter(|r| r.part || (r.action != t.slider && !(r.action == "set_temperature" && t.can_set_temp)))
        .count();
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
        "fan" => {
            t.level = num(e, "percentage").filter(|_| t.on).map(|p| p.round() as i32);
            if can("set_speed") {
                t.speeds = fan_speeds(e);
                t.speed = t.level.filter(|_| t.speeds > 0).map(|p| speed_of(p as f64, t.speeds)).unwrap_or(0);
            }
        }
        "media_player" => {
            t.level = num(e, "volume_level").map(|v| (v * 100.0).round() as i32);
            t.value = e
                .state
                .as_ref()
                .and_then(|s| s.attributes.get("media_title").or_else(|| s.attributes.get("source")))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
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

/// Most speeds a fan can have for the app to show one button each.
const MAX_SPEED_BUTTONS: i32 = 6;

/// How many set speeds a fan has, from its `set_speed` step (a fan with
/// three speeds steps by 33.33 percent). 0 for any speed, or too many to
/// show as buttons.
pub fn fan_speeds(e: &Entity) -> i32 {
    let Some(step) = e.controls.ranges.get("set_speed").and_then(|r| r.step).filter(|s| *s > 0.0) else { return 0 };
    let n = (100.0 / step).round() as i32;
    if (2..=MAX_SPEED_BUTTONS).contains(&n) {
        n
    } else {
        0
    }
}

/// The speed (1 to `speeds`) nearest a percentage; 0 when stopped.
pub fn speed_of(percent: f64, speeds: i32) -> i32 {
    if percent <= 0.0 {
        return 0;
    }
    ((percent * speeds as f64 / 100.0).round() as i32).clamp(1, speeds)
}

/// The percentage to send for speed `n` of `speeds`, rounded down: Home
/// Assistant rounds a percent up to the next speed, so 67 of 3 is High.
/// Must match `SpeedButtons` in widgets.slint.
pub fn speed_percent(n: i32, speeds: i32) -> f64 {
    (n as f64 * 100.0 / speeds.max(1) as f64).floor()
}

/// One control in the device menu, for any action the main entity offers
/// beyond what its tile shows. Built from the entity's actions and controls,
/// so a new kind of choice from the server shows up without app changes.
#[derive(Debug, Clone, PartialEq)]
pub struct ControlRow {
    pub entity_id: String,
    pub action: String,
    pub kind: ControlKind,
    /// For a light built into a device of another kind (a ceiling fan's
    /// light), not the device itself.
    pub part: bool,
}

impl ControlRow {
    /// Like [`Tile::ask`], for this control in the device menu.
    pub fn ask(&mut self, req: &ActionRequest) {
        let mine = req.entity_id.as_ref().map_or(!self.part, |e| *e == self.entity_id);
        if !mine || self.action != req.action {
            return;
        }
        match &mut self.kind {
            ControlKind::Slider { value, .. } => *value = req.value,
            ControlKind::Toggle { on } => *on = req.value.is_some_and(|v| v != 0.0),
            ControlKind::Choice { current, .. } => *current = req.option.clone(),
            ControlKind::Speeds { count, current } => *current = speed_of(req.value.unwrap_or_default(), *count),
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ControlKind {
    /// Pick one of `options` (the source's words); `current` is the one in use.
    Choice { options: Vec<String>, current: Option<String> },
    /// A value between `min` and `max`, moving by `step` (0: any).
    Slider { value: Option<f64>, min: f64, max: f64, step: f64, unit: &'static str },
    /// On or off.
    Toggle { on: bool },
    /// Previous, play or pause, next: whichever the entity has.
    Transport { previous: bool, play_pause: bool, next: bool, playing: bool },
    /// Buttons of the device's own (a remote's extra commands, like a Bond
    /// fan's Start dimmer): (entity id, action, label), each pressed on its own.
    Buttons { buttons: Vec<(String, String, String)> },
    /// A fan's set speeds, one button each; `current` 1 to `count`, 0 off.
    Speeds { count: i32, current: i32 },
    /// The source only assumes whether it's on (a Bond light); `on` is that
    /// assumption, which the person can flip when it's backwards. Nothing is
    /// sent to the device.
    Believed { on: bool },
    /// White light from `warm` to `cool` kelvin (`set_color_temp`).
    Warmth { warm: i32, cool: i32 },
    /// Any hue (`set_color`), and whites (`set_color_temp`) if it has them.
    Color { whites: Option<(i32, i32)> },
}

fn text<'a>(e: &'a Entity, key: &str) -> Option<&'a str> {
    e.state.as_ref()?.attributes.get(key).and_then(Value::as_str)
}

fn flag(e: &Entity, key: &str) -> bool {
    e.state.as_ref().and_then(|s| s.attributes.get(key)).and_then(Value::as_bool).unwrap_or(false)
}

/// The attribute that holds an option action's current choice. The state
/// value itself for a thermostat's mode.
fn current_choice(e: &Entity, action: &str) -> Option<String> {
    let key = match action {
        "set_mode" => return e.state.as_ref().map(|s| s.value.clone()),
        "set_preset" => "preset_mode",
        "set_direction" => "direction",
        "set_fan_mode" => "fan_mode",
        "set_swing_mode" => "swing_mode",
        "set_effect" => "effect",
        "select_source" => "source",
        "set_sound_mode" => "sound_mode",
        _ => return None,
    };
    text(e, key).map(str::to_string)
}

/// The controls for the device menu, in a steady order: what the device
/// does first (speed, position, mode), then the finer settings.
pub fn controls(d: &Device) -> Vec<ControlRow> {
    let Some(e) = main_entity(d) else { return vec![] };
    let can = |a: &str| e.actions.iter().any(|x| x == a);
    let row = |action: &str, kind: ControlKind| ControlRow { entity_id: e.id.clone(), action: action.into(), kind, part: false };
    let range = |action: &str, min: f64, max: f64, step: f64| {
        e.controls.ranges.get(action).map(|r| (r.min, r.max, r.step.unwrap_or(step))).unwrap_or((min, max, step))
    };
    let slider = |action: &str, value: Option<f64>, (min, max, step): (f64, f64, f64), unit: &'static str| {
        row(action, ControlKind::Slider { value, min, max, step, unit })
    };
    let mut out = Vec::new();
    for action in ["set_speed", "set_position", "set_tilt", "set_temperature", "set_humidity", "set_volume"] {
        if !can(action) {
            continue;
        }
        out.push(match action {
            "set_speed" if fan_speeds(e) > 0 => {
                let count = fan_speeds(e);
                let on = e.state.as_ref().is_some_and(|s| s.value == "on");
                let current = num(e, "percentage").filter(|_| on).map(|p| speed_of(p, count)).unwrap_or(0);
                row(action, ControlKind::Speeds { count, current })
            }
            "set_speed" => slider(action, num(e, "percentage"), range(action, 0.0, 100.0, 1.0), "%"),
            "set_position" => slider(action, num(e, "current_position"), (0.0, 100.0, 1.0), "%"),
            "set_tilt" => slider(action, num(e, "current_tilt_position"), (0.0, 100.0, 1.0), "%"),
            "set_temperature" => slider(action, num(e, "temperature"), range(action, 7.0, 35.0, 0.5), "°"),
            "set_humidity" => slider(action, num(e, "humidity"), range(action, 0.0, 100.0, 1.0), "%"),
            _ => slider(action, num(e, "volume_level").map(|v| v * 100.0), (0.0, 100.0, 1.0), "%"),
        });
    }
    if can("play_pause") || can("next") || can("previous") {
        let playing = e.state.as_ref().is_some_and(|s| s.value == "playing");
        out.push(row(
            "play_pause",
            ControlKind::Transport { previous: can("previous"), play_pause: can("play_pause"), next: can("next"), playing },
        ));
    }
    for action in [
        "set_mode",
        "set_preset",
        "set_fan_mode",
        "set_swing_mode",
        "set_direction",
        "set_effect",
        "select_source",
        "set_sound_mode",
    ] {
        let options = e.controls.options_for(action);
        if can(action) && !options.is_empty() {
            out.push(row(action, ControlKind::Choice { options: options.to_vec(), current: current_choice(e, action) }));
        }
    }
    if can("oscillate") {
        out.push(row("oscillate", ControlKind::Toggle { on: flag(e, "oscillating") }));
    }
    if can("mute") {
        out.push(row("mute", ControlKind::Toggle { on: flag(e, "is_volume_muted") }));
    }
    if can("set_believed_on") {
        out.push(row("set_believed_on", ControlKind::Believed { on: e.state.as_ref().is_some_and(|s| s.value == "on") }));
    }
    // Covers and locks keep their buttons out of the menu: a garage opener's
    // "Toggle door" must not sit one careless tap away. Buttons the tile's
    // light row already works (hold to dim, next white) aren't repeated.
    let secure = matches!(d.kind.as_str(), "cover" | "lock");
    let light = if e.domain == "light" { None } else { part_light_view(d) };
    let handled: Vec<String> = light
        .iter()
        .flat_map(|l| l.hold.iter().flat_map(|(a, b)| [a.clone(), b.clone()]).chain(l.white.clone()))
        .collect();
    const BUTTON_ACTIONS: [&str; 4] = ["press", "start_dimming", "stop_dimming", "cycle_white"];
    let buttons: Vec<(String, String, String)> = d
        .entities
        .iter()
        .filter(|_| !secure)
        .filter(|b| b.domain == "button" && !handled.contains(&b.id))
        .filter(|b| b.state.as_ref().is_none_or(|s| s.value != "unavailable"))
        .filter_map(|b| {
            let action = b.actions.iter().find(|a| BUTTON_ACTIONS.contains(&a.as_str()))?;
            Some((b.id.clone(), action.clone(), button_label(&b.name, &[&d.name, &e.name])))
        })
        .collect();
    if !buttons.is_empty() {
        out.push(ControlRow { entity_id: String::new(), action: "press".into(), kind: ControlKind::Buttons { buttons }, part: false });
    }
    if e.domain != "light" {
        if let Some(l) = part_light(d) {
            out.extend(light_rows(l).into_iter().map(|mut r| {
                r.part = true;
                r
            }));
        }
    }
    out
}

/// A button's name without the device name in front: "Bedroom fan Start
/// dimmer" on the "Bedroom fan" reads "Start dimmer".
fn button_label(name: &str, prefixes: &[&str]) -> String {
    for p in prefixes {
        let p = p.trim();
        if p.is_empty() || name.len() <= p.len() {
            continue;
        }
        if name.get(..p.len()).is_some_and(|head| head.eq_ignore_ascii_case(p)) {
            let rest = name[p.len()..].trim_start();
            if !rest.is_empty() {
                let mut c: Vec<char> = rest.chars().collect();
                c[0] = c[0].to_uppercase().next().unwrap_or(c[0]);
                return c.into_iter().collect();
            }
        }
    }
    name.to_string()
}

/// The light built into a device of another kind, as the tile's light row
/// picks it: one that turns on and isn't unavailable.
fn part_light(d: &Device) -> Option<&Entity> {
    d.entities
        .iter()
        .filter(|l| l.domain == "light" && l.actions.iter().any(|a| a == "turn_on"))
        .find(|l| l.state.as_ref().is_none_or(|s| s.value != "unavailable"))
}

/// What the color wheel shows for one light of a device.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LightColor {
    /// (hue in degrees, saturation in percent) it shows now, if it says so.
    pub now: Option<(f64, f64)>,
    /// Its whites, warmest and coolest in kelvin.
    pub whites: Option<(i32, i32)>,
}

/// `entity` empty means the light the device's tile is for. `None` when that
/// light takes no color. `asked` is what the device was just asked.
pub fn light_color(d: &Device, entity: &str, asked: Option<&ActionRequest>) -> Option<LightColor> {
    let l = if entity.is_empty() { main_entity(d) } else { d.entities.iter().find(|e| e.id == entity) }?;
    let whites = light_rows(l).into_iter().find_map(|r| match r.kind {
        ControlKind::Color { whites } => Some(whites),
        _ => None,
    })?;
    let reported = || {
        let hs = l.state.as_ref()?.attributes.get("hs_color")?.as_array()?;
        Some((hs.first()?.as_f64()?, hs.get(1)?.as_f64()?))
    };
    let asked = asked
        .filter(|r| r.action == "set_color" && r.entity_id.as_deref().unwrap_or_default() == entity)
        .and_then(|r| Some((r.value?, r.saturation.unwrap_or(100.0))));
    Some(LightColor { now: asked.or_else(reported), whites })
}

/// A light's white, color and effect controls. A fan's light has no tile of
/// its own for them, so they go in the device menu.
fn light_rows(l: &Entity) -> Vec<ControlRow> {
    let can = |a: &str| l.actions.iter().any(|x| x == a);
    let row = |action: &str, kind: ControlKind| ControlRow { entity_id: l.id.clone(), action: action.into(), kind, part: false };
    let modes: Vec<&str> = l
        .state
        .as_ref()
        .and_then(|s| s.attributes.get("supported_color_modes"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut out = Vec::new();
    let whites = (can("set_color_temp") && modes.iter().any(|m| matches!(*m, "color_temp" | "rgbww"))).then(|| {
        let r = l.controls.ranges.get("set_color_temp");
        let warm = r.map(|r| r.min).or_else(|| num(l, "min_color_temp_kelvin")).unwrap_or(2700.0) as i32;
        let cool = r.map(|r| r.max).or_else(|| num(l, "max_color_temp_kelvin")).unwrap_or(6500.0) as i32;
        (warm.min(cool), cool.max(warm))
    });
    if can("set_color") && modes.iter().any(|m| matches!(*m, "hs" | "xy" | "rgb" | "rgbw" | "rgbww")) {
        out.push(row("set_color", ControlKind::Color { whites }));
    } else if let Some((warm, cool)) = whites {
        out.push(row("set_color_temp", ControlKind::Warmth { warm, cool }));
    }
    if can("set_believed_on") {
        out.push(row("set_believed_on", ControlKind::Believed { on: l.state.as_ref().is_some_and(|s| s.value == "on") }));
    }
    let effects = l.controls.options_for("set_effect");
    if can("set_effect") && !effects.is_empty() {
        out.push(row("set_effect", ControlKind::Choice { options: effects.to_vec(), current: current_choice(l, "set_effect") }));
    }
    out
}

/// A source's option word as a label, when the app has no translation for
/// it: `heat_cool` reads "Heat cool", `Spotify` stays as it is.
pub fn pretty_option(word: &str) -> String {
    if !word.chars().all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit()) {
        return word.to_string();
    }
    let mut c: Vec<char> = word.replace('_', " ").chars().collect();
    if let Some(f) = c.first_mut() {
        *f = f.to_ascii_uppercase();
    }
    c.into_iter().collect()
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

/// Every suggested duplicate. By default the older device is kept (it
/// usually holds the route the home was set up with), or the fan when it is
/// a fan and its light. The person can pick the other name.
pub fn duplicates(home: &Home, dups: &[Duplicate]) -> Vec<DupView> {
    dups.iter().filter_map(|p| duplicate(home, p).map(|(_, d)| d)).collect()
}

/// The first suggested duplicate in this room.
pub fn duplicate_in(home: &Home, dups: &[Duplicate], room: i64) -> Option<DupView> {
    dups.iter().filter_map(|p| duplicate(home, p)).find(|(r, _)| *r == room).map(|(_, d)| d)
}

/// The question one suggestion asks, with the room it belongs to. `None`
/// when a device of it is hidden or gone.
fn duplicate(home: &Home, p: &Duplicate) -> Option<(i64, DupView)> {
    let find = |id: i64| visible(home).find(|d| d.id == id);
    let (a, b) = (find(p.a)?, find(p.b)?);
    let parts = p.reason == "parts";
    let a_first = if parts { a.kind == "fan" } else { a.id < b.id };
    let (keep, from) = if a_first { (a, b) } else { (b, a) };
    let view = DupView { keep: keep.id, keep_name: keep.name.clone(), from: from.id, from_name: from.name.clone(), parts };
    Some((group(a), view))
}

/// How many automations are switched on and off.
pub fn automation_counts(home: &Home) -> (usize, usize) {
    let (on, off): (Vec<bool>, Vec<bool>) =
        visible(home).filter(|d| group(d) == AUTOMATIONS).map(|d| tile(d).on).partition(|on| *on);
    (on.len(), off.len())
}

/// The other visible devices in a device's room that are compatible for
/// "Combine with" in the device menu. Excludes routines (automations, scripts,
/// scenes), sensors, and incompatible device kinds.
pub fn room_mates(home: &Home, device: i64) -> Vec<(i64, String)> {
    let Some(dev) = home.devices.iter().find(|d| d.id == device) else { return vec![] };
    let grp = group(dev);
    if is_routines(grp) || !arbitrator_api::is_combinable_kind(&dev.kind) {
        return vec![];
    }
    let mut out: Vec<(i64, String)> = visible(home)
        .filter(|d| {
            d.id != dev.id
                && group(d) == grp
                && d.room_id == dev.room_id
                && arbitrator_api::can_combine_kinds(&dev.kind, &d.kind)
        })
        .map(|d| (d.id, d.name.clone()))
        .collect();
    out.sort_by_key(|(_, n)| n.to_lowercase());
    out
}

/// The Arbitrator room a scanner's room name means, by name or alias.
pub fn match_room(home: &Home, name: &str) -> Option<i64> {
    home.room_named(name).map(|r| r.id)
}

/// What the app calls the room of a scanner, or else the scanner's own name.
pub fn scanner_name<'a>(home: &'a Home, name: &'a str) -> &'a str {
    let id = match_room(home, name);
    home.rooms.iter().find(|r| Some(r.id) == id).map_or(name, |r| r.name.as_str())
}

/// The scanners reporting for `room`, under its name or an alias.
pub fn room_scanners<'a>(home: &Home, p: &'a Presence, room: i64) -> Vec<&'a ScannerStatus> {
    p.scanners.iter().filter(|s| match_room(home, &s.room) == Some(room)).collect()
}

/// Scanner rows in an order that never depends on their readings, so a row
/// stays put across live updates: top floor first like the sidebar, then by
/// the scanner's room name. Rooms on no floor come after every floor, and
/// names that match no app room come last.
pub fn scanner_order<'a, T>(home: Option<&Home>, rows: &'a [T], room: impl Fn(&T) -> &str) -> Vec<&'a T> {
    let place = |name: &str| {
        let room = home.and_then(|h| h.room_named(name).map(|r| (h, r)));
        let Some((home, room)) = room else { return (true, 0, true, true, std::cmp::Reverse(0), 0) };
        let house = home.houses.iter().position(|h| h.id == room.house_id).unwrap_or(home.houses.len());
        let floor = room.floor_id.and_then(|id| home.floors.iter().enumerate().find(|(_, f)| f.id == id));
        let level = floor.and_then(|(_, f)| f.level);
        // The floor's position keeps floors that share a level apart.
        let position = floor.map_or(0, |(i, _)| i);
        (false, house, floor.is_none(), level.is_none(), std::cmp::Reverse(level.unwrap_or(0)), position)
    };
    let mut out: Vec<&T> = rows.iter().collect();
    out.sort_by_cached_key(|r| {
        let name = room(r);
        (place(name), name.to_lowercase(), name.to_string())
    });
    out
}

/// A room on the Room tracking page.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackingRoom {
    pub room: String,
    /// Marks saved for it.
    pub saved: u32,
    /// Has a mark button; the person can leave rooms out.
    pub shown: bool,
}

/// Every room that can be marked, by floor: those with a scanner or marks, and
/// the home's own rooms on a floor. A scanner is only known once it has heard
/// a phone since the server started, so the scanners alone would miss some.
pub fn tracking_rooms(home: Option<&Home>, presence: Option<&Presence>, hidden: &[String]) -> Vec<TrackingRoom> {
    let same = |a: &str, b: &str| {
        let id = |n: &str| home.and_then(|h| match_room(h, n));
        room_key(a) == room_key(b) || id(a).is_some_and(|a| id(b) == Some(a))
    };
    let mut rooms: Vec<TrackingRoom> = Vec::new();
    let marks = presence.map(|p| p.marks.as_slice()).unwrap_or_default();
    let scanners = presence.into_iter().flat_map(|p| &p.scanners).map(|s| (s.room.as_str(), 0));
    let marked = marks.iter().map(|m| (m.room.as_str(), m.saved));
    let own = home.into_iter().flat_map(|h| &h.rooms).filter(|r| r.floor_id.is_some()).map(|r| (r.name.as_str(), 0));
    for (name, saved) in scanners.chain(marked).chain(own) {
        match rooms.iter_mut().find(|r| same(&r.room, name)) {
            Some(r) => r.saved += saved,
            None => rooms.push(TrackingRoom { room: name.into(), saved, shown: !hidden.iter().any(|h| same(h, name)) }),
        }
    }
    scanner_order(home, &rooms, |r| &r.room).into_iter().cloned().collect()
}

/// `person`'s phone, the one heard last when an old install is still listed.
pub fn phone_of<'a>(presence: &'a Presence, person: &str) -> Option<&'a PersonPresence> {
    let person = person.trim();
    let named = |p: &&PersonPresence| !p.beacon.is_empty() && p.name.as_deref().is_some_and(|n| n.trim().eq_ignore_ascii_case(person));
    presence.people.iter().filter(named).filter(|p| p.last_heard_s.is_some()).min_by_key(|p| p.last_heard_s)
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

/// The People page's list: people placed in a room first, named phones
/// before ones without a name yet, then by name.
pub fn people_list(presence: &Presence) -> Vec<&PersonPresence> {
    let mut out: Vec<&PersonPresence> = presence.people.iter().collect();
    out.sort_by_key(|p| (p.room.is_none(), p.name.as_deref().is_none_or(str::is_empty), person_label(p).to_lowercase()));
    out
}

/// In no room and not heard for a day, or not since the server started: likely
/// an old install, so the People page keeps it out of the way.
pub fn quiet(p: &PersonPresence) -> bool {
    p.room.as_deref().is_none_or(str::is_empty) && p.last_heard_s.is_none_or(|s| s >= 86_400)
}

/// The rooms with a scanner that `p` isn't in, to correct a wrong one with, in
/// the scanners' words.
pub fn other_rooms<'a>(home: Option<&Home>, presence: &'a Presence, p: &PersonPresence) -> Vec<&'a str> {
    scanner_order(home, &presence.scanners, |s| &s.room)
        .into_iter()
        .map(|s| s.room.as_str())
        .filter(|room| !p.room.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(room)))
        .collect()
}

// ---------- Automations wizard & card summary helpers ----------

#[derive(Debug, Clone, PartialEq)]
pub struct ActionTarget {
    pub device_id: i64,
    pub entity_id: String,
    pub label: String,
    pub domain: String,
    pub actions: Vec<String>,
}

fn target_label(device: &Device, entity: &Entity, room_name: Option<&str>, multi_control: bool) -> String {
    let base = if multi_control && entity.domain != device.kind { &entity.name } else { &device.name };
    match room_name {
        Some(r) if !r.is_empty() => format!("{base} ({r})"),
        _ => base.to_string(),
    }
}

/// Controllable device entities for the automation editor's action picker.
/// Excludes `automation.*` entities so rules don't recursively list themselves.
pub fn automation_targets(home: &Home) -> Vec<ActionTarget> {
    let rooms: HashMap<i64, &str> = home.rooms.iter().map(|r| (r.id, r.name.as_str())).collect();
    let mut out = Vec::new();
    for d in visible(home) {
        let room_name = d.room_id.and_then(|id| rooms.get(&id).copied());
        let controls: Vec<&Entity> = d.entities.iter().filter(|e| e.domain != "automation" && !e.actions.is_empty()).collect();
        let multi = controls.len() > 1;
        for e in controls {
            out.push(ActionTarget {
                device_id: d.id,
                entity_id: e.id.clone(),
                label: target_label(d, e, room_name, multi),
                domain: e.domain.clone(),
                actions: e.actions.clone(),
            });
        }
    }
    out.sort_by_key(|t| t.label.to_lowercase());
    out
}

/// Device entities usable in `DeviceState` triggers and `DeviceIs` conditions.
pub fn state_targets(home: &Home) -> Vec<ActionTarget> {
    let rooms: HashMap<i64, &str> = home.rooms.iter().map(|r| (r.id, r.name.as_str())).collect();
    let mut out = Vec::new();
    for d in visible(home) {
        let room_name = d.room_id.and_then(|id| rooms.get(&id).copied());
        let relevant: Vec<&Entity> = d
            .entities
            .iter()
            .filter(|e| {
                matches!(
                    e.domain.as_str(),
                    "light" | "switch" | "fan" | "cover" | "lock" | "climate" | "sensor" | "binary_sensor"
                )
            })
            .collect();
        let multi = relevant.len() > 1;
        for e in relevant {
            out.push(ActionTarget {
                device_id: d.id,
                entity_id: e.id.clone(),
                label: target_label(d, e, room_name, multi),
                domain: e.domain.clone(),
                actions: e.actions.clone(),
            });
        }
    }
    out.sort_by_key(|t| t.label.to_lowercase());
    out
}

/// Friendly name for an entity ID inside an automation summary or row.
pub fn entity_display_name(home: &Home, entity_id: &str) -> String {
    for d in &home.devices {
        if let Some(e) = d.entities.iter().find(|e| e.id == entity_id) {
            let controls = d.entities.iter().filter(|x| !x.actions.is_empty()).count();
            return if controls > 1 && e.domain != d.kind { e.name.clone() } else { d.name.clone() };
        }
    }
    entity_id.to_string()
}

pub fn format_duration_short(seconds: u32) -> String {
    if seconds.is_multiple_of(3600) && seconds > 0 {
        format!("{}h", seconds / 3600)
    } else if seconds.is_multiple_of(60) && seconds > 0 {
        format!("{} min", seconds / 60)
    } else {
        format!("{seconds} s")
    }
}

pub fn format_action_label(action: &AutomationAction, home: &Home) -> String {
    match action {
        AutomationAction::DeviceAction { entity_id, action, value, .. } => {
            let name = entity_display_name(home, entity_id);
            match action.as_str() {
                "turn_on" => format!("Turn on {name}"),
                "turn_off" => format!("Turn off {name}"),
                "toggle" => format!("Toggle {name}"),
                "open" => format!("Open {name}"),
                "close" => format!("Close {name}"),
                "stop" => format!("Stop {name}"),
                "lock" => format!("Lock {name}"),
                "unlock" => format!("Unlock {name}"),
                "trigger" => format!("Run {name}"),
                "set_brightness" => match value {
                    Some(v) => format!("Set {name} to {}%", v.round() as i32),
                    None => format!("Set {name} brightness"),
                },
                "set_temperature" => match value {
                    Some(v) => format!("Set {name} to {v:.1} deg"),
                    None => format!("Set {name} temperature"),
                },
                "set_volume" => match value {
                    Some(v) => format!("Set {name} volume to {}%", v.round() as i32),
                    None => format!("Set {name} volume"),
                },
                other => format!("{other} {name}"),
            }
        }
        AutomationAction::Delay { seconds } => format!("Wait {}", format_duration_short(*seconds)),
    }
}

/// The label for something a rule names that Arbitrator no longer has.
pub fn not_found(what: &str) -> String {
    format!("{what} (not found)")
}

/// Where a saved value is in a picker's list. A value that isn't there is
/// added at the end; the second result says so.
pub fn find_or_keep<T>(list: &mut Vec<T>, same: impl Fn(&T) -> bool, keep: impl FnOnce() -> T) -> (i32, bool) {
    if let Some(i) = list.iter().position(same) {
        return (i as i32, false);
    }
    list.push(keep());
    (list.len() as i32 - 1, true)
}

/// A rule's room by its current name, or marked when it is gone.
fn room_label(home: &Home, room: &str) -> String {
    home.room_named(room).map_or_else(|| not_found(room), |r| r.name.clone())
}

pub fn format_condition_label(cond: &AutomationCondition, home: &Home) -> String {
    match cond {
        AutomationCondition::AfterSunset => "After sunset".into(),
        AutomationCondition::BeforeSunset => "Before sunset".into(),
        AutomationCondition::TimeWindow { after, before } => format!("Between {after} and {before}"),
        AutomationCondition::RoomEmpty { room } => format!("Nobody else is in {}", room_label(home, room)),
        AutomationCondition::RoomOccupied { room } => format!("Someone is in {}", room_label(home, room)),
        AutomationCondition::DeviceIs { entity_id, state, .. } => {
            format!("{} is {state}", entity_display_name(home, entity_id))
        }
    }
}

fn friendly_person_entity(entity_id: &str) -> String {
    let raw = entity_id.strip_prefix("person.").unwrap_or(entity_id).replace('_', " ");
    let mut chars = raw.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => entity_id.to_string(),
    }
}

pub fn automation_when_summary(spec: &AutomationSpec, home: &Home) -> String {
    match &spec.trigger {
        AutomationTrigger::Time { at } => format!("At {at}"),
        AutomationTrigger::Sun { event, offset_min } => match *offset_min {
            0 => format!("At {event}"),
            n if n > 0 => format!("{n} min after {event}"),
            n => format!("{} min before {event}", n.abs()),
        },
        AutomationTrigger::RoomEnter { person, room, for_s } => {
            let room = room_label(home, room);
            if *for_s > 0 {
                format!("{person} in {room} for {}", format_duration_short(*for_s))
            } else {
                format!("{person} enters {room}")
            }
        }
        AutomationTrigger::RoomLeave { person, room, for_s } => {
            let room = room_label(home, room);
            if *for_s > 0 {
                format!("{person} leaves {room} (for {})", format_duration_short(*for_s))
            } else {
                format!("{person} leaves {room}")
            }
        }
        AutomationTrigger::ZoneEnter { person_entity, for_s } => {
            let who = friendly_person_entity(person_entity);
            if *for_s > 0 {
                format!("{who} arrives home (for {})", format_duration_short(*for_s))
            } else {
                format!("{who} arrives home")
            }
        }
        AutomationTrigger::ZoneLeave { person_entity, for_s } => {
            let who = friendly_person_entity(person_entity);
            if *for_s > 0 {
                format!("{who} leaves home (for {})", format_duration_short(*for_s))
            } else {
                format!("{who} leaves home")
            }
        }
        AutomationTrigger::DeviceState { entity_id, to, for_s, .. } => {
            let name = entity_display_name(home, entity_id);
            if *for_s > 0 {
                format!("{name} is {to} for {}", format_duration_short(*for_s))
            } else {
                format!("{name} becomes {to}")
            }
        }
    }
}

pub fn automation_if_summary(spec: &AutomationSpec, home: &Home) -> String {
    spec.conditions.iter().map(|c| format_condition_label(c, home)).collect::<Vec<_>>().join(" and ")
}

pub fn automation_then_summary(spec: &AutomationSpec, home: &Home) -> String {
    spec.actions.iter().map(|a| format_action_label(a, home)).collect::<Vec<_>>().join(" -> ")
}

/// One room under a ready-made rule.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomRuleRow {
    pub room_id: i64,
    pub room: String,
    /// What the rule controls there, as one line; empty for nothing.
    pub controls: String,
    pub enabled: bool,
    /// A room sensor has reported from here, so the rule can work.
    pub sensor: bool,
    /// It has lights or plugs to choose from, even if none is chosen.
    pub has_lights: bool,
}

/// The ready-made rules, each with its rooms in the order the home lists
/// them (top floor first). A room without lights comes last in its rule.
pub fn room_rule_groups(home: &Home, rules: &[RoomRule], presence: Option<&Presence>) -> Vec<(String, Vec<RoomRuleRow>)> {
    let order: Vec<i64> = home.houses.iter().flat_map(|h| floors(home, h.id)).flat_map(|f| f.rooms).map(|r| r.id).collect();
    let heard: Vec<i64> =
        presence.iter().flat_map(|p| &p.scanners).filter_map(|s| home.room_named(&s.room)).map(|r| r.id).collect();
    let mut out: Vec<(String, Vec<RoomRuleRow>)> = Vec::new();
    for r in rules {
        let Some(room) = home.rooms.iter().find(|x| x.id == r.room_id) else { continue };
        let row = RoomRuleRow {
            room_id: r.room_id,
            room: room.name.clone(),
            controls: r.controls.join(", "),
            enabled: r.enabled,
            sensor: heard.contains(&r.room_id),
            has_lights: !r.lights.is_empty() || !r.controls.is_empty(),
        };
        match out.iter_mut().find(|(name, _)| *name == r.rule) {
            Some((_, rows)) => rows.push(row),
            None => out.push((r.rule.clone(), vec![row])),
        }
    }
    for (_, rows) in &mut out {
        rows.sort_by_key(|r| (r.controls.is_empty(), order.iter().position(|id| *id == r.room_id).unwrap_or(usize::MAX)));
    }
    out
}

/// Starter template for the new-automation wizard, including equivalents of
/// the 4 legacy MeatHandler automations.
pub fn automation_template(
    kind: &str,
    home: &Home,
    presence_people: &[String],
    ha_people: &[HaPerson],
    my_name: &str,
) -> AutomationSpec {
    let targets = automation_targets(home);
    let find_light = |needle: &str| {
        targets
            .iter()
            .find(|t| t.domain == "light" && t.label.to_lowercase().contains(needle))
            .or_else(|| targets.iter().find(|t| t.domain == "light"))
            .or_else(|| targets.first())
    };
    let person_entity = ha_people
        .iter()
        .find(|p| !my_name.trim().is_empty() && p.name.eq_ignore_ascii_case(my_name.trim()))
        .or_else(|| ha_people.first())
        .map(|p| p.entity_id.clone())
        .unwrap_or_default();
    // Nobody known yet: leave the person blank for the user to pick, rather
    // than guess a name.
    let presence_person = if !my_name.trim().is_empty() {
        my_name.trim().to_string()
    } else {
        presence_people.first().cloned().unwrap_or_default()
    };
    let room_name = home
        .rooms
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case("loft"))
        .or_else(|| home.rooms.first())
        .map(|r| r.name.clone())
        .unwrap_or_else(|| "Living Room".to_string());

    match kind {
        "arrive_home" => {
            let light = find_light("porch").or_else(|| find_light("outside"));
            let mut actions = Vec::new();
            if let Some(t) = light {
                actions.push(AutomationAction::DeviceAction {
                    device_id: t.device_id,
                    entity_id: t.entity_id.clone(),
                    action: "turn_on".into(),
                    value: None,
                });
                actions.push(AutomationAction::Delay { seconds: 600 });
                actions.push(AutomationAction::DeviceAction {
                    device_id: t.device_id,
                    entity_id: t.entity_id.clone(),
                    action: "turn_off".into(),
                    value: None,
                });
            }
            AutomationSpec {
                name: "Arriving home".into(),
                description: "Turn on porch lights for 10 min when arriving after sunset.".into(),
                trigger: AutomationTrigger::ZoneEnter { person_entity, for_s: 0 },
                conditions: vec![AutomationCondition::AfterSunset],
                actions,
            }
        }
        "leave_home" => {
            let light = find_light("porch").or_else(|| find_light("outside"));
            let actions = light
                .map(|t| {
                    vec![AutomationAction::DeviceAction {
                        device_id: t.device_id,
                        entity_id: t.entity_id.clone(),
                        action: "turn_off".into(),
                        value: None,
                    }]
                })
                .unwrap_or_default();
            AutomationSpec {
                name: "Leaving home".into(),
                description: "Turn off porch lights 1 min after leaving home.".into(),
                trigger: AutomationTrigger::ZoneLeave { person_entity, for_s: 60 },
                conditions: vec![],
                actions,
            }
        }
        "room_light_on" => {
            let light = find_light(&room_name.to_lowercase());
            let mut conditions = vec![AutomationCondition::AfterSunset];
            let mut actions = Vec::new();
            if let Some(t) = light {
                conditions.push(AutomationCondition::DeviceIs {
                    device_id: t.device_id,
                    entity_id: t.entity_id.clone(),
                    state: "off".into(),
                });
                actions.push(AutomationAction::DeviceAction {
                    device_id: t.device_id,
                    entity_id: t.entity_id.clone(),
                    action: "turn_on".into(),
                    value: None,
                });
            }
            AutomationSpec {
                name: format!("{room_name} light on when I enter"),
                description: format!("Turn on the {room_name} light when entering after sunset."),
                trigger: AutomationTrigger::RoomEnter { person: presence_person, room: room_name, for_s: 0 },
                conditions,
                actions,
            }
        }
        "room_light_off" => {
            let light = find_light(&room_name.to_lowercase());
            let mut conditions = Vec::new();
            let mut actions = Vec::new();
            if let Some(t) = light {
                conditions.push(AutomationCondition::DeviceIs {
                    device_id: t.device_id,
                    entity_id: t.entity_id.clone(),
                    state: "on".into(),
                });
                actions.push(AutomationAction::DeviceAction {
                    device_id: t.device_id,
                    entity_id: t.entity_id.clone(),
                    action: "turn_off".into(),
                    value: None,
                });
            }
            conditions.push(AutomationCondition::RoomEmpty { room: room_name.clone() });
            AutomationSpec {
                name: format!("{room_name} light off when I leave"),
                description: format!("Turn off the {room_name} light 30 s after leaving if empty."),
                trigger: AutomationTrigger::RoomLeave { person: presence_person, room: room_name, for_s: 30 },
                conditions,
                actions,
            }
        }
        _ => AutomationSpec {
            name: String::new(),
            description: String::new(),
            trigger: AutomationTrigger::Time { at: "20:00".into() },
            conditions: vec![],
            actions: vec![],
        },
    }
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
        assert_eq!(names, ["Upstairs", "Main", ""], "top floor first, rooms on no floor last");
        assert_eq!(f[2].id, None);
        assert_eq!(f[1].rooms.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Kitchen", "Living Room"]);
        let living = &f[1].rooms[1];
        assert_eq!((living.devices, living.active), (6, 4), "hidden devices are left out; heating and playing count as active");
        assert_eq!(f[2].rooms.last().unwrap().id, NO_ROOM);
        assert_eq!(current_room(&f, None), Some(f[0].rooms[0].id));
        assert_eq!(current_room(&f, Some(999)), Some(f[0].rooms[0].id));
    }

    #[test]
    fn automations_are_in_no_room() {
        let h = home();
        assert!(floors(&h, 1).iter().all(|f| f.rooms.iter().all(|r| r.id != AUTOMATIONS)), "they have their own page");
        assert_eq!(automation_counts(&h), (1, 1));
        assert!(tiles(&h, NO_ROOM).iter().all(|t| t.kind != "automation"), "not in No room any more");
        let autos = tiles(&h, AUTOMATIONS);
        assert_eq!(autos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Arriving home", "Leaving home"]);
        assert!(autos[0].can_run && autos[0].can_toggle && autos[0].on, "run it, or switch it off");
        // A scene in a room stays there.
        assert!(tiles(&h, 2).iter().any(|t| t.name == "Movie Time"));
        assert!(is_routines(AUTOMATIONS) && !is_routines(NO_ROOM));
    }

    #[test]
    fn move_choices_skip_the_current_room_top_floor_first() {
        let h = home();
        // Lamp (3) is in the Living Room on Main.
        let c = move_choices(&h, 3, None);
        let names: Vec<(&str, &str)> = c.iter().map(|m| (m.name.as_str(), m.floor.as_str())).collect();
        assert_eq!(names, [("Bedroom", "Upstairs"), ("Kitchen", "Main"), ("Garage", "")]);
        // A device in no room can go to any room of the house.
        let c = move_choices(&h, 11, Some(1));
        assert_eq!(c.len(), 4);
        assert!(move_choices(&h, 999, Some(1)).is_empty());
    }

    #[test]
    fn merge_choices_are_the_other_rooms_of_the_house() {
        let h = home();
        let names: Vec<String> = merge_choices(&h, 2).into_iter().map(|(_, n)| n).collect();
        assert!(!names.contains(&"Living Room".to_string()) && names.contains(&"Kitchen".to_string()), "{names:?}");
        assert!(merge_choices(&h, AUTOMATIONS).is_empty());
    }

    #[test]
    fn heights_parse_as_people_type_them() {
        assert_eq!(parse_height(" 2.45 m"), Ok(Some(2.45)));
        assert_eq!(parse_height("2,6"), Ok(Some(2.6)));
        assert_eq!(parse_height(""), Ok(None));
        assert!(parse_height("0.3").is_err() && parse_height("tall").is_err());
        assert_eq!(height_text(2.437), "2.44");
    }

    #[test]
    fn floor_choices_list_top_floor_first() {
        let h = home();
        let c = floor_choices(&h, 3);
        let names: Vec<&str> = c.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Upstairs", "Main"]);
        assert!(c[0].current && !c[1].current);
        assert!(floor_choices(&h, 999).is_empty());
    }

    #[test]
    fn floor_rows_have_their_rooms_and_stairs() {
        let mut h = home();
        h.floors.push(arbitrator_api::Floor { id: 9, house_id: 2, name: "Cabin".into(), level: Some(0), height_m: None });
        let rows = floor_rows(&h, 1);
        assert_eq!(rows.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Upstairs", "Main"], "the other house's stay out");
        assert_eq!((rows[0].above.as_deref(), rows[1].above.as_deref()), (None, Some("Upstairs")));
        assert_eq!((rows[0].height_m, rows[1].height_m), (None, Some(2.6)));
        assert_eq!((rows[0].rooms.join(", "), rows[1].rooms.join(", ")), ("Bedroom".into(), "Kitchen, Living Room".into()));
    }

    #[test]
    fn moving_floors_swaps_levels_and_fills_missing_ones() {
        let mut h = home();
        // Dropped on the top row (rows are top first): Main goes above Upstairs.
        assert_eq!(place_floor(&h, 1, 0), vec![(2, 0), (1, 1)]);
        assert!(place_floor(&h, 2, 0).is_empty(), "already there");
        assert_eq!(place_floor(&h, 2, 9), vec![(2, 0), (1, 1)], "past the end is the bottom");
        // A floor added by hand has no level yet, so it starts on top.
        h.floors.push(arbitrator_api::Floor { id: 3, house_id: 1, name: "Den".into(), level: None, height_m: None });
        h.floors[0].level = Some(-1);
        h.floors[1].level = Some(0);
        // On the middle row, below Upstairs: levels become -1, 0, 1 bottom up.
        let moves = place_floor(&h, 3, 1);
        assert_eq!(moves, vec![(3, 0), (2, 1)]);
    }

    #[test]
    fn a_tile_shows_what_was_asked() {
        let h = home();
        let ask = |id: i64, entity: Option<&str>, action: &str, value: Option<f64>| {
            let mut t = tile(h.devices.iter().find(|d| d.id == id).unwrap());
            let entity_id = entity.map(str::to_string);
            t.ask(&ActionRequest { action: action.into(), value, entity_id, ..Default::default() });
            t
        };
        let lamp = ask(3, None, "set_brightness", Some(80.0));
        assert_eq!((lamp.status.as_str(), lamp.on, lamp.level), ("on", true, Some(80)));
        let lamp = ask(3, None, "turn_off", None);
        assert_eq!((lamp.status.as_str(), lamp.on, lamp.level), ("off", false, None));
        assert_eq!(ask(4, None, "set_temperature", Some(22.5)).target, Some(22.5));
        assert_eq!(ask(17, None, "set_volume", Some(60.0)).level, Some(60));
        // The fan's light is not the fan.
        let fan = tile(h.devices.iter().find(|d| d.id == 13).unwrap());
        let light = fan.light.clone().unwrap().entity_id;
        let dimmed = ask(13, Some(&light), "set_brightness", Some(10.0));
        assert_eq!((dimmed.light.unwrap().level, dimmed.level, dimmed.speed), (Some(10), fan.level, fan.speed));
        assert_eq!(ask(13, None, "set_speed", Some(100.0)).speed, 3);

        let d = h.devices.iter().find(|d| d.id == 17).unwrap();
        let row = controls(d).into_iter().find(|r| r.action == "select_source").unwrap();
        let mut asked = row.clone();
        asked.ask(&ActionRequest {
            action: "select_source".into(),
            entity_id: Some(row.entity_id.clone()),
            option: Some("HDMI 1".into()),
            ..Default::default()
        });
        assert!(matches!(asked.kind, ControlKind::Choice { current: Some(c), .. } if c == "HDMI 1"));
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
        assert_eq!((blinds.show_open, blinds.show_close, blinds.show_stop), (true, true, true), "these blinds report stop");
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
        assert_eq!(room_mates(&h, 13).iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(), ["Bedside Lamp"]);
        assert_eq!(hidden(&h), [(9, "Old Plug".to_string())]);
    }

    #[test]
    fn room_mates_excludes_routines_sensors_and_incompatible_kinds() {
        let h = home();
        // Automations never offer Combine with anything.
        assert!(room_mates(&h, 14).is_empty());
        assert!(room_mates(&h, 15).is_empty());
        // Scenes and sensors never offer Combine with anything.
        assert!(room_mates(&h, 5).is_empty());
        assert!(room_mates(&h, 6).is_empty());
        assert!(room_mates(&h, 11).is_empty());
        // Thermostat in Living Room has no compatible mate.
        assert!(room_mates(&h, 4).is_empty());
        // Lamp in Living Room sees Office (light), not Thermostat, Movie Time, or temp sensor.
        assert_eq!(room_mates(&h, 3).iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(), ["Office"]);
        // Garage Door (cover) does not offer Side Door (lock).
        assert!(room_mates(&h, 16).is_empty());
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
    fn scanner_rows_stay_in_floor_then_name_order() {
        let mut home = home();
        let house = home.houses[0].id;
        let floor = |id: i64, name: &str, level: Option<i64>| arbitrator_api::Floor {
            id,
            house_id: house,
            name: name.into(),
            level,
            ..home.floors[0].clone()
        };
        home.floors = vec![floor(1, "Basement", Some(-1)), floor(2, "Attic", None), floor(3, "Top", Some(1)), floor(4, "Main", Some(0))];
        let template = home.rooms[0].clone();
        home.rooms = [("Office", Some(1)), ("Storage", Some(2)), ("Master Bedroom", Some(3)), ("Loft", Some(3)), ("Family Room", Some(4)), ("Shed", None)]
            .into_iter()
            .enumerate()
            .map(|(i, (name, floor_id))| arbitrator_api::Room {
                id: i as i64 + 1,
                house_id: house,
                floor_id,
                name: name.into(),
                aliases: if name == "Family Room" { vec!["Living Room".into()] } else { vec![] },
                ..template.clone()
            })
            .collect();
        let want = ["Loft", "Master Bedroom", "Family Room", "Living Room", "Office", "Storage", "Shed", "Garage"];
        // However the server orders them, the rows come out the same.
        let mut rows = want.to_vec();
        for _ in 0..rows.len() {
            rows.rotate_left(1);
            let got: Vec<&str> = scanner_order(Some(&home), &rows, |r| r).into_iter().copied().collect();
            assert_eq!(got, want);
        }
        // Before the home has loaded there are no floors to go by.
        let got: Vec<&str> = scanner_order(None, &["Office", "loft", "Family Room"], |r| r).into_iter().copied().collect();
        assert_eq!(got, ["Family Room", "loft", "Office"]);
    }

    #[test]
    fn a_rooms_lights_work_as_one() {
        let mut home = crate::sample::home();
        let req = |action: &str, value: Option<f64>| ActionRequest { action: action.into(), value, ..Default::default() };
        let light = |home: &Home, room, asked: Option<&ActionRequest>| {
            room_light(home, room, |d| light_request(home, room, d, asked?)).unwrap()
        };
        // The Bedroom: a fan's light at 40% and a lamp that is off.
        let bedroom = light(&home, 3, None);
        assert_eq!((bedroom.lights, bedroom.on, bedroom.level, bedroom.can_dim), (2, 1, Some(40), true));
        let on = light(&home, 3, Some(&req("turn_on", None)));
        assert_eq!((on.on, on.level), (2, Some(40)), "the lamp's brightness isn't known yet");
        assert_eq!(light(&home, 3, Some(&req("turn_off", None))).on, 0);
        // Dimming leaves the lamp off, until nothing is on.
        let dim = req("set_brightness", Some(20.0));
        assert_eq!(light_request(&home, 3, 8, &dim), None);
        assert_eq!(light_request(&home, 3, 13, &dim).unwrap().entity_id.as_deref(), Some("light.loft_fan_light"));
        assert_eq!((light(&home, 3, Some(&dim)).on, light(&home, 3, Some(&dim)).level), (1, Some(20)));
        let state = |home: &mut Home, id: &str, value: &str| {
            let mut all = home.devices.iter_mut().flat_map(|d| &mut d.entities);
            all.find(|e| e.id == id).unwrap().state.as_mut().unwrap().value = value.into();
        };
        state(&mut home, "light.loft_fan_light", "off");
        assert_eq!(light(&home, 3, None).level, None);
        assert_eq!(light(&home, 3, Some(&dim)).on, 2);
        // One that doesn't respond isn't counted; with none left it says so.
        state(&mut home, "light.loft_fan_light", "unavailable");
        assert_eq!((light(&home, 3, None).lights, light(&home, 3, None).unavailable), (1, false));
        state(&mut home, "light.bedside", "unavailable");
        assert!(light(&home, 3, None).unavailable);
        assert_eq!(room_light(&home, 4, |_| None), None, "a room without lights");
        assert_eq!((room_of_light(&home, 13), room_of_light(&home, 2)), (Some(3), None));
    }

    #[test]
    fn only_a_phone_long_gone_is_quiet() {
        let phone = |room: Option<&str>, last_heard_s| PersonPresence { room: room.map(str::to_string), last_heard_s, ..Default::default() };
        assert!(quiet(&phone(None, None)) && quiet(&phone(Some(""), Some(90_000))));
        assert!(!quiet(&phone(None, Some(3_600))), "it may be out for the day");
        assert!(!quiet(&phone(Some("Kitchen"), Some(90_000))), "still counted in a room");
    }

    #[test]
    fn the_other_rooms_are_the_ones_with_a_scanner() {
        let presence = crate::sample::presence();
        let at = |room: Option<&str>| {
            let p = PersonPresence { room: room.map(str::to_string), ..Default::default() };
            other_rooms(Some(&home()), &presence, &p).len()
        };
        assert_eq!((at(None), at(Some("living room")), at(Some("Garage"))), (4, 3, 4));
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

    #[test]
    fn room_rules_list_rooms_like_the_home_with_the_useless_ones_last() {
        let h = crate::sample::home();
        let p = crate::sample::presence();
        let id = |name: &str| h.room_named(name).unwrap().id;
        let rule = |room: &str, controls: &[&str]| RoomRule {
            rule: "lights_follow".into(),
            room_id: id(room),
            enabled: false,
            controls: controls.iter().map(|c| c.to_string()).collect(),
            lights: vec![],
            at_sunset: None,
            tv_welcome: None,
        };
        let gone = RoomRule { rule: "lights_follow".into(), room_id: 999, enabled: true, controls: vec![], lights: vec![], at_sunset: None, tv_welcome: None };
        let rules = [gone, rule("Kitchen", &[]), rule("Living Room", &["Lamp", "Fan light"]), rule("Bedroom", &["Bedside"])];
        let groups = room_rule_groups(&h, &rules, Some(&p));
        assert_eq!(groups.len(), 1);
        let rows = &groups[0].1;
        assert_eq!(rows.iter().map(|r| r.room.as_str()).collect::<Vec<_>>(), ["Bedroom", "Living Room", "Kitchen"]);
        assert_eq!(rows[1].controls, "Lamp, Fan light");
        assert!(rows.iter().all(|r| r.sensor));
        assert!(room_rule_groups(&h, &rules, None)[0].1.iter().all(|r| !r.sensor));
    }

    #[test]
    fn automation_targets_summaries_and_templates() {
        let h = home();
        let targets = automation_targets(&h);
        assert!(targets.iter().all(|t| t.domain != "automation"));
        assert!(targets.iter().any(|t| t.entity_id == "light.loft_fan_light"));
        assert!(targets.iter().any(|t| t.entity_id == "fan.loft"));

        let spec = automation_template("arrive_home", &h, &["Enoch".into()], &[], "Enoch");
        assert_eq!(spec.name, "Arriving home");
        assert_eq!(spec.conditions.len(), 1);
        assert_eq!(spec.actions.len(), 3);
        assert!(automation_when_summary(&spec, &h).contains("arrives home"));
        assert!(automation_if_summary(&spec, &h).contains("After sunset"));
        assert!(automation_then_summary(&spec, &h).contains("Wait 10 min"));

        let off = automation_template("room_light_off", &h, &["Enoch".into()], &[], "Enoch");
        assert!(off.conditions.iter().any(|c| matches!(c, AutomationCondition::RoomEmpty { .. })));
    }

    #[test]
    fn tracking_offers_rooms_whose_scanner_is_quiet() {
        let home = crate::sample::home();
        let mut p = crate::sample::presence();
        p.scanners.retain(|s| s.room != "Bedroom");
        p.marks = vec![arbitrator_api::MarkedRoom { room: "Kitchen".into(), saved: 2 }];
        let rooms = tracking_rooms(Some(&home), Some(&p), &["office".into()]);
        let of = |n: &str| rooms.iter().filter(|r| r.room == n).collect::<Vec<_>>();
        assert_eq!(of("Bedroom"), [&TrackingRoom { room: "Bedroom".into(), saved: 0, shown: true }]);
        assert_eq!(of("Kitchen"), [&TrackingRoom { room: "Kitchen".into(), saved: 2, shown: true }]);
        assert!(!of("Office")[0].shown);

        assert_eq!(phone_of(&p, " alex ").unwrap().beacon, "1a2b-3c4d", "not the old install");
        assert!(phone_of(&p, "").is_none());
    }

    #[test]
    fn a_missing_choice_is_kept_and_marked_not_swapped() {
        let mut rooms = vec!["Den".to_string(), "Kitchen".to_string()];
        assert_eq!(find_or_keep(&mut rooms, |r| r == "Kitchen", || "Kitchen".into()), (1, false));
        assert_eq!(find_or_keep(&mut rooms, |r| r == "Shed", || "Shed".into()), (2, true));
        assert_eq!(rooms, ["Den", "Kitchen", "Shed"], "saving keeps the room the rule had");

        let mut h = home();
        let empty = |room: &str| AutomationCondition::RoomEmpty { room: room.into() };
        assert_eq!(format_condition_label(&empty("Shed"), &h), "Nobody else is in Shed (not found)");
        // Renamed: the old name finds the room and shows what it's called now.
        let living = h.rooms.iter_mut().find(|r| r.name == "Living Room").unwrap();
        living.name = "Lounge".into();
        living.aliases = vec!["Living Room".into()];
        assert_eq!(format_condition_label(&empty("living room"), &h), "Nobody else is in Lounge");
    }
}

#[cfg(test)]
mod control_tests {
    use super::*;
    use crate::sample::home;

    fn dev(id: i64) -> Device {
        home().devices.into_iter().find(|d| d.id == id).unwrap()
    }

    #[test]
    fn a_fan_with_presets_gets_every_control_in_its_menu() {
        let rows = controls(&dev(13));
        let actions: Vec<&str> = rows.iter().map(|r| r.action.as_str()).collect();
        assert_eq!(actions, ["set_speed", "set_preset", "set_direction", "oscillate", "press", "set_color_temp", "set_believed_on"]);
        // Three set speeds: Low, Medium, High buttons, Medium in use (66%).
        assert_eq!(rows[0].kind, ControlKind::Speeds { count: 3, current: 2 });
        assert_eq!(
            rows[1].kind,
            ControlKind::Choice { options: vec!["breeze".into(), "sleep".into(), "nature".into()], current: Some("breeze".into()) }
        );
        assert_eq!(rows[3].kind, ControlKind::Toggle { on: false });
        // The fan's rows act on the fan; its light's whites come last, on the light.
        assert!(rows[..4].iter().all(|r| r.entity_id == "fan.loft" && !r.part));
        assert_eq!(
            (rows[5].entity_id.as_str(), rows[5].part, &rows[5].kind),
            ("light.loft_fan_light", true, &ControlKind::Warmth { warm: 2700, cool: 5000 })
        );
        let t = tile(&dev(13));
        assert_eq!((t.slider.as_str(), t.level, t.more), ("set_speed", Some(66), 6));
        assert_eq!((t.speeds, t.speed), (3, 2));
    }

    #[test]
    fn fan_speeds_come_from_the_step() {
        assert_eq!((speed_of(33.0, 3), speed_of(47.0, 3), speed_of(66.0, 3), speed_of(100.0, 3)), (1, 1, 2, 3));
        assert_eq!(speed_of(0.0, 3), 0);
        assert_eq!((speed_percent(1, 3), speed_percent(2, 3), speed_percent(3, 3)), (33.0, 66.0, 100.0));
        let mut fan = dev(13).entities.remove(0);
        fan.controls.ranges.get_mut("set_speed").unwrap().step = Some(1.0);
        assert_eq!(fan_speeds(&fan), 0, "a hundred speeds is a slider");
        fan.controls.ranges.get_mut("set_speed").unwrap().step = None;
        assert_eq!(fan_speeds(&fan), 0);
    }

    #[test]
    fn a_thermostat_mode_comes_from_its_state_and_limits_from_controls() {
        let rows = controls(&dev(4));
        let mode = rows.iter().find(|r| r.action == "set_mode").unwrap();
        assert!(matches!(&mode.kind, ControlKind::Choice { current: Some(c), .. } if c == "heat"));
        let t = tile(&dev(4));
        assert_eq!((t.temp_min, t.temp_max, t.temp_step), (7.0, 32.0, 0.5));
        assert_eq!(t.more, 3, "mode, preset and fan mode wait in the menu");
    }

    #[test]
    fn a_media_player_shows_volume_on_the_tile_and_playback_in_the_menu() {
        let t = tile(&dev(17));
        assert_eq!((t.status.as_str(), t.on, t.slider.as_str(), t.level), ("playing", true, "set_volume", Some(25)));
        assert_eq!(t.value, "Song");
        let rows = controls(&dev(17));
        assert!(rows.iter().any(|r| matches!(
            r.kind,
            ControlKind::Transport { previous: true, play_pause: true, next: true, playing: true }
        )));
    }

    #[test]
    fn a_plain_switch_has_no_menu_controls() {
        assert!(controls(&dev(2)).is_empty());
        assert_eq!(tile(&dev(2)).slider, "");
    }

    #[test]
    fn a_bond_fan_holds_to_dim_and_lists_its_other_buttons() {
        let t = tile(&dev(13));
        let light = t.light.unwrap();
        assert_eq!(light.hold, Some(("button.loft_fan_start_dimmer".into(), "button.loft_fan_stop_actions".into())));
        assert_eq!(light.white.as_deref(), Some("button.loft_fan_toggle_light_temp"));
        // The light row works dim and white; the menu keeps only the rest.
        let rows = controls(&dev(13));
        let buttons = rows.iter().find(|r| r.action == "press").unwrap();
        assert_eq!(
            buttons.kind,
            ControlKind::Buttons {
                buttons: vec![("button.loft_fan_toggle_power".into(), "press".into(), "Toggle power".into())]
            }
        );
        // A garage opener's buttons never reach the menu.
        let mut garage = dev(16);
        let mut b = garage.entities[0].clone();
        b.id = "button.garage_toggle_door".into();
        b.domain = "button".into();
        b.actions = vec!["press".into()];
        garage.entities.push(b);
        assert!(controls(&garage).iter().all(|r| r.action != "press"));
        assert_eq!(button_label("Toggle light temp", &["Bedroom fan"]), "Toggle light temp");
    }

    #[test]
    fn a_light_that_only_assumes_its_state_can_be_flipped() {
        let rows = controls(&dev(13));
        let fix = rows.iter().find(|r| r.action == "set_believed_on").unwrap();
        assert_eq!((fix.entity_id.as_str(), fix.part, &fix.kind), ("light.loft_fan_light", true, &ControlKind::Believed { on: true }));
    }

    #[test]
    fn a_fan_lights_colors_and_whites_are_one_control() {
        let mut fan = dev(13);
        let modes = |d: &mut Device, m: &[&str]| {
            let l = d.entities.iter_mut().find(|e| e.domain == "light").unwrap();
            l.state.as_mut().unwrap().attributes.insert("supported_color_modes".into(), serde_json::json!(m));
        };
        let colors = |d: &Device| -> Vec<(String, ControlKind)> {
            controls(d).into_iter().filter(|r| r.action.starts_with("set_color")).map(|r| (r.action, r.kind)).collect()
        };
        assert_eq!(colors(&fan), [("set_color_temp".to_string(), ControlKind::Warmth { warm: 2700, cool: 5000 })]);
        modes(&mut fan, &["color_temp", "hs"]);
        assert_eq!(colors(&fan), [("set_color".to_string(), ControlKind::Color { whites: Some((2700, 5000)) })]);
        modes(&mut fan, &["hs"]);
        assert_eq!(colors(&fan), [("set_color".to_string(), ControlKind::Color { whites: None })]);
    }

    #[test]
    fn option_words_read_as_labels() {
        assert_eq!(pretty_option("heat_cool"), "Heat cool");
        assert_eq!(pretty_option("Spotify"), "Spotify");
        assert_eq!(pretty_option("HDMI 1"), "HDMI 1");
    }
}
