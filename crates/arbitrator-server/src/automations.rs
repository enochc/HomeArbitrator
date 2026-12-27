//! Structured When / If / Then automations backed by Home Assistant.
//!
//! Arbitrator stores each managed automation's structured [`AutomationSpec`] in
//! the SQLite `rules` table (`kind = "automation"`, `name = "arbitrator_<slug>"`),
//! compiles it into Home Assistant automation JSON, and saves it through Home
//! Assistant's `/api/config/automation/config/{id}` REST API.
//!
//! Legacy MeatHandler automations (`homevoice_*`) are surfaced alongside
//! managed ones so they can be inspected and removed once replaced. Hand-written
//! Home Assistant automations are shown read-only (with enable/disable and run
//! controls) and can never be overwritten or deleted here.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use arbitrator_api::{
    room_key,
    codes, AutomationAction, AutomationCondition, AutomationItem, AutomationSpec, AutomationStatePatch,
    AutomationTrigger, AutomationsResponse, HaPerson, Home,
};
use arbitrator_connectors::home_assistant;
use arbitrator_core::{home, house, phones, Action};
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde_json::{json, Map, Value};

use crate::{bad_body, error, internal, presence, voice, App};

pub mod room_rules;

pub const MANAGED_PREFIX: &str = "arbitrator_";
pub const LEGACY_PREFIX: &str = "homevoice_";

const ORIGIN_ARBITRATOR: &str = "arbitrator";
const ORIGIN_LEGACY: &str = "legacy_homevoice";
const ORIGIN_HA: &str = "home_assistant";

const MAX_ID_LEN: usize = 64;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/v1/automations", get(list).post(create))
        .route("/v1/automations/{id}", put(update).delete(remove))
        .route("/v1/automations/{id}/state", post(set_state))
        .route("/v1/automations/{id}/run", post(run_now))
        .route("/v1/rooms/{id}/rules/{rule}", put(room_rules::put))
        .route("/v1/rules/{rule}", put(room_rules::put_options))
}

fn valid_slug_chars(rest: &str) -> bool {
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub fn is_valid_managed_id(id: &str) -> bool {
    id.len() <= MAX_ID_LEN && id.strip_prefix(MANAGED_PREFIX).is_some_and(valid_slug_chars)
}

pub fn is_deletable_id(id: &str) -> bool {
    is_valid_managed_id(id) || (id.len() <= MAX_ID_LEN && id.strip_prefix(LEGACY_PREFIX).is_some_and(valid_slug_chars))
}

/// Build a unique `arbitrator_<slug>` id from an automation's display name.
pub fn slug_for(name: &str, existing: &[String]) -> String {
    let mut base = String::new();
    let mut prev_us = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us && !base.is_empty() {
            base.push('_');
            prev_us = true;
        }
    }
    let base = base.trim_matches('_');
    let base = if base.is_empty() { "rule" } else { base };
    let max_base = MAX_ID_LEN - MANAGED_PREFIX.len() - 4;
    let base: String = base.chars().take(max_base).collect();
    let base = base.trim_matches('_');
    let base = if base.is_empty() { "rule" } else { base };
    let candidate = format!("{MANAGED_PREFIX}{base}");
    if !existing.iter().any(|e| e == &candidate) {
        return candidate;
    }
    for n in 2..1000u32 {
        let next = format!("{MANAGED_PREFIX}{base}_{n}");
        if !existing.iter().any(|e| e == &next) {
            return next;
        }
    }
    format!("{MANAGED_PREFIX}{base}_{}", arbitrator_core::now())
}

fn parse_hhmm(s: &str) -> Option<(u8, u8)> {
    let (h, m) = s.trim().split_once(':')?;
    if h.len() > 2 || m.len() != 2 || !h.bytes().all(|b| b.is_ascii_digit()) || !m.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h: u8 = h.parse().ok()?;
    let m: u8 = m.parse().ok()?;
    if h < 24 && m < 60 {
        Some((h, m))
    } else {
        None
    }
}

fn format_hhmm00(h: u8, m: u8) -> String {
    format!("{h:02}:{m:02}:00")
}

fn format_hms(seconds: u32) -> String {
    let h = seconds / 3600;
    let m = (seconds % 3600) / 60;
    let s = seconds % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

fn format_duration_words(seconds: u32) -> String {
    if seconds.is_multiple_of(3600) {
        let h = seconds / 3600;
        if h == 1 { "1 hour".into() } else { format!("{h} hours") }
    } else if seconds.is_multiple_of(60) {
        let m = seconds / 60;
        if m == 1 { "1 min".into() } else { format!("{m} min") }
    } else {
        format!("{seconds} s")
    }
}

fn format_offset(offset_min: i32) -> String {
    let sign = if offset_min < 0 { "-" } else { "+" };
    let abs = offset_min.unsigned_abs();
    let h = abs / 60;
    let m = abs % 60;
    format!("{sign}{h:02}:{m:02}:00")
}

fn escape_jinja(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

fn entity_label(home: &Home, entity_id: &str) -> String {
    for d in &home.devices {
        if let Some(e) = d.entities.iter().find(|e| e.id == entity_id) {
            let controls = d.entities.iter().filter(|x| !x.actions.is_empty()).count();
            return if controls > 1 && e.domain != d.kind { e.name.clone() } else { d.name.clone() };
        }
    }
    entity_id.to_string()
}

fn person_label_from_entity(entity_id: &str) -> String {
    let name = entity_id.strip_prefix("person.").unwrap_or(entity_id).replace('_', " ");
    let mut chars = name.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => entity_id.to_string(),
    }
}

fn action_phrase(action: &str, value: Option<f64>, target: &str) -> String {
    match action {
        "turn_on" => format!("turn on {target}"),
        "turn_off" => format!("turn off {target}"),
        "toggle" => format!("toggle {target}"),
        "open" => format!("open {target}"),
        "close" => format!("close {target}"),
        "stop" => format!("stop {target}"),
        "lock" => format!("lock {target}"),
        "unlock" => format!("unlock {target}"),
        "trigger" => format!("run {target}"),
        "set_brightness" => match value {
            Some(v) => format!("set {target} to {}%", v.round() as i32),
            None => format!("set {target} brightness"),
        },
        "set_temperature" => match value {
            Some(v) => format!("set {target} to {v:.1} deg"),
            None => format!("set {target} temperature"),
        },
        "set_volume" => match value {
            Some(v) => format!("set {target} volume to {}%", v.round() as i32),
            None => format!("set {target} volume"),
        },
        other => format!("{other} {target}"),
    }
}

fn upper_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Build a plain-language description when the user left it blank.
pub fn auto_description(spec: &AutomationSpec, home: &Home) -> String {
    let actions: Vec<String> = spec
        .actions
        .iter()
        .map(|a| match a {
            AutomationAction::DeviceAction { entity_id, action, value, .. } => {
                action_phrase(action, *value, &entity_label(home, entity_id))
            }
            AutomationAction::Delay { seconds } => format!("wait {}", format_duration_words(*seconds)),
        })
        .collect();
    let then_text = actions.join(", then ");

    let when_text = match &spec.trigger {
        AutomationTrigger::Time { at } => format!("at {at}"),
        AutomationTrigger::Sun { event, offset_min } => match *offset_min {
            0 => format!("at {event}"),
            n if n > 0 => format!("{n} min after {event}"),
            n => format!("{} min before {event}", n.abs()),
        },
        AutomationTrigger::RoomEnter { person, room, for_s } => {
            if *for_s > 0 {
                format!("{person} is in {room} for {}", format_duration_words(*for_s))
            } else {
                format!("{person} enters {room}")
            }
        }
        AutomationTrigger::RoomLeave { person, room, for_s } => {
            if *for_s > 0 {
                format!("{} after {person} leaves {room}", format_duration_words(*for_s))
            } else {
                format!("{person} leaves {room}")
            }
        }
        AutomationTrigger::ZoneEnter { person_entity, for_s } => {
            let who = person_label_from_entity(person_entity);
            if *for_s > 0 {
                format!("{who} is home for {}", format_duration_words(*for_s))
            } else {
                format!("{who} gets home")
            }
        }
        AutomationTrigger::ZoneLeave { person_entity, for_s } => {
            let who = person_label_from_entity(person_entity);
            if *for_s > 0 {
                format!("{} after {who} leaves home", format_duration_words(*for_s))
            } else {
                format!("{who} leaves home")
            }
        }
        AutomationTrigger::DeviceState { entity_id, to, for_s, .. } => {
            let name = entity_label(home, entity_id);
            if *for_s > 0 {
                format!("{name} is {to} for {}", format_duration_words(*for_s))
            } else {
                format!("{name} becomes {to}")
            }
        }
    };

    let conds: Vec<String> = spec
        .conditions
        .iter()
        .map(|c| match c {
            AutomationCondition::AfterSunset => "after sunset".into(),
            AutomationCondition::BeforeSunset => "before sunset".into(),
            AutomationCondition::TimeWindow { after, before } => format!("between {after} and {before}"),
            AutomationCondition::RoomEmpty { room } => format!("nobody else is in {room}"),
            AutomationCondition::RoomOccupied { room } => format!("someone is in {room}"),
            AutomationCondition::DeviceIs { entity_id, state, .. } => {
                format!("{} is {state}", entity_label(home, entity_id))
            }
        })
        .collect();

    let mut out = if matches!(spec.trigger, AutomationTrigger::Time { .. } | AutomationTrigger::Sun { .. }) {
        format!("{then_text} {when_text}")
    } else {
        format!("{then_text} when {when_text}")
    };
    if !conds.is_empty() {
        out.push_str(", only if ");
        out.push_str(&conds.join(" and "));
    }
    out.push('.');
    upper_first(&out)
}

/// Normalize and validate an [`AutomationSpec`], returning a copy with trimmed
/// fields and an auto-generated description when blank.
pub fn normalize_spec(spec: &AutomationSpec, home: &Home) -> Result<AutomationSpec, &'static str> {
    let name = spec.name.trim().to_string();
    if name.is_empty() {
        return Err(codes::EMPTY_NAME);
    }
    if spec.actions.is_empty() {
        return Err(codes::INVALID_REQUEST);
    }
    let trigger = match &spec.trigger {
        AutomationTrigger::Time { at } => {
            let (h, m) = parse_hhmm(at).ok_or(codes::INVALID_REQUEST)?;
            AutomationTrigger::Time { at: format!("{h:02}:{m:02}") }
        }
        AutomationTrigger::Sun { event, offset_min } => {
            let event = event.trim().to_ascii_lowercase();
            if !matches!(event.as_str(), "sunrise" | "sunset") {
                return Err(codes::INVALID_REQUEST);
            }
            if !(-720..=720).contains(offset_min) {
                return Err(codes::INVALID_REQUEST);
            }
            AutomationTrigger::Sun { event, offset_min: *offset_min }
        }
        AutomationTrigger::RoomEnter { person, room, for_s } => {
            let (person, room) = (person.trim().to_string(), room.trim().to_string());
            if person.is_empty() || room.is_empty() {
                return Err(codes::INVALID_REQUEST);
            }
            AutomationTrigger::RoomEnter { person, room, for_s: *for_s }
        }
        AutomationTrigger::RoomLeave { person, room, for_s } => {
            let (person, room) = (person.trim().to_string(), room.trim().to_string());
            if person.is_empty() || room.is_empty() {
                return Err(codes::INVALID_REQUEST);
            }
            AutomationTrigger::RoomLeave { person, room, for_s: *for_s }
        }
        AutomationTrigger::ZoneEnter { person_entity, for_s } => {
            let p = person_entity.trim().to_string();
            if !p.starts_with("person.") || p.len() <= "person.".len() {
                return Err(codes::INVALID_REQUEST);
            }
            AutomationTrigger::ZoneEnter { person_entity: p, for_s: *for_s }
        }
        AutomationTrigger::ZoneLeave { person_entity, for_s } => {
            let p = person_entity.trim().to_string();
            if !p.starts_with("person.") || p.len() <= "person.".len() {
                return Err(codes::INVALID_REQUEST);
            }
            AutomationTrigger::ZoneLeave { person_entity: p, for_s: *for_s }
        }
        AutomationTrigger::DeviceState { device_id, entity_id, to, for_s } => {
            let (eid, to) = (entity_id.trim().to_string(), to.trim().to_string());
            if !eid.contains('.') || to.is_empty() {
                return Err(codes::INVALID_REQUEST);
            }
            AutomationTrigger::DeviceState { device_id: *device_id, entity_id: eid, to, for_s: *for_s }
        }
    };

    let mut conditions = Vec::with_capacity(spec.conditions.len());
    for c in &spec.conditions {
        conditions.push(match c {
            AutomationCondition::AfterSunset => AutomationCondition::AfterSunset,
            AutomationCondition::BeforeSunset => AutomationCondition::BeforeSunset,
            AutomationCondition::TimeWindow { after, before } => {
                let (ah, am) = parse_hhmm(after).ok_or(codes::INVALID_REQUEST)?;
                let (bh, bm) = parse_hhmm(before).ok_or(codes::INVALID_REQUEST)?;
                AutomationCondition::TimeWindow { after: format!("{ah:02}:{am:02}"), before: format!("{bh:02}:{bm:02}") }
            }
            AutomationCondition::RoomEmpty { room } => {
                let room = room.trim().to_string();
                if room.is_empty() {
                    return Err(codes::INVALID_REQUEST);
                }
                AutomationCondition::RoomEmpty { room }
            }
            AutomationCondition::RoomOccupied { room } => {
                let room = room.trim().to_string();
                if room.is_empty() {
                    return Err(codes::INVALID_REQUEST);
                }
                AutomationCondition::RoomOccupied { room }
            }
            AutomationCondition::DeviceIs { device_id, entity_id, state } => {
                let (eid, state) = (entity_id.trim().to_string(), state.trim().to_string());
                if !eid.contains('.') || state.is_empty() {
                    return Err(codes::INVALID_REQUEST);
                }
                AutomationCondition::DeviceIs { device_id: *device_id, entity_id: eid, state }
            }
        });
    }

    let mut actions = Vec::with_capacity(spec.actions.len());
    for a in &spec.actions {
        actions.push(match a {
            AutomationAction::DeviceAction { device_id, entity_id, action, value } => {
                let (eid, act) = (entity_id.trim().to_string(), action.trim().to_string());
                if !eid.contains('.') || act.is_empty() {
                    return Err(codes::INVALID_REQUEST);
                }
                let probe = Action { external_id: eid.clone(), action: act.clone(), value: *value, saturation: None, option: None };
                if home_assistant::service_for(&probe).is_none() {
                    return Err(codes::UNSUPPORTED_ACTION);
                }
                AutomationAction::DeviceAction { device_id: *device_id, entity_id: eid, action: act, value: *value }
            }
            AutomationAction::Delay { seconds } => {
                if *seconds == 0 || *seconds > 86_400 {
                    return Err(codes::INVALID_REQUEST);
                }
                AutomationAction::Delay { seconds: *seconds }
            }
        });
    }

    let mut normalized = AutomationSpec {
        name,
        description: spec.description.trim().to_string(),
        trigger,
        conditions,
        actions,
    };
    if normalized.description.is_empty() {
        normalized.description = auto_description(&normalized, home);
    }
    Ok(normalized)
}

/// Every spelling presence may use for the room a rule calls `room`. The
/// sensors carry the name set on the scanner, and Home Assistant compares it
/// exactly, so a rule lists the room's name, its aliases (a renamed room keeps
/// its old name as one) and the scanners' own spellings of any of those.
fn room_spellings(home: &Home, reported: &[String], room: &str) -> Vec<String> {
    let mut names = Vec::new();
    match home.room_named(room) {
        Some(r) => {
            names.push(r.name.clone());
            // An alias that is another room's name means that other room.
            let own = |a: &&String| home.room_named(a).is_some_and(|x| x.id == r.id);
            names.extend(r.aliases.iter().filter(own).cloned());
        }
        None => names.push(room.to_string()),
    }
    let keys: Vec<String> = names.iter().map(|n| room_key(n)).filter(|k| !k.is_empty()).collect();
    let mut heard: Vec<&String> = reported.iter().filter(|n| keys.contains(&room_key(n))).collect();
    heard.sort();
    for n in heard {
        if !names.contains(n) {
            names.push(n.clone());
        }
    }
    names
}

/// One name as a string, several as a list: Home Assistant takes both.
fn one_or_many(mut names: Vec<String>) -> Value {
    if names.len() == 1 {
        json!(names.remove(0))
    } else {
        json!(names)
    }
}

/// How many people `occupants` puts in a room, compared with `test`.
fn occupied_template(presence_entity: &str, names: &[String], test: &str) -> String {
    let mut names: Vec<String> = names.iter().map(|n| format!("'{}'", escape_jinja(&n.to_lowercase()))).collect();
    names.dedup();
    format!(
        "{{{{ (state_attr('{}', 'occupants') or {{}}).values() | map('lower') | select('in', [{}]) | list | length {test} }}}}",
        escape_jinja(presence_entity),
        names.join(", ")
    )
}

/// The rooms a rule names, to read or rename.
fn rooms_mut(spec: &mut AutomationSpec) -> Vec<&mut String> {
    let mut out = Vec::new();
    if let AutomationTrigger::RoomEnter { room, .. } | AutomationTrigger::RoomLeave { room, .. } = &mut spec.trigger {
        out.push(room);
    }
    for c in &mut spec.conditions {
        if let AutomationCondition::RoomEmpty { room } | AutomationCondition::RoomOccupied { room } = c {
            out.push(room);
        }
    }
    out
}

/// After room `id` was renamed, got other aliases or took in another room:
/// give the rules that use it its current name, and send them to Home
/// Assistant again so they match everything the room is now called.
pub async fn room_changed(app: &Arc<App>, id: i64) {
    let now = arbitrator_core::now();
    let work = app
        .db(move |c| {
            let home = home::load_home(c, false)?;
            let Some(name) = home.rooms.iter().find(|r| r.id == id).map(|r| r.name.clone()) else {
                return Ok((home, Vec::new()));
            };
            let mut rules = Vec::new();
            for (rule, body) in house::list_rules(c, house::AUTOMATION_KIND)? {
                let Ok(old) = serde_json::from_value::<AutomationSpec>(body) else { continue };
                let mut spec = old.clone();
                let mut uses = false;
                for room in rooms_mut(&mut spec) {
                    if home.room_named(room).is_some_and(|r| r.id == id) {
                        room.clone_from(&name);
                        uses = true;
                    }
                }
                if !uses {
                    continue;
                }
                if spec != old {
                    // A description we wrote names the old room; write it again.
                    if old.description == auto_description(&old, &home) {
                        spec.description = auto_description(&spec, &home);
                    }
                    if let Ok(body) = serde_json::to_value(&spec) {
                        house::set_rule(c, &rule, house::AUTOMATION_KIND, &body, now)?;
                    }
                }
                rules.push((rule, spec));
            }
            Ok((home, rules))
        })
        .await;
    let (home, rules) = match work {
        Ok(x) => x,
        Err(e) => {
            tracing::warn!(room = id, "could not update the automations for this room: {e:#}");
            return;
        }
    };
    if rules.is_empty() || app.voice.config().ha.is_none() {
        return;
    }
    // Home Assistant can take a while; the rename doesn't wait for it.
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let tracker = &app.presence.tracker;
        for (rule, spec) in rules {
            let Ok(config) = compile_ha_config(&rule, &spec, &home, tracker.entity_id(), &tracker.reported_rooms()) else {
                continue;
            };
            let path = format!("/api/config/automation/config/{rule}");
            // Only one that is still there: a POST would bring back a rule
            // that was deleted in Home Assistant.
            let res = match voice::ha(&app.voice, "GET", &path, None) {
                Ok((200, _)) => voice::ha(&app.voice, "POST", &path, Some(&config)),
                other => other,
            };
            match res {
                Ok((status, _)) if (200..300).contains(&status) => tracing::info!(id = %rule, "automation follows its room"),
                Ok((status, _)) => tracing::warn!(id = %rule, status, "Home Assistant did not take the room change"),
                Err(e) => tracing::warn!(id = %rule, "Home Assistant unreachable for a room change: {e:#}"),
            }
        }
    });
}

/// Compile a validated [`AutomationSpec`] into a Home Assistant automation
/// config JSON object suitable for `POST /api/config/automation/config/{id}`.
///
/// `reported` is how the scanners spell their rooms (see [`room_spellings`]).
pub fn compile_ha_config(
    id: &str,
    spec: &AutomationSpec,
    home: &Home,
    presence_entity: &str,
    reported: &[String],
) -> Result<Value, &'static str> {
    let spec = normalize_spec(spec, home)?;
    let presence_entity = if presence_entity.trim().is_empty() { "sensor.homevoice_room" } else { presence_entity.trim() };

    let trigger = match &spec.trigger {
        AutomationTrigger::Time { at } => {
            let (h, m) = parse_hhmm(at).ok_or(codes::INVALID_REQUEST)?;
            json!({ "trigger": "time", "at": format_hhmm00(h, m) })
        }
        AutomationTrigger::Sun { event, offset_min } => {
            let mut obj = Map::new();
            obj.insert("trigger".into(), json!("sun"));
            obj.insert("event".into(), json!(event));
            if *offset_min != 0 {
                obj.insert("offset".into(), json!(format_offset(*offset_min)));
            }
            Value::Object(obj)
        }
        AutomationTrigger::RoomEnter { person, room, for_s } => {
            let mut obj = Map::new();
            obj.insert("trigger".into(), json!("state"));
            obj.insert("entity_id".into(), json!(presence::tracker::person_entity_id(person)));
            obj.insert("to".into(), one_or_many(room_spellings(home, reported, room)));
            if *for_s > 0 {
                obj.insert("for".into(), json!(format_hms(*for_s)));
            }
            Value::Object(obj)
        }
        AutomationTrigger::RoomLeave { person, room, for_s } => {
            let mut obj = Map::new();
            obj.insert("trigger".into(), json!("state"));
            obj.insert("entity_id".into(), json!(presence::tracker::person_entity_id(person)));
            obj.insert("from".into(), one_or_many(room_spellings(home, reported, room)));
            // Turning the phone's beacon off isn't leaving.
            obj.insert("not_to".into(), json!(crate::presence::UNKNOWN));
            if *for_s > 0 {
                obj.insert("for".into(), json!(format_hms(*for_s)));
            }
            Value::Object(obj)
        }
        AutomationTrigger::ZoneEnter { person_entity, for_s } => {
            let mut options = Map::new();
            options.insert("zone".into(), json!("zone.home"));
            if *for_s > 0 {
                options.insert("for".into(), json!(format_hms(*for_s)));
            }
            json!({
                "trigger": "zone.entered",
                "target": { "entity_id": person_entity },
                "options": Value::Object(options),
            })
        }
        AutomationTrigger::ZoneLeave { person_entity, for_s } => {
            let mut options = Map::new();
            options.insert("zone".into(), json!("zone.home"));
            if *for_s > 0 {
                options.insert("for".into(), json!(format_hms(*for_s)));
            }
            json!({
                "trigger": "zone.left",
                "target": { "entity_id": person_entity },
                "options": Value::Object(options),
            })
        }
        AutomationTrigger::DeviceState { entity_id, to, for_s, .. } => {
            let mut obj = Map::new();
            obj.insert("trigger".into(), json!("state"));
            obj.insert("entity_id".into(), json!(entity_id));
            obj.insert("to".into(), json!(to));
            if *for_s > 0 {
                obj.insert("for".into(), json!(format_hms(*for_s)));
            }
            Value::Object(obj)
        }
    };

    let mut conditions = Vec::with_capacity(spec.conditions.len());
    for c in &spec.conditions {
        let v = match c {
            AutomationCondition::AfterSunset => {
                json!({ "condition": "state", "entity_id": "sun.sun", "state": "below_horizon" })
            }
            AutomationCondition::BeforeSunset => {
                json!({ "condition": "state", "entity_id": "sun.sun", "state": "above_horizon" })
            }
            AutomationCondition::TimeWindow { after, before } => {
                let (ah, am) = parse_hhmm(after).ok_or(codes::INVALID_REQUEST)?;
                let (bh, bm) = parse_hhmm(before).ok_or(codes::INVALID_REQUEST)?;
                json!({ "condition": "time", "after": format_hhmm00(ah, am), "before": format_hhmm00(bh, bm) })
            }
            AutomationCondition::RoomEmpty { room } => {
                let tpl = occupied_template(presence_entity, &room_spellings(home, reported, room), "== 0");
                json!({ "condition": "template", "value_template": tpl })
            }
            AutomationCondition::RoomOccupied { room } => {
                let tpl = occupied_template(presence_entity, &room_spellings(home, reported, room), "> 0");
                json!({ "condition": "template", "value_template": tpl })
            }
            AutomationCondition::DeviceIs { entity_id, state, .. } => {
                json!({ "condition": "state", "entity_id": entity_id, "state": state })
            }
        };
        conditions.push(v);
    }

    let mut actions = Vec::with_capacity(spec.actions.len());
    for a in &spec.actions {
        let v = match a {
            AutomationAction::DeviceAction { entity_id, action, value, .. } => {
                let probe = Action { external_id: entity_id.clone(), action: action.clone(), value: *value, saturation: None, option: None };
                let (domain, service, data) = home_assistant::service_for(&probe).ok_or(codes::UNSUPPORTED_ACTION)?;
                let mut obj = Map::new();
                obj.insert("action".into(), json!(format!("{domain}.{service}")));
                obj.insert("target".into(), json!({ "entity_id": entity_id }));
                if data.as_object().is_some_and(|m| !m.is_empty()) {
                    obj.insert("data".into(), data);
                }
                Value::Object(obj)
            }
            AutomationAction::Delay { seconds } => json!({ "delay": format_hms(*seconds) }),
        };
        actions.push(v);
    }

    Ok(json!({
        "id": id,
        "alias": spec.name,
        "description": spec.description,
        "mode": "single",
        "triggers": [trigger],
        "conditions": conditions,
        "actions": actions,
    }))
}

#[derive(Debug, Clone)]
struct HaAutoState {
    entity_id: String,
    config_id: Option<String>,
    name: String,
    enabled: bool,
    last_triggered: Option<String>,
}

fn parse_ha_states(states: &Value) -> (Vec<HaAutoState>, Vec<HaPerson>) {
    let mut autos = Vec::new();
    let mut people = Vec::new();
    for s in states.as_array().into_iter().flatten() {
        let Some(entity_id) = s["entity_id"].as_str() else { continue };
        let attrs = &s["attributes"];
        let friendly = attrs["friendly_name"].as_str().unwrap_or(entity_id).to_string();
        if entity_id.starts_with("automation.") {
            let config_id = attrs["id"].as_str().filter(|id| !id.is_empty()).map(str::to_string);
            let last_triggered = attrs["last_triggered"].as_str().filter(|t| !t.is_empty()).map(str::to_string);
            autos.push(HaAutoState {
                entity_id: entity_id.to_string(),
                config_id,
                name: friendly,
                enabled: s["state"].as_str() == Some("on"),
                last_triggered,
            });
        } else if entity_id.starts_with("person.") {
            people.push(HaPerson { entity_id: entity_id.to_string(), name: friendly });
        }
    }
    people.sort_by_key(|p| p.name.to_lowercase());
    (autos, people)
}

fn db_auto_states(home: &Home) -> (Vec<HaAutoState>, HashMap<String, i64>) {
    let mut states = Vec::new();
    let mut dev_ids = HashMap::new();
    for d in &home.devices {
        for e in &d.entities {
            if e.domain == "automation" {
                dev_ids.insert(e.id.clone(), d.id);
                let (config_id, enabled, last_triggered) = match &e.state {
                    Some(st) => (
                        st.attributes.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
                        st.value == "on",
                        st.attributes.get("last_triggered").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
                    ),
                    None => (None, false, None),
                };
                states.push(HaAutoState {
                    entity_id: e.id.clone(),
                    config_id,
                    name: d.name.clone(),
                    enabled,
                    last_triggered,
                });
            }
        }
    }
    (states, dev_ids)
}

fn origin_rank(origin: &str) -> u8 {
    match origin {
        ORIGIN_ARBITRATOR => 0,
        ORIGIN_LEGACY => 1,
        _ => 2,
    }
}

fn presence_people_list(saved_phones: &[phones::Phone], app: &App) -> Vec<String> {
    let mut set = BTreeSet::new();
    for p in saved_phones {
        let n = p.name.trim();
        if !n.is_empty() {
            set.insert(n.to_string());
        }
    }
    let live = presence::parse(&app.presence.tracker.people());
    for p in live.people {
        if let Some(n) = p.name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            set.insert(n);
        }
    }
    let mut out: Vec<String> = set.into_iter().collect();
    out.sort_by_key(|n| n.to_lowercase());
    out
}

/// Every automation and person in the shape of `/api/states`, without the rest
/// of the house's states.
const AUTOMATIONS_TEMPLATE: &str = "[{% for s in states.automation | list + states.person | list %}\
{% set t = s.attributes.get('last_triggered') %}\
{\"entity_id\": {{ s.entity_id | tojson }}, \"state\": {{ s.state | tojson }}, \"attributes\": {\
\"friendly_name\": {{ s.attributes.get('friendly_name') | tojson }}, \
\"id\": {{ s.attributes.get('id') | tojson }}, \
\"last_triggered\": {{ (t if t is none or t is string else t.isoformat()) | tojson }}}}\
{% if not loop.last %},{% endif %}{% endfor %}]";

/// The automations and people Home Assistant has right now.
fn ha_states(app: &App) -> anyhow::Result<(Vec<HaAutoState>, Vec<HaPerson>)> {
    let tpl = json!({ "template": AUTOMATIONS_TEMPLATE });
    if let (200, body) = voice::ha(&app.voice, "POST", "/api/template", Some(&tpl))? {
        if let Ok(states @ Value::Array(_)) = serde_json::from_str(body.trim()) {
            return Ok(parse_ha_states(&states));
        }
    }
    // Templates need an administrator's token, the states don't.
    let (status, body) = voice::ha(&app.voice, "GET", "/api/states", None)?;
    anyhow::ensure!(status == 200, "HA answered {status} for its states");
    Ok(parse_ha_states(&serde_json::from_str(&body)?))
}

/// The config ids of every automation Home Assistant has right now,
/// enabled or not.
fn ha_automation_ids(app: &App) -> anyhow::Result<Vec<String>> {
    let (autos, _) = ha_states(app)?;
    Ok(autos.into_iter().filter_map(|a| a.config_id).collect())
}

fn fetch_ha_description(app: &App, config_id: &str) -> Option<String> {
    let (status, body) = voice::ha(&app.voice, "GET", &format!("/api/config/automation/config/{config_id}"), None).ok()?;
    if status != 200 {
        return None;
    }
    let v: Value = serde_json::from_str(&body).ok()?;
    v["description"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn resolve_entity_id(app: &App, home: &Home, id: &str) -> Option<String> {
    if id.starts_with("automation.") {
        return Some(id.to_string());
    }
    if app.voice.config().ha.is_some() {
        if let Ok((autos, _)) = ha_states(app) {
            if let Some(a) = autos.iter().find(|a| a.config_id.as_deref() == Some(id) || a.entity_id == id) {
                return Some(a.entity_id.clone());
            }
        }
    }
    let (autos, _) = db_auto_states(home);
    autos.iter().find(|a| a.config_id.as_deref() == Some(id) || a.entity_id == id).map(|a| a.entity_id.clone())
}

// ---------- Handlers ----------

async fn list(State(app): State<Arc<App>>) -> Response {
    let ha_configured = app.voice.config().ha.is_some();
    let db_data = app
        .db(|c| {
            let home = home::load_home(c, false)?;
            let saved = house::list_rules(c, house::AUTOMATION_KIND)?;
            let saved_phones = phones::list(c)?;
            Ok((home, saved, saved_phones, (room_rules::saved_ids(c)?, home::lights_follow(c)?, room_rules::off_after(c)?)))
        })
        .await;
    let (home, saved_raw, saved_phones, (saved_room_rules, lights_follow, off_after)) = match db_data {
        Ok(x) => x,
        Err(e) => return internal(e),
    };
    let presence_people = presence_people_list(&saved_phones, &app);
    let saved: Vec<(String, AutomationSpec)> = saved_raw
        .into_iter()
        .filter_map(|(id, body)| serde_json::from_value::<AutomationSpec>(body).ok().map(|s| (id, s)))
        .collect();
    let (db_states, dev_ids) = db_auto_states(&home);

    let a = app.clone();
    let ha_fetch = tokio::task::spawn_blocking(move || -> (Vec<HaAutoState>, Vec<HaPerson>, HashMap<String, String>) {
        if a.voice.config().ha.is_none() {
            return (Vec::new(), Vec::new(), HashMap::new());
        }
        let Ok((autos, people)) = ha_states(&a) else {
            return (Vec::new(), Vec::new(), HashMap::new());
        };
        let mut legacy_descs = HashMap::new();
        for auto in &autos {
            if let Some(cid) = &auto.config_id {
                if cid.starts_with(LEGACY_PREFIX) {
                    if let Some(desc) = fetch_ha_description(&a, cid) {
                        legacy_descs.insert(cid.clone(), desc);
                    }
                }
            }
        }
        (autos, people, legacy_descs)
    })
    .await;

    let (ha_states, ha_people, legacy_descs) = match ha_fetch {
        Ok(x) => x,
        Err(e) => return internal(e),
    };
    let asked_ha = !ha_states.is_empty();
    let live = if asked_ha { ha_states } else { db_states };

    let mut by_config_id: HashMap<String, &HaAutoState> = HashMap::new();
    for s in &live {
        if let Some(cid) = &s.config_id {
            by_config_id.insert(cid.clone(), s);
        }
    }

    let mut items = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for (id, spec) in saved {
        let st = by_config_id.get(&id).copied();
        let entity_id = st.map(|s| s.entity_id.clone());
        let device_id = entity_id.as_ref().and_then(|eid| dev_ids.get(eid).copied());
        let desc = if spec.description.trim().is_empty() { auto_description(&spec, &home) } else { spec.description.clone() };
        seen_ids.insert(id.clone());
        items.push(AutomationItem {
            id,
            entity_id,
            device_id,
            name: spec.name.clone(),
            description: desc,
            origin: ORIGIN_ARBITRATOR.to_string(),
            enabled: st.is_some_and(|s| s.enabled),
            last_triggered: st.and_then(|s| s.last_triggered.clone()),
            spec: Some(spec),
        });
    }

    for st in &live {
        let id = st.config_id.clone().unwrap_or_else(|| st.entity_id.clone());
        if seen_ids.contains(&id) || room_rules::is_room_rule(&id) {
            continue;
        }
        let origin = if id.starts_with(LEGACY_PREFIX) {
            ORIGIN_LEGACY
        } else if id.starts_with(MANAGED_PREFIX) {
            ORIGIN_ARBITRATOR
        } else {
            ORIGIN_HA
        };
        let description = legacy_descs.get(&id).cloned().unwrap_or_default();
        items.push(AutomationItem {
            id,
            entity_id: Some(st.entity_id.clone()),
            device_id: dev_ids.get(&st.entity_id).copied(),
            name: st.name.clone(),
            description,
            origin: origin.to_string(),
            enabled: st.enabled,
            last_triggered: st.last_triggered.clone(),
            spec: None,
        });
    }

    items.sort_by_key(|a| (origin_rank(&a.origin), a.name.to_lowercase()));
    let room_rules = room_rules::list(&home, &lights_follow, &saved_room_rules, asked_ha.then_some(&by_config_id));
    Json(AutomationsResponse { automations: items, ha_people, presence_people, ha_configured, room_rules, off_after_min: Some(off_after) }).into_response()
}

async fn save_impl(app: Arc<App>, id: Option<String>, spec: AutomationSpec) -> Response {
    if app.voice.config().ha.is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, codes::AUTOMATIONS_OFF);
    }
    if let Some(ref existing) = id {
        if !is_valid_managed_id(existing) {
            return error(StatusCode::UNPROCESSABLE_ENTITY, codes::INVALID_REQUEST);
        }
    }
    let db_data = app
        .db(|c| {
            let home = home::load_home(c, false)?;
            let existing: Vec<String> = house::list_rules(c, house::AUTOMATION_KIND)?.into_iter().map(|(k, _)| k).collect();
            Ok((home, existing))
        })
        .await;
    let (home, mut existing) = match db_data {
        Ok(x) => x,
        Err(e) => return internal(e),
    };
    let id = match id {
        Some(id) => id,
        None => {
            // Arbitrator's own list can be behind HA's, for example after the
            // database was reset, and saving under an id HA already has would
            // overwrite that automation. So every id HA knows is taken too.
            let a = app.clone();
            match tokio::task::spawn_blocking(move || ha_automation_ids(&a)).await {
                Ok(Ok(ids)) => existing.extend(ids),
                Ok(Err(e)) => {
                    tracing::warn!("HA unreachable while picking an automation id: {e:#}");
                    return error(StatusCode::BAD_GATEWAY, codes::SOURCE_UNREACHABLE);
                }
                Err(e) => return internal(e),
            }
            existing.extend(db_auto_states(&home).0.into_iter().filter_map(|s| s.config_id));
            slug_for(&spec.name, &existing)
        }
    };
    let normalized = match normalize_spec(&spec, &home) {
        Ok(s) => s,
        Err(code) => return error(StatusCode::UNPROCESSABLE_ENTITY, code),
    };
    let presence_entity = app.presence.tracker.entity_id().to_string();
    let ha_config = match compile_ha_config(&id, &normalized, &home, &presence_entity, &app.presence.tracker.reported_rooms()) {
        Ok(v) => v,
        Err(code) => return error(StatusCode::UNPROCESSABLE_ENTITY, code),
    };

    let a = app.clone();
    let ha_id = id.clone();
    let ha_res = tokio::task::spawn_blocking(move || {
        voice::ha(&a.voice, "POST", &format!("/api/config/automation/config/{ha_id}"), Some(&ha_config))
    })
    .await;
    match ha_res {
        Ok(Ok((status, body))) if (200..300).contains(&status) => {
            tracing::info!(id = %id, status, "automation saved to Home Assistant");
            let _ = body;
        }
        Ok(Ok((status, body))) => {
            tracing::warn!(id = %id, status, body = %body.chars().take(240).collect::<String>(), "HA refused automation");
            return error(StatusCode::BAD_GATEWAY, codes::SOURCE_ERROR);
        }
        Ok(Err(e)) => {
            tracing::warn!(id = %id, "HA unreachable while saving automation: {e:#}");
            return error(StatusCode::BAD_GATEWAY, codes::SOURCE_UNREACHABLE);
        }
        Err(e) => return internal(e),
    }

    let body = match serde_json::to_value(&normalized) {
        Ok(v) => v,
        Err(e) => return internal(e),
    };
    let save_id = id.clone();
    let now = arbitrator_core::now();
    if let Err(e) = app.db(move |c| house::set_rule(c, &save_id, house::AUTOMATION_KIND, &body, now)).await {
        return internal(e);
    }

    let entity_id = tokio::task::spawn_blocking({
        let (a, h, id) = (app.clone(), home.clone(), id.clone());
        move || resolve_entity_id(&a, &h, &id)
    })
    .await
    .ok()
    .flatten();

    Json(AutomationItem {
        id,
        entity_id,
        device_id: None,
        name: normalized.name.clone(),
        description: normalized.description.clone(),
        origin: ORIGIN_ARBITRATOR.to_string(),
        enabled: true,
        last_triggered: None,
        spec: Some(normalized),
    })
    .into_response()
}

async fn create(State(app): State<Arc<App>>, body: Result<Json<AutomationSpec>, JsonRejection>) -> Response {
    let Json(spec) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    save_impl(app, None, spec).await
}

async fn update(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    body: Result<Json<AutomationSpec>, JsonRejection>,
) -> Response {
    let Json(spec) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    save_impl(app, Some(id), spec).await
}

async fn remove(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    if !is_deletable_id(&id) {
        return error(StatusCode::UNPROCESSABLE_ENTITY, codes::INVALID_REQUEST);
    }
    if app.voice.config().ha.is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, codes::AUTOMATIONS_OFF);
    }
    let a = app.clone();
    let ha_id = id.clone();
    let ha_res = tokio::task::spawn_blocking(move || {
        voice::ha(&a.voice, "DELETE", &format!("/api/config/automation/config/{ha_id}"), None)
    })
    .await;
    match ha_res {
        Ok(Ok((status, _))) if (200..300).contains(&status) || status == 404 => {}
        Ok(Ok((status, body))) => {
            tracing::warn!(id = %id, status, body = %body.chars().take(240).collect::<String>(), "HA refused automation delete");
            return error(StatusCode::BAD_GATEWAY, codes::SOURCE_ERROR);
        }
        Ok(Err(e)) => {
            tracing::warn!(id = %id, "HA unreachable while deleting automation: {e:#}");
            return error(StatusCode::BAD_GATEWAY, codes::SOURCE_UNREACHABLE);
        }
        Err(e) => return internal(e),
    }
    if let Err(e) = app.db(move |c| house::delete_rule(c, &id)).await {
        return internal(e);
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn call_service(app: Arc<App>, id: String, service: &'static str) -> Response {
    if app.voice.config().ha.is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, codes::AUTOMATIONS_OFF);
    }
    let home = match app.db(|c| home::load_home(c, false)).await {
        Ok(h) => h,
        Err(e) => return internal(e),
    };
    let a = app.clone();
    let res = tokio::task::spawn_blocking(move || {
        let Some(entity_id) = resolve_entity_id(&a, &home, &id) else {
            return Err((StatusCode::NOT_FOUND, codes::NOT_FOUND));
        };
        let body = json!({ "entity_id": entity_id });
        match voice::ha(&a.voice, "POST", &format!("/api/services/automation/{service}"), Some(&body)) {
            Ok((status, _)) if (200..300).contains(&status) => Ok(()),
            Ok((status, body)) => {
                tracing::warn!(entity = %entity_id, service, status, body = %body.chars().take(200).collect::<String>(), "HA automation service failed");
                Err((StatusCode::BAD_GATEWAY, codes::SOURCE_ERROR))
            }
            Err(e) => {
                tracing::warn!(entity = %entity_id, service, "HA unreachable: {e:#}");
                Err((StatusCode::BAD_GATEWAY, codes::SOURCE_UNREACHABLE))
            }
        }
    })
    .await;
    match res {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err((status, code))) => error(status, code),
        Err(e) => internal(e),
    }
}

async fn set_state(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    body: Result<Json<AutomationStatePatch>, JsonRejection>,
) -> Response {
    let Json(patch) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let service = if patch.enabled { "turn_on" } else { "turn_off" };
    call_service(app, id, service).await
}

async fn run_now(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    call_service(app, id, "trigger").await
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrator_api::{Device, Entity};

    fn test_home() -> Home {
        Home {
            houses: vec![],
            floors: vec![],
            rooms: vec![],
            devices: vec![
                Device {
                    id: 1,
                    name: "Porch Lights".into(),
                    aliases: vec![],
                    room_id: None,
                    kind: "light".into(),
                    hidden: false,
                    entities: vec![Entity {
                        id: "light.porch".into(),
                        source: "ha".into(),
                        name: "Porch Lights".into(),
                        domain: "light".into(),
                        actions: vec!["turn_on".into(), "turn_off".into()],
                        via: vec![],
                        controls: Default::default(),
                        state: None,
                    }],
                },
                Device {
                    id: 2,
                    name: "Loft Fan Light".into(),
                    aliases: vec![],
                    room_id: None,
                    kind: "light".into(),
                    hidden: false,
                    entities: vec![Entity {
                        id: "light.loft_fan2".into(),
                        source: "ha".into(),
                        name: "Loft Fan Light".into(),
                        domain: "light".into(),
                        actions: vec!["turn_on".into(), "turn_off".into(), "set_brightness".into()],
                        via: vec![],
                        controls: Default::default(),
                        state: None,
                    }],
                },
            ],
            synced_at: None,
        }
    }

    #[test]
    fn ids_and_slugs_are_validated() {
        assert_eq!(slug_for("Arriving home!", &[]), "arbitrator_arriving_home");
        assert_eq!(
            slug_for("Arriving home", &["arbitrator_arriving_home".into()]),
            "arbitrator_arriving_home_2"
        );
        assert!(is_valid_managed_id("arbitrator_loft_on"));
        assert!(!is_valid_managed_id("homevoice_arriving_home"));
        assert!(!is_valid_managed_id("arbitrator_"));
        assert!(!is_valid_managed_id("arbitrator_Bad"));
        assert!(!is_valid_managed_id("my_manual_rule"));
        assert!(is_deletable_id("arbitrator_loft_on"));
        assert!(is_deletable_id("homevoice_arriving_home"));
        assert!(!is_deletable_id("my_manual_rule"));
    }

    #[test]
    fn compiles_all_four_meathandler_automations() {
        let h = test_home();

        let arrive = AutomationSpec {
            name: "Arriving home".into(),
            description: String::new(),
            trigger: AutomationTrigger::ZoneEnter { person_entity: "person.enoch".into(), for_s: 0 },
            conditions: vec![AutomationCondition::AfterSunset],
            actions: vec![
                AutomationAction::DeviceAction { device_id: 1, entity_id: "light.porch".into(), action: "turn_on".into(), value: None },
                AutomationAction::Delay { seconds: 600 },
                AutomationAction::DeviceAction { device_id: 1, entity_id: "light.porch".into(), action: "turn_off".into(), value: None },
            ],
        };
        let v = compile_ha_config("arbitrator_arriving_home", &arrive, &h, "sensor.homevoice_room", &[]).unwrap();
        assert_eq!(v["triggers"][0]["trigger"], "zone.entered");
        assert_eq!(v["triggers"][0]["target"]["entity_id"], "person.enoch");
        assert_eq!(v["conditions"][0]["state"], "below_horizon");
        assert_eq!(v["actions"][0]["action"], "light.turn_on");
        assert_eq!(v["actions"][1]["delay"], "00:10:00");
        assert_eq!(v["actions"][2]["action"], "light.turn_off");
        assert!(v["description"].as_str().unwrap().contains("Porch Lights"));

        let leave = AutomationSpec {
            name: "Leaving home".into(),
            description: "Porch lights off when Enoch leaves.".into(),
            trigger: AutomationTrigger::ZoneLeave { person_entity: "person.enoch".into(), for_s: 60 },
            conditions: vec![],
            actions: vec![AutomationAction::DeviceAction {
                device_id: 1,
                entity_id: "light.porch".into(),
                action: "turn_off".into(),
                value: None,
            }],
        };
        let v = compile_ha_config("arbitrator_leaving_home", &leave, &h, "sensor.homevoice_room", &[]).unwrap();
        assert_eq!(v["triggers"][0]["trigger"], "zone.left");
        assert_eq!(v["triggers"][0]["options"]["for"], "00:01:00");
        assert_eq!(v["description"], "Porch lights off when Enoch leaves.");

        let loft_on = AutomationSpec {
            name: "Loft light on when I enter".into(),
            description: String::new(),
            trigger: AutomationTrigger::RoomEnter { person: "Enoch".into(), room: "Loft".into(), for_s: 0 },
            conditions: vec![
                AutomationCondition::AfterSunset,
                AutomationCondition::DeviceIs { device_id: 2, entity_id: "light.loft_fan2".into(), state: "off".into() },
            ],
            actions: vec![AutomationAction::DeviceAction {
                device_id: 2,
                entity_id: "light.loft_fan2".into(),
                action: "turn_on".into(),
                value: None,
            }],
        };
        let v = compile_ha_config("arbitrator_loft_on", &loft_on, &h, "sensor.homevoice_room", &[]).unwrap();
        assert_eq!(v["triggers"][0]["entity_id"], "sensor.homevoice_room_enoch");
        assert_eq!(v["triggers"][0]["to"], "Loft");
        assert_eq!(v["conditions"].as_array().unwrap().len(), 2);

        let loft_off = AutomationSpec {
            name: "Loft light off when I leave".into(),
            description: String::new(),
            trigger: AutomationTrigger::RoomLeave { person: "Enoch".into(), room: "Loft".into(), for_s: 30 },
            conditions: vec![
                AutomationCondition::DeviceIs { device_id: 2, entity_id: "light.loft_fan2".into(), state: "on".into() },
                AutomationCondition::RoomEmpty { room: "Loft".into() },
            ],
            actions: vec![AutomationAction::DeviceAction {
                device_id: 2,
                entity_id: "light.loft_fan2".into(),
                action: "turn_off".into(),
                value: None,
            }],
        };
        let v = compile_ha_config("arbitrator_loft_off", &loft_off, &h, "sensor.homevoice_room", &[]).unwrap();
        assert_eq!(v["triggers"][0]["from"], "Loft");
        assert_eq!(v["triggers"][0]["not_to"], "unknown");
        assert_eq!(v["triggers"][0]["for"], "00:00:30");
        assert_eq!(
            v["conditions"][1]["value_template"],
            "{{ (state_attr('sensor.homevoice_room', 'occupants') or {}).values() | map('lower') | select('in', ['loft']) | list | length == 0 }}"
        );
    }

    #[test]
    fn a_rule_lists_every_name_its_room_goes_by() {
        let room = |id, name: &str, aliases: &[&str]| arbitrator_api::Room {
            id,
            name: name.into(),
            house_id: 1,
            floor_id: None,
            floor: None,
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
            lights: vec![],
        };
        let mut h = test_home();
        h.rooms = vec![room(1, "Attic", &["Loft", "Den"]), room(2, "Den", &[])];
        let reported = ["loft".to_string(), "Kitchen".into(), "den".into()];
        // The old name, and the scanner's spelling of it, still count. "Den"
        // is another room, so this one doesn't answer to it.
        assert_eq!(room_spellings(&h, &reported, "Loft"), ["Attic", "Loft", "loft"]);
        assert_eq!(room_spellings(&h, &reported, "Den"), ["Den", "den"]);
        // A room Arbitrator doesn't know keeps the name in the rule.
        assert_eq!(room_spellings(&h, &reported, "Shed"), ["Shed"]);

        let spec = AutomationSpec {
            name: "Off".into(),
            description: String::new(),
            trigger: AutomationTrigger::RoomLeave { person: "Enoch".into(), room: "Attic".into(), for_s: 0 },
            conditions: vec![AutomationCondition::RoomEmpty { room: "Attic".into() }],
            actions: vec![AutomationAction::Delay { seconds: 1 }],
        };
        let v = compile_ha_config("arbitrator_off", &spec, &h, "sensor.homevoice_room", &reported).unwrap();
        assert_eq!(v["triggers"][0]["from"], json!(["Attic", "Loft", "loft"]));
        assert!(v["triggers"][0].get("for").is_none(), "no hold needed");
        assert!(v["conditions"][0]["value_template"].as_str().unwrap().contains("select('in', ['attic', 'loft'])"));
    }

    #[test]
    fn rejects_invalid_specs() {
        let h = test_home();
        let bad_time = AutomationSpec {
            name: "Bad".into(),
            description: String::new(),
            trigger: AutomationTrigger::Time { at: "25:00".into() },
            conditions: vec![],
            actions: vec![AutomationAction::Delay { seconds: 10 }],
        };
        assert_eq!(compile_ha_config("arbitrator_bad", &bad_time, &h, "sensor.homevoice_room", &[]), Err(codes::INVALID_REQUEST));

        let bad_action = AutomationSpec {
            name: "Bad action".into(),
            description: String::new(),
            trigger: AutomationTrigger::Time { at: "08:00".into() },
            conditions: vec![],
            actions: vec![AutomationAction::DeviceAction {
                device_id: 1,
                entity_id: "light.porch".into(),
                action: "unlock".into(),
                value: None,
            }],
        };
        assert_eq!(
            compile_ha_config("arbitrator_bad", &bad_action, &h, "sensor.homevoice_room", &[]),
            Err(codes::UNSUPPORTED_ACTION)
        );
    }
}
