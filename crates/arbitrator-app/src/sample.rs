//! A small made-up home for tests and the screenshot example. Not real entity
//! IDs from any house.

use arbitrator_api::{Controls, Device, Entity, Floor, Home, HomePeople, HomePerson, HomePhone, House, MarkedRoom, PersonPresence, Presence, Room, RoomChange, RoomChoice, RoomEdge, RoomFit, RoomLead, RoomLight, ScannerReading, ScannerStatus, State};
use serde_json::{json, Map, Value};

fn routed(mut e: Entity, via: &[&str]) -> Entity {
    e.via = via.iter().map(|s| s.to_string()).collect();
    e
}

fn entity(id: &str, actions: &[&str], value: &str, attrs: Value) -> Entity {
    let domain = id.split_once('.').map(|(d, _)| d).unwrap_or("").to_string();
    let attributes: Map<String, Value> = attrs.as_object().cloned().unwrap_or_default();
    Entity {
        id: id.into(),
        source: "ha_main".into(),
        name: id.into(),
        domain,
        actions: actions.iter().map(|a| a.to_string()).collect(),
        via: vec![],
        controls: Default::default(),
        state: Some(State { value: value.into(), attributes, changed: None }),
    }
}

/// Choices and ranges, as the server sends them in `controls`.
fn with_controls(mut e: Entity, options: &[(&str, &[&str])], ranges: &[(&str, f64, f64, Option<f64>)]) -> Entity {
    let mut c = Controls::default();
    for (action, list) in options {
        c.options.insert(action.to_string(), list.iter().map(|s| s.to_string()).collect());
    }
    for (action, min, max, step) in ranges {
        c.ranges.insert(action.to_string(), arbitrator_api::ValueRange { min: *min, max: *max, step: *step });
    }
    e.controls = c;
    e
}

fn named(mut e: Entity, name: &str) -> Entity {
    e.name = name.into();
    e
}

fn device(id: i64, name: &str, room: Option<i64>, kind: &str, entities: Vec<Entity>) -> Device {
    Device { id, name: name.into(), aliases: vec![], room_id: room, kind: kind.into(), hidden: false, entities }
}

fn room(id: i64, name: &str, floor: Option<(i64, &str)>) -> Room {
    Room {
        id,
        name: name.into(),
        house_id: 1,
        floor_id: floor.map(|f| f.0),
        floor: floor.map(|f| f.1.to_string()),
        aliases: vec![],
        lights: vec![],
    }
}

/// `room` with these as its lights: (device id, entity id).
fn lit(mut room: Room, lights: &[(i64, &str)]) -> Room {
    room.lights = lights.iter().map(|(d, e)| RoomLight { device_id: *d, entity_id: e.to_string() }).collect();
    room
}

const LIGHT: &[&str] = &["turn_on", "turn_off", "toggle", "set_brightness", "set_color", "set_color_temp"];
const SWITCH: &[&str] = &["turn_on", "turn_off", "toggle"];
const AUTOMATION: &[&str] = &["turn_on", "turn_off", "trigger"];

pub fn home() -> Home {
    let main = Some((1, "Main"));
    let up = Some((2, "Upstairs"));
    let mut hidden = device(9, "Old Plug", Some(2), "switch", vec![entity("switch.old", SWITCH, "off", json!({}))]);
    hidden.hidden = true;
    Home {
        houses: vec![House { id: 1, name: "Home".into() }],
        floors: vec![
            Floor { id: 1, house_id: 1, name: "Main".into(), level: Some(0), height_m: Some(2.6) },
            Floor { id: 2, house_id: 1, name: "Upstairs".into(), level: Some(1), height_m: None },
        ],
        rooms: vec![
            lit(room(2, "Living Room", main), &[(3, "light.lamp"), (12, "light.office_office")]),
            lit(room(1, "Kitchen", main), &[(1, "light.ceiling")]),
            lit(room(3, "Bedroom", up), &[(13, "light.loft_fan_light"), (8, "light.bedside")]),
            room(4, "Garage", None),
        ],
        devices: vec![
            device(1, "Ceiling Light", Some(1), "light", vec![entity("light.ceiling", LIGHT, "off", json!({ "supported_color_modes": ["brightness"] }))]),
            device(2, "Range Fan", Some(1), "fan", vec![entity("fan.range", SWITCH, "on", json!({}))]),
            device(3, "Lamp", Some(2), "light", vec![routed(entity(
                    "light.lamp",
                    LIGHT,
                    "on",
                    json!({
                        "brightness": 128,
                        "color_mode": "xy",
                        "hs_color": [28.0, 70.0],
                        "supported_color_modes": ["color_temp", "xy"],
                        "min_color_temp_kelvin": 2000,
                        "max_color_temp_kelvin": 6500,
                    }),
                ), &["hue"])]),
            device(
                13,
                "Loft Fan",
                Some(3),
                "fan",
                vec![
                    with_controls(
                        entity(
                            "fan.loft",
                            &["turn_on", "turn_off", "toggle", "set_speed", "oscillate", "set_direction", "set_preset"],
                            "on",
                            json!({ "percentage": 66, "direction": "forward", "oscillating": false, "preset_mode": "breeze" }),
                        ),
                        &[("set_preset", &["breeze", "sleep", "nature"]), ("set_direction", &["forward", "reverse"])],
                        &[("set_speed", 0.0, 100.0, Some(33.333))],
                    ),
                    named(entity("button.loft_fan_start_dimmer", &["start_dimming"], "unknown", json!({})), "Loft Fan Start dimmer"),
                    named(entity("button.loft_fan_stop_actions", &["stop_dimming"], "unknown", json!({})), "Loft Fan Stop actions"),
                    named(entity("button.loft_fan_toggle_light_temp", &["cycle_white"], "unknown", json!({})), "Loft Fan Toggle light temp"),
                    named(entity("button.loft_fan_toggle_power", &["press"], "unknown", json!({})), "Loft Fan Toggle power"),
                    entity(
                        "light.loft_fan_light",
                        &["turn_on", "turn_off", "toggle", "set_brightness", "set_color", "set_color_temp", "set_believed_on"],
                        "on",
                        json!({
                            "brightness": 102,
                            "supported_color_modes": ["color_temp"],
                            "min_color_temp_kelvin": 2700,
                            "max_color_temp_kelvin": 5000,
                        }),
                    ),
                ],
            ),
            // The same lamp again, through Control4: a suggested duplicate.
            device(
                12,
                "Office",
                Some(2),
                "light",
                vec![routed(
                    entity("light.office_office", SWITCH, "on", json!({ "brightness": 128 })),
                    &["control4", "Philips"],
                )],
            ),
            device(
                4,
                "Thermostat",
                Some(2),
                "climate",
                vec![with_controls(
                    entity(
                        "climate.main",
                        &["set_temperature", "turn_on", "turn_off", "set_mode", "set_fan_mode", "set_preset"],
                        "heat",
                        json!({ "temperature": 21, "current_temperature": 20.5, "fan_mode": "auto", "preset_mode": "home" }),
                    ),
                    &[
                        ("set_mode", &["off", "heat", "cool", "heat_cool"]),
                        ("set_fan_mode", &["auto", "on", "circulate"]),
                        ("set_preset", &["home", "away", "sleep"]),
                    ],
                    &[("set_temperature", 7.0, 32.0, Some(0.5))],
                )],
            ),
            device(
                17,
                "Living Room TV",
                Some(2),
                "media_player",
                vec![with_controls(
                    entity(
                        "media_player.living_tv",
                        &["turn_on", "turn_off", "set_volume", "mute", "play_pause", "next", "previous", "select_source", "show_message"],
                        "playing",
                        json!({ "volume_level": 0.25, "is_volume_muted": false, "source": "Spotify", "media_title": "Song" }),
                    ),
                    &[("select_source", &["TV", "Spotify", "HDMI 1", "HDMI 2"])],
                    &[],
                )],
            ),
            device(5, "Movie Time", Some(2), "scene", vec![entity("scene.movie", &["turn_on"], "unknown", json!({}))]),
            device(
                6,
                "Living Room Temperature",
                Some(2),
                "sensor",
                vec![entity("sensor.living_temp", &[], "21.4", json!({ "unit_of_measurement": "°C" }))],
            ),
            hidden,
            device(
                7,
                "Blinds",
                Some(3),
                "cover",
                vec![entity(
                    "cover.blinds",
                    &["open", "close", "stop", "set_position", "set_tilt"],
                    "open",
                    json!({ "current_position": 40, "current_tilt_position": 70 }),
                )],
            ),
            device(8, "Bedside Lamp", Some(3), "light", vec![entity("light.bedside", LIGHT, "off", json!({}))]),
            device(
                16,
                "Garage Door",
                Some(4),
                "cover",
                vec![
                    entity(
                        "cover.garage_door",
                        &["open", "close", "stop"],
                        "closed",
                        json!({ "device_class": "garage", "current_position": 0 }),
                    ),
                    entity("light.garage_door_light", &["turn_on", "turn_off", "toggle"], "off", json!({})),
                ],
            ),
            device(10, "Side Door", Some(4), "lock", vec![entity("lock.side", &["lock", "unlock"], "locked", json!({}))]),
            device(11, "Backyard Motion", None, "binary_sensor", vec![entity("binary_sensor.yard", &[], "off", json!({}))]),
            // In no room: listed on the Automations page.
            device(18, "Good Night", None, "script", vec![entity("script.good_night", &["turn_on"], "off", json!({}))]),
            // Home Assistant automations: rules, not devices.
            device(14, "Arriving home", None, "automation", vec![entity("automation.arriving_home", AUTOMATION, "on", json!({}))]),
            device(15, "Leaving home", None, "automation", vec![entity("automation.leaving_home", AUTOMATION, "off", json!({}))]),
        ],
        synced_at: Some(1_765_670_400),
    }
}

/// Made-up room presence for the screenshot example: two people placed, one
/// phone with no name yet and a scanner name the home doesn't have.
pub fn home_people() -> HomePeople {
    let phone = |id: &str, name: &str, home, of: Option<&str>| HomePhone { id: id.into(), name: name.into(), home, of: of.map(Into::into) };
    HomePeople {
        people: vec![HomePerson { name: "Alex".into(), home: Some(true), phones: vec!["device_tracker.pixel".into()] }],
        phones: vec![
            phone("device_tracker.pixel", "Pixel 9", Some(true), Some("Alex")),
            phone("device_tracker.galaxy", "Galaxy S25", None, Some("Sam")),
            phone("device_tracker.old", "Old phone", None, None),
        ],
    }
}

pub fn presence() -> Presence {
    let sc = |room: &str, rssi: f64, age_s: u64| ScannerReading { room: room.into(), rssi, age_s, fresh: age_s <= 30 };
    Presence {
        people: vec![
            PersonPresence {
                beacon: "1a2b-3c4d".into(),
                name: Some("Alex".into()),
                room: Some("Living Room".into()),
                last_heard_s: Some(2),
                scanners: vec![sc("Living Room", -58.0, 2), sc("Kitchen", -79.0, 4), sc("Bedroom", -91.0, 140)],
                fits: vec![RoomFit { room: "Living Room".into(), off_db: 4.2 }, RoomFit { room: "Kitchen".into(), off_db: 17.8 }],
                choice: Some(RoomChoice {
                    phone: "walking".into(),
                    need_db: Some(4.0),
                    hold_s: Some(2),
                    far_db: 12.0,
                    weakest_db: -96.0,
                    rooms: vec![RoomLead { room: "Kitchen".into(), lead_db: -18.0, edge_db: 3.0, same_floor: true, far_hold_s: 4, ..Default::default() }],
                    why: "louder".into(),
                }),
                ..Default::default()
            },
            PersonPresence {
                beacon: "5e6f-7a8b".into(),
                name: Some("Sam".into()),
                room: Some("Bedroom".into()),
                last_heard_s: Some(3400),
                scanners: vec![sc("Bedroom", -63.0, 3400)],
                ..Default::default()
            },
            PersonPresence {
                beacon: "9c0d-1e2f".into(),
                name: None,
                room: Some("Office".into()),
                last_heard_s: Some(9),
                scanners: vec![sc("Office", -66.0, 9)],
                ..Default::default()
            },
            // Left over from an earlier install of the app.
            PersonPresence {
                beacon: "3f4a-5b6c".into(),
                name: Some("Alex".into()),
                room: None,
                last_heard_s: Some(9 * 86_400),
                scanners: vec![],
                ..Default::default()
            },
        ],
        scanners: vec![
            ScannerStatus { room: "Bedroom".into(), last_report_s: 140, reports: 3120, beacon: "1a2b-3c4d".into(), name: Some("Alex".into()), rssi: -91.0, led: Some(false) },
            ScannerStatus { room: "Kitchen".into(), last_report_s: 4, reports: 845, beacon: "1a2b-3c4d".into(), name: Some("Alex".into()), rssi: -79.0, led: None },
            ScannerStatus { room: "Living Room".into(), last_report_s: 2, reports: 2210, beacon: "1a2b-3c4d".into(), name: Some("Alex".into()), rssi: -58.0, led: Some(true) },
            ScannerStatus { room: "Office".into(), last_report_s: 9, reports: 12, beacon: "9c0d-1e2f".into(), name: None, rssi: -66.0, led: Some(true) },
        ],
        changes: vec![
            RoomChange { ago_s: 75, beacon: "1a2b-3c4d".into(), name: Some("Alex".into()), from: Some("Kitchen".into()), to: Some("Living Room".into()) },
            RoomChange { ago_s: 3500, beacon: "5e6f-7a8b".into(), name: Some("Sam".into()), from: Some("Living Room".into()), to: Some("Bedroom".into()) },
            RoomChange { ago_s: 7300, beacon: "1a2b-3c4d".into(), name: Some("Alex".into()), from: None, to: Some("Kitchen".into()) },
        ],
        marks: vec![MarkedRoom { room: "Kitchen".into(), saved: 1 }, MarkedRoom { room: "Living Room".into(), saved: 2 }],
        troubles: vec![],
        edges: vec![RoomEdge { room: "Kitchen".into(), next_to: "Living Room".into(), db: 3.0 }],
    }
}

/// Sample automations showing Arbitrator, legacy MeatHandler, and Home Assistant entries.
pub fn automations() -> arbitrator_api::AutomationsResponse {
    use arbitrator_api::{
        AutomationAction, AutomationCondition, AutomationItem, AutomationSpec, AutomationTrigger,
        AutomationsResponse, HaPerson,
    };
    let loft_on = AutomationSpec {
        name: "Bedroom light on when I enter".into(),
        description: "Turn on Bedside Lamp when Alex walks in after sunset.".into(),
        trigger: AutomationTrigger::RoomEnter { person: "Alex".into(), room: "Bedroom".into(), for_s: 0 },
        conditions: vec![
            AutomationCondition::AfterSunset,
            AutomationCondition::DeviceIs { device_id: 8, entity_id: "light.bedside".into(), state: "off".into() },
        ],
        actions: vec![AutomationAction::DeviceAction {
            device_id: 8,
            entity_id: "light.bedside".into(),
            action: "turn_on".into(),
            value: None,
        }],
    };
    let loft_off = AutomationSpec {
        name: "Bedroom light off when empty".into(),
        description: "Turn off Bedside Lamp 30 s after Alex leaves if nobody is in Bedroom.".into(),
        trigger: AutomationTrigger::RoomLeave { person: "Alex".into(), room: "Bedroom".into(), for_s: 30 },
        conditions: vec![AutomationCondition::RoomEmpty { room: "Bedroom".into() }],
        actions: vec![AutomationAction::DeviceAction {
            device_id: 8,
            entity_id: "light.bedside".into(),
            action: "turn_off".into(),
            value: None,
        }],
    };
    AutomationsResponse {
        automations: vec![
            AutomationItem {
                id: "arbitrator_bedroom_light_on".into(),
                entity_id: Some("automation.bedroom_light_on".into()),
                device_id: None,
                name: loft_on.name.clone(),
                description: loft_on.description.clone(),
                origin: "arbitrator".into(),
                enabled: true,
                last_triggered: Some("2026-12-20T18:14:00+00:00".into()),
                spec: Some(loft_on),
            },
            AutomationItem {
                id: "arbitrator_bedroom_light_off".into(),
                entity_id: Some("automation.bedroom_light_off".into()),
                device_id: None,
                name: loft_off.name.clone(),
                description: loft_off.description.clone(),
                origin: "arbitrator".into(),
                enabled: true,
                last_triggered: None,
                spec: Some(loft_off),
            },
            AutomationItem {
                id: "homevoice_arriving_home".into(),
                entity_id: Some("automation.arriving_home".into()),
                device_id: None,
                name: "Arriving home".into(),
                description: "Porch lights on for 10 minutes when arriving after dark.".into(),
                origin: "legacy_homevoice".into(),
                enabled: true,
                last_triggered: None,
                spec: None,
            },
            AutomationItem {
                id: "ha_night_mode".into(),
                entity_id: Some("automation.night_mode".into()),
                device_id: None,
                name: "Night mode".into(),
                description: String::new(),
                origin: "home_assistant".into(),
                enabled: false,
                last_triggered: None,
                spec: None,
            },
        ],
        ha_people: vec![
            HaPerson { entity_id: "person.alex".into(), name: "Alex".into() },
            HaPerson { entity_id: "person.sam".into(), name: "Sam".into() },
        ],
        presence_people: vec!["Alex".into(), "Sam".into()],
        ha_configured: true,
        off_after_min: Some(5),
        room_rules: home()
            .rooms
            .iter()
            .map(|r| {
                let lights: Vec<_> = home()
                    .devices
                    .iter()
                    .filter(|d| d.room_id == Some(r.id) && matches!(d.kind.as_str(), "light" | "switch"))
                    .map(|d| arbitrator_api::RuleLight { device_id: d.id, name: d.name.clone(), included: d.kind == "light" })
                    .collect();
                arbitrator_api::RoomRule {
                    rule: arbitrator_api::room_rules::LIGHTS_FOLLOW.into(),
                    room_id: r.id,
                    enabled: r.name == "Bedroom",
                    controls: lights.iter().filter(|l| l.included).map(|l| l.name.clone()).collect(),
                    lights,
                    at_sunset: Some(true),
                    // The one room with a TV.
                    tv_welcome: (r.name == "Living Room").then_some(false),
                }
            })
            .collect(),
    }
}
