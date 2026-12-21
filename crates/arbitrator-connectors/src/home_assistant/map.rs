//! Turning Home Assistant's answers into a [`Discovery`], and Arbitrator
//! actions into Home Assistant service calls. Pure functions, so the tests
//! need no Home Assistant.

use std::collections::HashMap;

use arbitrator_core::{
    Action, DiscoveredArea, DiscoveredDevice, DiscoveredEntity, DiscoveredFloor, Discovery, EntityState,
};
use serde_json::{json, Map, Value};

/// Domains brought in when none are configured: the ones a person can
/// control, plus what describes the house (sensors, the sun, the weather).
pub const DEFAULT_DOMAINS: [&str; 14] = [
    "light",
    "switch",
    "fan",
    "cover",
    "lock",
    "climate",
    "media_player",
    "scene",
    "script",
    "automation",
    "sensor",
    "binary_sensor",
    "sun",
    "weather",
];

/// Integrations left out when none are configured. Proximity reports the
/// phone's distance from home on every location update; it is for Home
/// Assistant's own automations, not for Arbitrator.
pub const DEFAULT_IGNORE_PLATFORMS: [&str; 1] = ["proximity"];

/// Entity IDs the registry says belong to one of `platforms` (the
/// integrations to ignore).
pub fn ignored_entities(entities: &Value, platforms: &[String]) -> std::collections::HashSet<String> {
    list(entities)
        .iter()
        .filter(|e| str_of(e, "platform").is_some_and(|p| platforms.iter().any(|w| w == p)))
        .filter_map(|e| str_of(e, "entity_id").map(str::to_string))
        .collect()
}

/// Attributes worth keeping. Home Assistant's full attribute dump is large and
/// changes constantly (media positions, pictures); this is what a control or a
/// state question needs.
const KEEP_ATTRIBUTES: [&str; 27] = [
    "brightness",
    "color_mode",
    "color_temp_kelvin",
    "current_position",
    "current_temperature",
    "device_class",
    "elevation",
    "hs_color",
    "humidity",
    "hvac_action",
    "id",
    "is_volume_muted",
    "last_triggered",
    "max_color_temp_kelvin",
    "media_title",
    "min_color_temp_kelvin",
    "next_rising",
    "next_setting",
    "percentage",
    "state_class",
    "supported_color_modes",
    "target_temp_high",
    "target_temp_low",
    "temperature",
    "temperature_unit",
    "unit_of_measurement",
    "volume_level",
];

/// Arbitrator actions each domain accepts.
pub fn actions_for(domain: &str) -> &'static [&'static str] {
    match domain {
        "light" => &["turn_on", "turn_off", "toggle", "set_brightness", "set_color", "set_color_temp"],
        "switch" | "fan" => &["turn_on", "turn_off", "toggle"],
        "cover" => &["open", "close", "stop"],
        "lock" => &["lock", "unlock"],
        "climate" => &["set_temperature", "turn_on", "turn_off"],
        "media_player" => &["turn_on", "turn_off", "set_volume"],
        "scene" | "script" => &["turn_on"],
        "automation" => &["turn_on", "turn_off", "trigger"],
        _ => &[],
    }
}

/// The actions one entity offers: its domain's, less what the entity says it
/// can't do. Covers report a `supported_features` bit mask (open 1, close 2,
/// stop 8): a garage door opener usually stops, a simple relay often doesn't.
/// A cover that reports no mask gets open and close only.
pub fn entity_actions(domain: &str, state: &Value) -> Vec<String> {
    let all = actions_for(domain);
    let features = state["attributes"]["supported_features"].as_u64();
    all.iter()
        .filter(|a| match (domain, **a, features) {
            ("cover", "open", Some(f)) => f & 1 != 0,
            ("cover", "close", Some(f)) => f & 2 != 0,
            ("cover", "stop", Some(f)) => f & 8 != 0,
            ("cover", "stop", None) => false,
            _ => true,
        })
        .map(|a| a.to_string())
        .collect()
}

/// The Home Assistant service for an action: (domain, service, service_data).
/// The target entity is sent separately. `None` when the action does not fit
/// the entity or a needed value is missing.
pub fn service_for(a: &Action) -> Option<(String, &'static str, Value)> {
    let d = a.external_id.split_once('.')?.0;
    if !actions_for(d).contains(&a.action.as_str()) {
        return None;
    }
    let (domain, service, data) = match (a.action.as_str(), d) {
        ("lock", "lock") => ("lock", "lock", json!({})),
        ("unlock", "lock") => ("lock", "unlock", json!({})),
        ("open", "cover") => ("cover", "open_cover", json!({})),
        ("close", "cover") => ("cover", "close_cover", json!({})),
        ("stop", "cover") => ("cover", "stop_cover", json!({})),
        ("set_brightness", "light") => ("light", "turn_on", json!({ "brightness_pct": a.value?.clamp(0.0, 100.0) })),
        ("set_color", "light") => {
            let hue = a.value?.rem_euclid(360.0);
            let sat = a.saturation.unwrap_or(100.0).clamp(0.0, 100.0);
            ("light", "turn_on", json!({ "hs_color": [hue, sat] }))
        }
        ("set_color_temp", "light") => {
            ("light", "turn_on", json!({ "color_temp_kelvin": a.value?.clamp(1000.0, 10000.0).round() }))
        }
        ("set_temperature", "climate") => ("climate", "set_temperature", json!({ "temperature": a.value? })),
        ("set_volume", "media_player") => {
            ("media_player", "volume_set", json!({ "volume_level": (a.value? / 100.0).clamp(0.0, 1.0) }))
        }
        ("trigger", "automation") => ("automation", "trigger", json!({})),
        ("turn_on", _) => (d, "turn_on", json!({})),
        ("turn_off", _) => (d, "turn_off", json!({})),
        ("toggle", _) => (d, "toggle", json!({})),
        _ => return None,
    };
    Some((domain.to_string(), service, data))
}

/// Clean up a name built by joining a device name and an entity name that
/// repeat each other: Control4 gives "Main Thermostat Main Thermostat".
pub fn tidy_name(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let n = words.len();
    if n >= 2 && n.is_multiple_of(2) && words[..n / 2].iter().zip(&words[n / 2..]).all(|(a, b)| a.eq_ignore_ascii_case(b)) {
        return words[..n / 2].join(" ");
    }
    words.join(" ")
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}

struct RegEntry<'a> {
    device_id: Option<&'a str>,
    area_id: Option<&'a str>,
    hidden: bool,
    skip: bool,
    platform: Option<&'a str>,
}

/// The route to an entity inside Home Assistant: the integration that
/// provides it, then the device's maker when that says something more
/// (`["control4", "Philips"]`, but not `["hue", "Hue"]`).
pub fn route(platform: Option<&str>, maker: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = platform.map(str::to_string).into_iter().collect();
    if let Some(m) = maker.map(str::trim).filter(|m| !m.is_empty()) {
        let first = m.split_whitespace().next().unwrap_or(m).to_lowercase();
        if !out.iter().any(|p| p.to_lowercase().contains(&first) || first.contains(&p.to_lowercase())) {
            out.push(m.to_string());
        }
    }
    out
}

/// One Home Assistant state object (from `get_states` or a `state_changed`
/// event) as an [`EntityState`], keeping only [`KEEP_ATTRIBUTES`].
pub fn entity_state(s: &Value) -> Option<EntityState> {
    let mut attributes = Map::new();
    if let Some(all) = s.get("attributes").and_then(Value::as_object) {
        for key in KEEP_ATTRIBUTES {
            if let Some(v) = all.get(key).filter(|v| !v.is_null()) {
                attributes.insert(key.to_string(), v.clone());
            }
        }
    }
    str_of(s, "state").map(|v| EntityState {
        value: v.to_string(),
        attributes,
        changed: str_of(s, "last_changed").map(str::to_string),
    })
}

/// Whether an entity ID is in one of the wanted domains (the default set when
/// `domains` is empty).
pub fn wanted_domain(id: &str, domains: &[String]) -> bool {
    let d = id.split('.').next().unwrap_or("");
    if domains.is_empty() {
        DEFAULT_DOMAINS.contains(&d)
    } else {
        domains.iter().any(|w| w == d)
    }
}

/// Build a discovery from the raw results of `get_states` and the registry
/// list commands.
pub fn build_discovery(
    states: &Value,
    areas: &Value,
    floors: Option<&Value>,
    devices: &Value,
    entities: &Value,
    domains: &[String],
    ignore_platforms: &[String],
) -> Discovery {
    let mut out = Discovery::default();
    for f in floors.map(list).unwrap_or(&[]) {
        let (Some(id), Some(name)) = (str_of(f, "floor_id"), str_of(f, "name")) else { continue };
        out.floors.push(DiscoveredFloor { external_id: id.to_string(), name: name.to_string(), level: f["level"].as_i64() });
    }
    let known_floor = |id: &str| out.floors.iter().any(|f| f.external_id == id);
    for a in list(areas) {
        let (Some(id), Some(name)) = (str_of(a, "area_id"), str_of(a, "name")) else { continue };
        let mut aliases: Vec<String> =
            list(&a["aliases"]).iter().filter_map(Value::as_str).map(str::to_string).collect();
        aliases.sort();
        out.areas.push(DiscoveredArea {
            external_id: id.to_string(),
            name: name.to_string(),
            floor: str_of(a, "floor_id").filter(|f| known_floor(f)).map(str::to_string),
            aliases,
        });
    }

    // device_id -> (name, area_id)
    let dev: HashMap<&str, (Option<&str>, Option<&str>)> = list(devices)
        .iter()
        .filter_map(|d| {
            let name = str_of(d, "name_by_user").or_else(|| str_of(d, "name"));
            Some((str_of(d, "id")?, (name, str_of(d, "area_id"))))
        })
        .collect();
    let maker: HashMap<&str, &str> =
        list(devices).iter().filter_map(|d| Some((str_of(d, "id")?, str_of(d, "manufacturer")?))).collect();

    let reg: HashMap<&str, RegEntry> = list(entities)
        .iter()
        .filter_map(|e| {
            Some((
                str_of(e, "entity_id")?,
                RegEntry {
                    device_id: str_of(e, "device_id"),
                    area_id: str_of(e, "area_id"),
                    hidden: !e["hidden_by"].is_null(),
                    platform: str_of(e, "platform"),
                    // Config and diagnostic entities are settings and signal
                    // strength, not things a person controls.
                    // Ignored integrations (proximity by default) too.
                    skip: !e["disabled_by"].is_null()
                        || !e["entity_category"].is_null()
                        || str_of(e, "platform").is_some_and(|p| ignore_platforms.iter().any(|w| w == p)),
                },
            ))
        })
        .collect();

    let wanted = |id: &str| wanted_domain(id, domains);

    struct Kept<'a> {
        id: &'a str,
        state: &'a Value,
        reg: Option<&'a RegEntry<'a>>,
    }
    let kept: Vec<Kept> = list(states)
        .iter()
        .filter_map(|s| {
            let id = str_of(s, "entity_id")?;
            let r = reg.get(id);
            (wanted(id) && !r.is_some_and(|r| r.skip)).then_some(Kept { id, state: s, reg: r })
        })
        .collect();

    let mut per_device: HashMap<&str, usize> = HashMap::new();
    for k in &kept {
        if let Some(d) = k.reg.and_then(|r| r.device_id) {
            *per_device.entry(d).or_default() += 1;
        }
    }

    for k in kept {
        let s = k.state;
        let domain = k.id.split('.').next().unwrap_or("").to_string();
        let friendly = s.pointer("/attributes/friendly_name").and_then(Value::as_str).unwrap_or(k.id);
        let name = tidy_name(friendly);
        let device_id = k.reg.and_then(|r| r.device_id);
        let device = device_id.map(|d| {
            let (dev_name, dev_area) = dev.get(d).copied().unwrap_or((None, None));
            // A device with one entity takes the entity's name, which is the
            // one people see in Home Assistant. Several entities share the
            // device's own name.
            let name = if per_device.get(d).copied().unwrap_or(0) > 1 {
                dev_name.map(tidy_name).unwrap_or_else(|| name.clone())
            } else {
                name.clone()
            };
            DiscoveredDevice { external_id: d.to_string(), name, area: dev_area.map(str::to_string) }
        });
        let area = k
            .reg
            .and_then(|r| r.area_id)
            .or_else(|| device_id.and_then(|d| dev.get(d)).and_then(|(_, a)| *a))
            .map(str::to_string);

        let state = entity_state(s);
        let via = route(k.reg.and_then(|r| r.platform), device_id.and_then(|d| maker.get(d).copied()));

        out.entities.push(DiscoveredEntity {
            external_id: k.id.to_string(),
            name,
            actions: entity_actions(&domain, s),
            domain,
            device,
            area,
            hidden: k.reg.is_some_and(|r| r.hidden),
            via,
            state,
        });
    }
    out.entities.sort_by(|a, b| a.external_id.cmp(&b.external_id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shapes follow Home Assistant's websocket replies. IDs are made up for
    // the test and do not describe the real house.
    fn sample() -> Discovery {
        let states = json!([
            { "entity_id": "light.lamp_a", "state": "on", "last_changed": "2026-12-13T20:00:00+00:00",
              "attributes": { "friendly_name": "Lamp A", "brightness": 128, "entity_picture": "/big.png" } },
            { "entity_id": "climate.stat_b", "state": "heat",
              "attributes": { "friendly_name": "Stat B Stat B", "temperature": 21, "current_temperature": 20.5 } },
            { "entity_id": "switch.stat_b_away", "state": "off", "attributes": { "friendly_name": "Stat B Away" } },
            { "entity_id": "switch.stat_b_led", "state": "on", "attributes": { "friendly_name": "Stat B LED" } },
            { "entity_id": "sensor.outside", "state": "4", "attributes": {} },
            { "entity_id": "update.core", "state": "off", "attributes": {} },
            { "entity_id": "sensor.home_distance", "state": "12", "attributes": {} },
            { "entity_id": "switch.loose", "state": "off", "attributes": {} }
        ]);
        let areas = json!([
            { "area_id": "office", "name": "Office", "floor_id": "up", "aliases": ["study"] },
            { "area_id": "hall", "name": "Hall", "floor_id": null, "aliases": [] }
        ]);
        let floors = json!([{ "floor_id": "up", "name": "Upstairs", "level": 1 }]);
        let devices = json!([
            { "id": "dev_lamp", "name": "Bulb 1234", "name_by_user": null, "area_id": "office" },
            { "id": "dev_stat", "name": "Stat B", "area_id": "hall" }
        ]);
        let entities = json!([
            { "entity_id": "light.lamp_a", "device_id": "dev_lamp", "area_id": null, "hidden_by": null,
              "disabled_by": null, "entity_category": null },
            { "entity_id": "climate.stat_b", "device_id": "dev_stat", "area_id": null, "hidden_by": null,
              "disabled_by": null, "entity_category": null },
            { "entity_id": "switch.stat_b_away", "device_id": "dev_stat", "area_id": "office", "hidden_by": "user",
              "disabled_by": null, "entity_category": null },
            { "entity_id": "switch.stat_b_led", "device_id": "dev_stat", "area_id": null, "hidden_by": null,
              "disabled_by": null, "entity_category": "config" },
            { "entity_id": "sensor.home_distance", "device_id": null, "area_id": null, "hidden_by": null,
              "disabled_by": null, "entity_category": null, "platform": "proximity" }
        ]);
        build_discovery(&states, &areas, Some(&floors), &devices, &entities, &[], &["proximity".to_string()])
    }

    #[test]
    fn routes_name_the_integration_and_a_different_maker() {
        assert_eq!(route(Some("control4"), Some("Philips")), ["control4", "Philips"]);
        assert_eq!(route(Some("hue"), Some("Hue")), ["hue"]);
        assert_eq!(route(Some("hue"), Some("Signify Netherlands B.V.")), ["hue", "Signify Netherlands B.V."]);
        assert_eq!(route(None, None), Vec::<String>::new());
    }

    #[test]
    fn areas_carry_floor_names_and_aliases() {
        let d = sample();
        assert_eq!(d.areas.len(), 2);
        assert_eq!(d.areas[0].floor.as_deref(), Some("up"));
        assert_eq!(d.floors, [DiscoveredFloor { external_id: "up".into(), name: "Upstairs".into(), level: Some(1) }]);
        assert_eq!(d.areas[0].aliases, vec!["study"]);
        assert_eq!(d.areas[1].floor, None);
    }

    #[test]
    fn keeps_wanted_domains_and_drops_config_entities() {
        let ids: Vec<_> = sample().entities.iter().map(|e| e.external_id.clone()).collect();
        assert_eq!(ids, ["climate.stat_b", "light.lamp_a", "sensor.outside", "switch.loose", "switch.stat_b_away"]);
    }

    #[test]
    fn single_entity_devices_use_the_entity_name_and_groups_use_the_device_name() {
        let d = sample();
        let lamp = d.entities.iter().find(|e| e.external_id == "light.lamp_a").unwrap();
        assert_eq!(lamp.device.as_ref().unwrap().name, "Lamp A");
        let stat = d.entities.iter().find(|e| e.external_id == "climate.stat_b").unwrap();
        assert_eq!(stat.name, "Stat B");
        assert_eq!(stat.device.as_ref().unwrap().name, "Stat B");
        let loose = d.entities.iter().find(|e| e.external_id == "switch.loose").unwrap();
        assert_eq!(loose.name, "switch.loose");
        assert!(loose.device.is_none());
    }

    #[test]
    fn entity_area_overrides_device_area_and_hidden_is_kept() {
        let d = sample();
        let away = d.entities.iter().find(|e| e.external_id == "switch.stat_b_away").unwrap();
        assert_eq!(away.area.as_deref(), Some("office"));
        assert_eq!(away.device.as_ref().unwrap().area.as_deref(), Some("hall"));
        assert!(away.hidden);
        let lamp = d.entities.iter().find(|e| e.external_id == "light.lamp_a").unwrap();
        assert_eq!(lamp.area.as_deref(), Some("office"));
    }

    #[test]
    fn only_useful_attributes_are_kept() {
        let d = sample();
        let lamp = d.entities.iter().find(|e| e.external_id == "light.lamp_a").unwrap();
        let s = lamp.state.as_ref().unwrap();
        assert_eq!(s.value, "on");
        assert_eq!(s.attributes.get("brightness"), Some(&json!(128)));
        assert!(!s.attributes.contains_key("entity_picture"));
        assert!(!s.attributes.contains_key("friendly_name"));
        assert_eq!(s.changed.as_deref(), Some("2026-12-13T20:00:00+00:00"));
    }

    #[test]
    fn configured_domains_replace_the_default() {
        let d = build_discovery(
            &json!([{ "entity_id": "sensor.t", "state": "1" }, { "entity_id": "light.l", "state": "on" }]),
            &json!([]),
            None,
            &json!([]),
            &json!([]),
            &["sensor".to_string()],
            &[],
        );
        assert_eq!(d.entities.len(), 1);
        assert_eq!(d.entities[0].external_id, "sensor.t");
    }

    #[test]
    fn ignored_integrations_are_listed_and_left_out() {
        let reg = json!([
            { "entity_id": "sensor.home_distance", "platform": "proximity" },
            { "entity_id": "light.lamp_a", "platform": "hue" }
        ]);
        let ids = ignored_entities(&reg, &["proximity".to_string()]);
        assert!(ids.contains("sensor.home_distance") && !ids.contains("light.lamp_a"));
        assert!(!sample().entities.iter().any(|e| e.external_id == "sensor.home_distance"));
    }

    #[test]
    fn tidy_name_collapses_doubled_names() {
        assert_eq!(tidy_name("Main Thermostat Main Thermostat"), "Main Thermostat");
        assert_eq!(tidy_name("Porch  Light"), "Porch Light");
        assert_eq!(tidy_name("Light Light"), "Light");
        assert_eq!(tidy_name("Office Lamp"), "Office Lamp");
    }

    fn act(id: &str, action: &str, value: Option<f64>) -> Action {
        Action { external_id: id.into(), action: action.into(), value, saturation: None }
    }

    #[test]
    fn actions_map_to_services() {
        assert_eq!(
            service_for(&act("light.l", "set_brightness", Some(140.0))),
            Some(("light".into(), "turn_on", json!({ "brightness_pct": 100.0 })))
        );
        assert_eq!(
            service_for(&act("media_player.m", "set_volume", Some(30.0))),
            Some(("media_player".into(), "volume_set", json!({ "volume_level": 0.3 })))
        );
        assert_eq!(service_for(&act("cover.c", "open", None)).unwrap().1, "open_cover");
        assert_eq!(service_for(&act("cover.c", "stop", None)).unwrap().1, "stop_cover");
        assert_eq!(service_for(&act("lock.front", "unlock", None)).unwrap().1, "unlock");
        assert_eq!(
            service_for(&act("light.l", "set_color", Some(400.0))),
            Some(("light".into(), "turn_on", json!({ "hs_color": [40.0, 100.0] })))
        );
        assert_eq!(
            service_for(&act("light.l", "set_color_temp", Some(2700.4))),
            Some(("light".into(), "turn_on", json!({ "color_temp_kelvin": 2700.0 })))
        );
        assert_eq!(service_for(&act("switch.s", "set_color", Some(10.0))), None);
        assert_eq!(service_for(&act("switch.s", "toggle", None)), Some(("switch".into(), "toggle", json!({}))));
        // Actions that do not fit the domain, or lack a value, are refused.
        assert_eq!(service_for(&act("light.l", "set_volume", Some(1.0))), None);
        assert_eq!(service_for(&act("climate.c", "set_temperature", None)), None);
        assert_eq!(service_for(&act("lock.front", "turn_on", None)), None);
    }

    #[test]
    fn covers_offer_only_what_they_support() {
        let st = |f: Value| json!({ "state": "closed", "attributes": { "device_class": "garage", "supported_features": f } });
        // A garage door opener that opens, closes and stops (1 + 2 + 8).
        assert_eq!(entity_actions("cover", &st(json!(11))), ["open", "close", "stop"]);
        // A relay that only opens and closes.
        assert_eq!(entity_actions("cover", &st(json!(3))), ["open", "close"]);
        // No mask reported: open and close, never a stop it may not have.
        assert_eq!(entity_actions("cover", &json!({ "state": "open", "attributes": {} })), ["open", "close"]);
        assert_eq!(entity_actions("light", &json!({})), actions_for("light"));
    }
}
