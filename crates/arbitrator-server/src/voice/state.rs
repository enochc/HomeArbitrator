//! Questions about the house's current state ("is the porch light on",
//! "what's the loft at"), answered from the database in milliseconds instead
//! of asking Home Assistant's Assist or the model.

use arbitrator_api::{Device, Entity, Home};
use serde_json::Value;

use super::logic::{is_question, normalize_text};

const TEMP_WORDS: [&str; 9] = ["temperature", "temp", "warm", "cold", "hot", "cool", "degrees", "thermostat", "heat"];

/// The answer, or None when the question isn't about one known device.
pub fn state_answer(text: &str, home: &Home) -> Option<String> {
    if !is_question(text) {
        return None;
    }
    let t = normalize_text(text);
    let device = named_device(&t, &home.devices).or_else(|| climate_in_named_room(&t, home))?;
    let entity = pick_entity(&t, device)?;
    Some(describe(&t, device, entity))
}

/// The device whose name or alias is the longest one in the sentence.
fn named_device<'a>(t: &str, devices: &'a [Device]) -> Option<&'a Device> {
    devices
        .iter()
        .filter_map(|d| {
            std::iter::once(&d.name)
                .chain(&d.aliases)
                .filter(|n| mentions(t, n))
                .map(|n| n.len())
                .max()
                .map(|len| (d, len))
        })
        .max_by_key(|(_, len)| *len)
        .map(|(d, _)| d)
}

/// Whether the normalized sentence names `name`, every word of it, with
/// "light" and "lights" counted as the same word.
fn mentions(t: &str, name: &str) -> bool {
    let n = normalize_text(name);
    let words: Vec<&str> = n.split_whitespace().collect();
    !words.is_empty()
        && words.iter().all(|w| {
            let stem = w.strip_suffix('s').filter(|s| s.len() >= 3).unwrap_or(w);
            t.contains(&format!(" {stem} ")) || t.contains(&format!(" {stem}s "))
        })
}

/// "What's the loft at", "how warm is the office": the one thermostat in a
/// room the sentence names.
fn climate_in_named_room<'a>(t: &str, home: &'a Home) -> Option<&'a Device> {
    let temp_question = TEMP_WORDS.iter().any(|w| t.contains(&format!(" {w}"))) || t.trim_end().ends_with(" at");
    if !temp_question {
        return None;
    }
    let room = home.rooms.iter().find(|r| {
        std::iter::once(&r.name).chain(&r.aliases).any(|n| mentions(t, n))
    })?;
    let mut climates = home.devices.iter().filter(|d| d.room_id == Some(room.id) && d.kind == "climate");
    let first = climates.next()?;
    climates.next().is_none().then_some(first)
}

/// Which of a device's entities the question is about: "is the fan light on"
/// means the light; otherwise the one matching the device's kind.
fn pick_entity<'a>(t: &str, d: &'a Device) -> Option<&'a Entity> {
    let wants = |domain: &str, words: &[&str]| {
        words.iter().any(|w| t.contains(&format!(" {w} "))) && d.entities.iter().any(|e| e.domain == domain)
    };
    // "What's the office humidity": a sensor of that kind on the device.
    let by_class = d.entities.iter().find(|e| {
        e.domain == "sensor"
            && e.state.as_ref().and_then(|s| s.attributes.get("device_class")).and_then(Value::as_str).is_some_and(
                |c| ["humidity", "battery", "power", "energy", "illuminance"].contains(&c) && t.contains(&format!(" {c} ")),
            )
    });
    if by_class.is_some() {
        return by_class;
    }
    let domain = if d.entities.len() > 1 && wants("light", &["light", "lights", "lamp"]) {
        "light"
    } else if d.entities.len() > 1 && wants("fan", &["fan", "fans"]) {
        "fan"
    } else {
        d.kind.as_str()
    };
    d.entities.iter().find(|e| e.domain == domain).or_else(|| d.entities.first())
}

fn num(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_f64).map(|x| x.round() as i64)
}

fn describe(t: &str, d: &Device, e: &Entity) -> String {
    let name = &d.name;
    let Some(s) = &e.state else { return format!("I don't know the state of {name} yet.") };
    let a = &s.attributes;
    if matches!(s.value.as_str(), "unavailable" | "unknown") {
        return format!("{name} isn't responding right now.");
    }
    match e.domain.as_str() {
        "light" => {
            let detail = match num(a.get("brightness")) {
                Some(b) if s.value == "on" => format!(" at {} percent", (b as f64 / 255.0 * 100.0).round() as i64),
                _ => String::new(),
            };
            on_off(t, name, &s.value, &detail)
        }
        "fan" => {
            let detail = match num(a.get("percentage")) {
                Some(p) if s.value == "on" && p > 0 => format!(" at {p} percent"),
                _ => String::new(),
            };
            on_off(t, name, &s.value, &detail)
        }
        "switch" | "media_player" | "automation" => on_off(t, name, &s.value, ""),
        "lock" | "cover" => {
            let shown = s.value.replace('_', " ");
            match ["locked", "unlocked", "open", "closed"].iter().find(|w| t.contains(&format!(" {w} "))) {
                Some(w) => format!("{}, {name} is {shown}.", if s.value == *w { "Yes" } else { "No" }),
                None => format!("{name} is {shown}."),
            }
        }
        "climate" => {
            let now = num(a.get("current_temperature"));
            let set = match (num(a.get("temperature")), num(a.get("target_temp_low")), num(a.get("target_temp_high"))) {
                (Some(x), _, _) => Some(format!("set to {x}")),
                (None, Some(lo), Some(hi)) => Some(format!("set between {lo} and {hi}")),
                _ => None,
            };
            let doing = match a.get("hvac_action").and_then(Value::as_str) {
                Some("heating") => ", heating",
                Some("cooling") => ", cooling",
                _ => "",
            };
            match (s.value.as_str(), set, now) {
                ("off", _, Some(n)) => format!("{name} is off, and it's {n} degrees."),
                (_, Some(set), Some(n)) => format!("It's {n} degrees, and {name} is {set}{doing}."),
                (_, None, Some(n)) => format!("It's {n} degrees by {name}."),
                (_, Some(set), None) => format!("{name} is {set}{doing}."),
                _ => format!("{name} is {}.", s.value.replace('_', " ")),
            }
        }
        "sensor" => {
            let unit = a.get("unit_of_measurement").and_then(Value::as_str).map(spoken_unit).unwrap_or_default();
            let what = match a.get("device_class").and_then(Value::as_str) {
                Some(c) if d.entities.len() > 1 => format!("{name} {}", c.replace('_', " ")),
                _ => name.clone(),
            };
            format!("{what} is {}{unit}.", s.value)
        }
        "binary_sensor" => {
            let on = s.value == "on";
            let class = a.get("device_class").and_then(Value::as_str).unwrap_or("");
            let shown = match class {
                "door" | "window" | "garage_door" | "opening" => if on { "open" } else { "closed" },
                "motion" | "occupancy" | "presence" => if on { "detecting someone" } else { "clear" },
                "moisture" => if on { "wet" } else { "dry" },
                _ => s.value.as_str(),
            };
            format!("{name} is {shown}.")
        }
        _ => format!("{name} is {}.", s.value.replace('_', " ")),
    }
}

/// " degrees", " percent", or the unit as Home Assistant writes it.
fn spoken_unit(u: &str) -> String {
    match u {
        "°F" | "°C" => " degrees".into(),
        "%" => " percent".into(),
        "W" => " watts".into(),
        "kWh" => " kilowatt hours".into(),
        "" => String::new(),
        other => format!(" {other}"),
    }
}

/// On/off devices: "Yes, it's on" when asked "is it on", plain otherwise.
fn on_off(t: &str, name: &str, value: &str, detail: &str) -> String {
    let on = value == "on" || value == "playing";
    let shown = value.replace('_', " ");
    if t.contains(" on ") {
        format!("{}, {name} is {shown}{detail}.", if on { "Yes" } else { "No" })
    } else if t.contains(" off ") {
        format!("{}, {name} is {shown}{detail}.", if on { "No" } else { "Yes" })
    } else {
        format!("{name} is {shown}{detail}.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrator_api::{Room, State};
    use serde_json::json;

    fn entity(id: &str, value: &str, attrs: Value) -> Entity {
        Entity {
            id: id.into(),
            source: "ha_main".into(),
            name: id.into(),
            domain: id.split('.').next().unwrap().into(),
            actions: vec![],
            via: vec![],
            controls: Default::default(),
            state: Some(State { value: value.into(), attributes: attrs.as_object().cloned().unwrap(), changed: None }),
        }
    }

    fn device(id: i64, name: &str, room: Option<i64>, kind: &str, entities: Vec<Entity>) -> Device {
        Device { id, name: name.into(), aliases: vec![], room_id: room, kind: kind.into(), hidden: false, entities }
    }

    // Shaped like the real house's /v1/home, trimmed.
    fn home() -> Home {
        Home {
            houses: vec![],
            floors: vec![],
            rooms: vec![
                Room { id: 5, name: "loft".into(), house_id: 1, floor_id: None, floor: None, aliases: vec![] },
                Room { id: 7, name: "Master Bedroom".into(), house_id: 1, floor_id: None, floor: None, aliases: vec![] },
            ],
            devices: vec![
                device(6, "Loft Nest Loft", Some(5), "climate", vec![entity("climate.loft", "heat_cool",
                    json!({ "current_temperature": 71, "hvac_action": "off", "target_temp_high": 78, "target_temp_low": 71 }))]),
                device(9, "Bedroom fan", Some(7), "fan", vec![
                    entity("fan.bedroom_fan", "on", json!({ "percentage": 100 })),
                    entity("light.bedroom_fan", "off", json!({})),
                ]),
                device(12, "porch lights", None, "light", vec![entity("light.porch", "on", json!({ "brightness": 128 }))]),
                device(30, "front door", None, "lock", vec![entity("lock.front", "unavailable", json!({}))]),
            ],
            synced_at: None,
        }
    }

    #[test]
    fn on_off_questions() {
        let h = home();
        assert_eq!(state_answer("is the porch light on?", &h).unwrap(), "Yes, porch lights is on at 50 percent.");
        assert_eq!(state_answer("are the porch lights off", &h).unwrap(), "No, porch lights is on at 50 percent.");
        assert_eq!(state_answer("is the bedroom fan on", &h).unwrap(), "Yes, Bedroom fan is on at 100 percent.");
        assert_eq!(state_answer("is the bedroom fan light on", &h).unwrap(), "No, Bedroom fan is off.");
    }

    #[test]
    fn thermostats_by_name_or_room() {
        let h = home();
        let a = "It's 71 degrees, and Loft Nest Loft is set between 71 and 78.";
        assert_eq!(state_answer("what's the loft at", &h).unwrap(), a);
        assert_eq!(state_answer("how warm is it in the loft", &h).unwrap(), a);
        assert_eq!(state_answer("what is loft nest loft set to", &h).unwrap(), a);
    }

    #[test]
    fn not_for_this_handler() {
        let h = home();
        assert_eq!(state_answer("turn on the porch lights", &h), None, "a command, not a question");
        assert_eq!(state_answer("what's the capital of France", &h), None);
        assert_eq!(state_answer("is the front door locked", &h).unwrap(), "front door isn't responding right now.");
    }

    #[test]
    fn sensors() {
        let mut h = home();
        h.devices.push(device(40, "Garage door", None, "binary_sensor", vec![entity(
            "binary_sensor.garage",
            "on",
            json!({ "device_class": "garage_door" }),
        )]));
        h.devices.push(device(41, "Office climate", None, "sensor", vec![
            entity("sensor.office_t", "70.5", json!({ "device_class": "temperature", "unit_of_measurement": "°F" })),
            entity("sensor.office_h", "41", json!({ "device_class": "humidity", "unit_of_measurement": "%" })),
        ]));
        assert_eq!(state_answer("is the garage door open", &h).unwrap(), "Garage door is open.");
        assert_eq!(state_answer("what's the office climate humidity", &h).unwrap(), "Office climate humidity is 41 percent.");
        assert_eq!(state_answer("what is the office climate", &h).unwrap(), "Office climate temperature is 70.5 degrees.");
    }
}
