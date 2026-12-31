//! Turning Home Assistant's answers into a [`Discovery`], and Arbitrator
//! actions into Home Assistant service calls. Pure functions, so the tests
//! need no Home Assistant.

use std::collections::HashMap;

use arbitrator_core::{
    Action, Controls, ValueRange, DiscoveredArea, DiscoveredDevice, DiscoveredEntity, DiscoveredFloor, Discovery, EntityState,
};
use serde_json::{json, Map, Value};

/// Domains brought in when none are configured: the ones a person can
/// control, plus what describes the house (sensors, the sun, the weather).
pub const DEFAULT_DOMAINS: [&str; 15] = [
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
    // Only buttons that belong to a device brought in for something else,
    // such as a Bond fan's "Start dimmer" or "Toggle light temp".
    "button",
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
/// state question needs. The lists behind a control (preset names, modes,
/// sources) are not kept here: they go into the entity's controls at
/// discovery, so a pushed state change never carries them.
const KEEP_ATTRIBUTES: [&str; 37] = [
    "brightness",
    "color_mode",
    "color_temp_kelvin",
    "current_humidity",
    "current_position",
    "current_temperature",
    "current_tilt_position",
    "device_class",
    "direction",
    "effect",
    "fan_mode",
    "hs_color",
    "humidity",
    "hvac_action",
    "id",
    "is_volume_muted",
    "last_triggered",
    "max_color_temp_kelvin",
    "media_artist",
    "media_title",
    "min_color_temp_kelvin",
    "next_rising",
    "next_setting",
    "oscillating",
    "percentage",
    "preset_mode",
    "sound_mode",
    "source",
    "state_class",
    "supported_color_modes",
    "swing_mode",
    "target_temp_high",
    "target_temp_low",
    "temperature",
    "temperature_unit",
    "unit_of_measurement",
    "volume_level",
];

/// Arbitrator actions each domain accepts, before the entity's own
/// `supported_features` narrow them down.
pub fn actions_for(domain: &str) -> &'static [&'static str] {
    match domain {
        "light" => &[
            "turn_on",
            "turn_off",
            "toggle",
            "set_brightness",
            "set_color",
            "set_color_temp",
            "set_effect",
            "set_believed_on",
        ],
        "switch" => &["turn_on", "turn_off", "toggle", "set_believed_on"],
        "fan" => &["turn_on", "turn_off", "toggle", "set_speed", "oscillate", "set_direction", "set_preset"],
        "cover" => &["open", "close", "stop", "set_position", "set_tilt"],
        "lock" => &["lock", "unlock"],
        "climate" => &[
            "set_temperature",
            "turn_on",
            "turn_off",
            "set_mode",
            "set_fan_mode",
            "set_swing_mode",
            "set_preset",
            "set_humidity",
        ],
        "media_player" => &[
            "turn_on",
            "turn_off",
            "set_volume",
            "mute",
            "play_pause",
            "next",
            "previous",
            "select_source",
            "set_sound_mode",
        ],
        "scene" | "script" => &["turn_on"],
        "automation" => &["turn_on", "turn_off", "trigger"],
        "button" => &["press", "start_dimming", "stop_dimming", "cycle_white"],
        _ => &[],
    }
}

/// Home Assistant's `supported_features` bits, per domain. From its
/// `FanEntityFeature`, `CoverEntityFeature`, `ClimateEntityFeature`,
/// `LightEntityFeature` and `MediaPlayerEntityFeature`.
mod bits {
    pub const FAN_SET_SPEED: u64 = 1;
    pub const FAN_OSCILLATE: u64 = 2;
    pub const FAN_DIRECTION: u64 = 4;
    pub const FAN_PRESET_MODE: u64 = 8;

    pub const COVER_OPEN: u64 = 1;
    pub const COVER_CLOSE: u64 = 2;
    pub const COVER_SET_POSITION: u64 = 4;
    pub const COVER_STOP: u64 = 8;
    pub const COVER_SET_TILT_POSITION: u64 = 128;

    pub const CLIMATE_TARGET_TEMPERATURE: u64 = 1;
    pub const CLIMATE_TARGET_HUMIDITY: u64 = 4;
    pub const CLIMATE_FAN_MODE: u64 = 8;
    pub const CLIMATE_PRESET_MODE: u64 = 16;
    pub const CLIMATE_SWING_MODE: u64 = 32;
    pub const CLIMATE_TURN_OFF: u64 = 128;
    pub const CLIMATE_TURN_ON: u64 = 256;

    pub const LIGHT_EFFECT: u64 = 4;

    pub const MEDIA_PAUSE: u64 = 1;
    pub const MEDIA_VOLUME_SET: u64 = 4;
    pub const MEDIA_VOLUME_MUTE: u64 = 8;
    pub const MEDIA_PREVIOUS_TRACK: u64 = 16;
    pub const MEDIA_NEXT_TRACK: u64 = 32;
    pub const MEDIA_TURN_ON: u64 = 128;
    pub const MEDIA_TURN_OFF: u64 = 256;
    pub const MEDIA_SELECT_SOURCE: u64 = 2048;
    pub const MEDIA_PLAY: u64 = 16384;
    pub const MEDIA_SELECT_SOUND_MODE: u64 = 65536;
}

/// Longest choice list kept for one action, and longest choice. A light
/// running WLED lists a couple of hundred effects; nobody scrolls that far on
/// a tile, and the Pi keeps every list in memory with the home.
const MAX_OPTIONS: usize = 64;
const MAX_OPTION_LEN: usize = 64;

fn strings(v: &Value) -> Vec<String> {
    list(v)
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= MAX_OPTION_LEN)
        .take(MAX_OPTIONS)
        .map(str::to_string)
        .collect()
}

fn color_modes(state: &Value) -> Option<Vec<&str>> {
    state["attributes"]["supported_color_modes"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect())
}

/// The actions one entity offers: its domain's, less what the entity says it
/// can't do. Most domains report a `supported_features` bit mask (see
/// [`bits`]); lights say what they take in `supported_color_modes`. Where
/// the entity reports nothing (often while unavailable), the long-standing
/// basics stay and the extras go: open and close for covers, on, off and
/// volume for media players, and so on.
pub fn entity_actions(domain: &str, state: &Value) -> Vec<String> {
    use bits::*;
    let all = actions_for(domain);
    let attrs = &state["attributes"];
    let features = attrs["supported_features"].as_u64();
    let has = |bit: u64| features.is_some_and(|f| f & bit != 0);
    let modes = color_modes(state);
    let mode = |want: &[&str]| modes.as_ref().is_none_or(|m| m.iter().any(|x| want.contains(x)));
    let listed = |key: &str| !strings(&attrs[key]).is_empty();
    all.iter()
        .filter(|a| match (domain, **a) {
            ("cover", "open") => features.is_none() || has(COVER_OPEN),
            ("cover", "close") => features.is_none() || has(COVER_CLOSE),
            ("cover", "stop") => has(COVER_STOP),
            ("cover", "set_position") => has(COVER_SET_POSITION),
            ("cover", "set_tilt") => has(COVER_SET_TILT_POSITION),

            ("fan", "set_speed") => has(FAN_SET_SPEED),
            ("fan", "oscillate") => has(FAN_OSCILLATE),
            ("fan", "set_direction") => has(FAN_DIRECTION),
            ("fan", "set_preset") => has(FAN_PRESET_MODE) && listed("preset_modes"),

            // Lights that list their color modes get only what those allow;
            // a plain on/off relay reports `onoff` and gets no slider.
            ("light", "set_brightness") => modes.as_ref().is_none_or(|m| m.iter().any(|x| *x != "onoff")),
            ("light", "set_color") => mode(&["hs", "xy", "rgb", "rgbw", "rgbww"]),
            ("light", "set_color_temp") => mode(&["color_temp", "rgbww"]),
            ("light", "set_effect") => has(LIGHT_EFFECT) && listed("effect_list"),
            // Only for integrations that track an assumed state (see
            // `believed_state_service`); added in `build_discovery`.
            (_, "set_believed_on") => false,

            ("climate", "set_temperature") => features.is_none() || has(CLIMATE_TARGET_TEMPERATURE),
            // Before Home Assistant 2024.2 no climate entity set these bits,
            // yet every one still took turn_on and turn_off.
            ("climate", "turn_on") => features.is_none_or(|f| f & (CLIMATE_TURN_ON | CLIMATE_TURN_OFF) == 0) || has(CLIMATE_TURN_ON),
            ("climate", "turn_off") => features.is_none_or(|f| f & (CLIMATE_TURN_ON | CLIMATE_TURN_OFF) == 0) || has(CLIMATE_TURN_OFF),
            ("climate", "set_mode") => listed("hvac_modes"),
            ("climate", "set_fan_mode") => has(CLIMATE_FAN_MODE) && listed("fan_modes"),
            ("climate", "set_swing_mode") => has(CLIMATE_SWING_MODE) && listed("swing_modes"),
            ("climate", "set_preset") => has(CLIMATE_PRESET_MODE) && listed("preset_modes"),
            ("climate", "set_humidity") => has(CLIMATE_TARGET_HUMIDITY),

            ("media_player", "turn_on") => features.is_none() || has(MEDIA_TURN_ON),
            ("media_player", "turn_off") => features.is_none() || has(MEDIA_TURN_OFF),
            ("media_player", "set_volume") => features.is_none() || has(MEDIA_VOLUME_SET),
            ("media_player", "mute") => has(MEDIA_VOLUME_MUTE),
            ("media_player", "play_pause") => has(MEDIA_PLAY) || has(MEDIA_PAUSE),
            ("media_player", "next") => has(MEDIA_NEXT_TRACK),
            ("media_player", "previous") => has(MEDIA_PREVIOUS_TRACK),
            ("media_player", "select_source") => has(MEDIA_SELECT_SOURCE) && listed("source_list"),
            ("media_player", "set_sound_mode") => has(MEDIA_SELECT_SOUND_MODE) && listed("sound_mode_list"),
            _ => true,
        })
        .map(|a| a.to_string())
        .collect()
}

fn range(attrs: &Value, min: &str, max: &str, step: Option<f64>) -> Option<ValueRange> {
    let (min, max) = (attrs[min].as_f64()?, attrs[max].as_f64()?);
    (min.is_finite() && max.is_finite() && min < max).then_some(ValueRange { min, max, step })
}

/// The choices and ranges behind an entity's `actions` (from
/// [`entity_actions`]), in Arbitrator's action words. `None` when the entity
/// is unavailable and reports nothing, so what was stored before stays.
pub fn entity_controls(domain: &str, state: &Value, actions: &[String]) -> Option<Controls> {
    let attrs = &state["attributes"];
    if state["state"].as_str() == Some("unavailable") && attrs["supported_features"].is_null() && color_modes(state).is_none() {
        return None;
    }
    let can = |a: &str| actions.iter().any(|x| x == a);
    let mut c = Controls::default();
    let mut option = |action: &str, key: &str| {
        if can(action) {
            let v = strings(&attrs[key]);
            if !v.is_empty() {
                c.options.insert(action.to_string(), v);
            }
        }
    };
    match domain {
        "fan" => option("set_preset", "preset_modes"),
        "light" => option("set_effect", "effect_list"),
        "climate" => {
            option("set_mode", "hvac_modes");
            option("set_fan_mode", "fan_modes");
            option("set_swing_mode", "swing_modes");
            option("set_preset", "preset_modes");
        }
        "media_player" => {
            option("select_source", "source_list");
            option("set_sound_mode", "sound_mode_list");
        }
        _ => {}
    }
    if can("set_direction") {
        c.options.insert("set_direction".into(), vec!["forward".into(), "reverse".into()]);
    }
    match domain {
        "fan" if can("set_speed") => {
            // Home Assistant gives `percentage_step` (100 / speeds). A fan
            // with three speeds steps by 33.33.
            let step = attrs["percentage_step"].as_f64().filter(|s| *s > 0.0 && *s < 100.0);
            c.ranges.insert("set_speed".into(), ValueRange { min: 0.0, max: 100.0, step });
        }
        "light" if can("set_color_temp") => {
            if let Some(r) = range(attrs, "min_color_temp_kelvin", "max_color_temp_kelvin", None) {
                c.ranges.insert("set_color_temp".into(), r);
            }
        }
        "climate" => {
            if can("set_temperature") {
                let step = attrs["target_temp_step"].as_f64().filter(|s| *s > 0.0);
                if let Some(r) = range(attrs, "min_temp", "max_temp", step) {
                    c.ranges.insert("set_temperature".into(), r);
                }
            }
            if can("set_humidity") {
                if let Some(r) = range(attrs, "min_humidity", "max_humidity", Some(1.0)) {
                    c.ranges.insert("set_humidity".into(), r);
                }
            }
        }
        _ => {}
    }
    Some(c)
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
        ("set_position", "cover") => {
            ("cover", "set_cover_position", json!({ "position": a.value?.clamp(0.0, 100.0).round() }))
        }
        ("set_tilt", "cover") => {
            ("cover", "set_cover_tilt_position", json!({ "tilt_position": a.value?.clamp(0.0, 100.0).round() }))
        }
        ("set_speed", "fan") => ("fan", "set_percentage", json!({ "percentage": a.value?.clamp(0.0, 100.0).round() })),
        ("oscillate", "fan") => ("fan", "oscillate", json!({ "oscillating": a.value? != 0.0 })),
        ("set_direction", "fan") => ("fan", "set_direction", json!({ "direction": option(a)? })),
        ("set_preset", "fan") => ("fan", "set_preset_mode", json!({ "preset_mode": option(a)? })),
        ("set_preset", "climate") => ("climate", "set_preset_mode", json!({ "preset_mode": option(a)? })),
        ("set_mode", "climate") => ("climate", "set_hvac_mode", json!({ "hvac_mode": option(a)? })),
        ("set_fan_mode", "climate") => ("climate", "set_fan_mode", json!({ "fan_mode": option(a)? })),
        ("set_swing_mode", "climate") => ("climate", "set_swing_mode", json!({ "swing_mode": option(a)? })),
        ("set_humidity", "climate") => ("climate", "set_humidity", json!({ "humidity": a.value?.clamp(0.0, 100.0).round() })),
        ("set_effect", "light") => ("light", "turn_on", json!({ "effect": option(a)? })),
        ("mute", "media_player") => ("media_player", "volume_mute", json!({ "is_volume_muted": a.value? != 0.0 })),
        ("play_pause", "media_player") => ("media_player", "media_play_pause", json!({})),
        ("next", "media_player") => ("media_player", "media_next_track", json!({})),
        ("previous", "media_player") => ("media_player", "media_previous_track", json!({})),
        ("select_source", "media_player") => ("media_player", "select_source", json!({ "source": option(a)? })),
        ("set_sound_mode", "media_player") => {
            ("media_player", "select_sound_mode", json!({ "sound_mode": option(a)? }))
        }
        ("trigger", "automation") => ("automation", "trigger", json!({})),
        // A button does one thing; the action word only says which.
        // Only Bond entities offer this action (see `believed_state_service`).
        ("set_believed_on", "light") => {
            ("bond", "set_light_power_tracked_state", json!({ "power_state": a.value? != 0.0 }))
        }
        ("set_believed_on", "switch") => {
            ("bond", "set_switch_power_tracked_state", json!({ "power_state": a.value? != 0.0 }))
        }
        ("press" | "start_dimming" | "stop_dimming" | "cycle_white", "button") => ("button", "press", json!({})),
        ("turn_on", _) => (d, "turn_on", json!({})),
        ("turn_off", _) => (d, "turn_off", json!({})),
        ("toggle", _) => (d, "toggle", json!({})),
        _ => return None,
    };
    Some((domain.to_string(), service, data))
}

/// Whether doing it twice ends the same as doing it once, so an action can be
/// sent again when it isn't known to have arrived.
pub fn repeatable(action: &str) -> bool {
    !matches!(
        action,
        "toggle"
            | "press"
            | "trigger"
            | "play_pause"
            | "next"
            | "previous"
            | "start_dimming"
            | "stop_dimming"
            | "cycle_white"
            | "ask_assistant"
            | "show_message"
    )
}

/// The action's choice, when it has a sensible one.
fn option(a: &Action) -> Option<&str> {
    a.option.as_deref().map(str::trim).filter(|o| !o.is_empty() && o.len() <= MAX_OPTION_LEN)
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
    translation_key: Option<&'a str>,
}

/// Integrations that only assume whether a light or switch is on (a Bond
/// hub sends remote-control codes and hears nothing back) and let that
/// assumption be corrected without sending the device anything. Arbitrator's
/// `set_believed_on` (value 1 on, 0 off) maps to the integration's service.
pub fn believed_state_service(platform: Option<&str>, domain: &str) -> Option<&'static str> {
    match (platform, domain) {
        (Some("bond"), "light") => Some("set_light_power_tracked_state"),
        (Some("bond"), "switch") => Some("set_switch_power_tracked_state"),
        _ => None,
    }
}

/// Longest text for an action that takes one.
const MAX_TEXT_LEN: usize = 500;

/// The action a media player takes free text for (in `option`), by the
/// integration behind it. An Echo carries out a request as if it had been
/// spoken to it; an LG TV shows a message over whatever is on.
pub fn text_action(platform: Option<&str>, domain: &str) -> Option<&'static str> {
    match (platform, domain) {
        (Some("alexa_devices"), "media_player") => Some("ask_assistant"),
        (Some("webostv"), "media_player") => Some("show_message"),
        _ => None,
    }
}

/// The script step for a [`text_action`]. Neither service takes an entity:
/// Alexa's wants the device, and each LG TV has a notify service of its own,
/// named after its integration entry. Home Assistant looks both up from the
/// entity when it runs the step, so a renamed TV or a new Echo needs nothing
/// here. `None` for other actions, and without text.
pub fn text_step(a: &Action) -> Option<Value> {
    // It goes into a quoted string of the templates below.
    let id = &a.external_id;
    if !id.starts_with("media_player.") || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.')) {
        return None;
    }
    let text = a.option.as_deref().map(str::trim).filter(|t| !t.is_empty() && t.chars().count() <= MAX_TEXT_LEN)?;
    // Someone's words are never a template.
    let text = text.replace('{', "(").replace('}', ")");
    match a.action.as_str() {
        "ask_assistant" => Some(json!({
            "action": "alexa_devices.send_text_command",
            "data": { "device_id": format!("{{{{ device_id('{id}') }}}}"), "text_command": text },
        })),
        "show_message" => Some(json!({
            "action": format!("notify.{{{{ config_entry_attr(config_entry_id('{id}'), 'title') | slugify }}}}"),
            "data": { "message": text },
        })),
        _ => None,
    }
}

/// What a source button does, in Arbitrator's words, when Arbitrator knows:
/// a Bond fan remote's Start dimmer starts the light ramping bright to dim
/// and back, Stop actions stops it, Toggle light temperature steps through
/// the light's whites. Read from the integration's own `translation_key`,
/// which doesn't change with the language Home Assistant shows.
pub fn button_action(platform: Option<&str>, translation_key: Option<&str>) -> &'static str {
    match (platform, translation_key) {
        (Some("bond"), Some("start_dimmer")) => "start_dimming",
        (Some("bond"), Some("stop_actions")) => "stop_dimming",
        (Some("bond"), Some("toggle_light_temp")) => "cycle_white",
        _ => "press",
    }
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
                    translation_key: str_of(e, "translation_key"),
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

    // A button joins only a device that has something else to show: a
    // remote's extra commands (dim, light temperature) next to the fan or
    // light they work. Loose buttons (restart, identify) stay out.
    let has_more: std::collections::HashSet<&str> = kept
        .iter()
        .filter(|k| !k.id.starts_with("button."))
        .filter_map(|k| k.reg.and_then(|r| r.device_id))
        .collect();
    let kept: Vec<Kept> = kept
        .into_iter()
        .filter(|k| !k.id.starts_with("button.") || k.reg.and_then(|r| r.device_id).is_some_and(|d| has_more.contains(d)))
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
        let platform = k.reg.and_then(|r| r.platform);
        let actions = if domain == "button" {
            vec![button_action(platform, k.reg.and_then(|r| r.translation_key)).to_string()]
        } else {
            let mut a = entity_actions(&domain, s);
            if believed_state_service(platform, &domain).is_some() {
                a.push("set_believed_on".into());
            }
            a.extend(text_action(platform, &domain).map(str::to_string));
            a
        };
        let controls = entity_controls(&domain, s, &actions);
        let via = route(k.reg.and_then(|r| r.platform), device_id.and_then(|d| maker.get(d).copied()));

        out.entities.push(DiscoveredEntity {
            external_id: k.id.to_string(),
            name,
            actions,
            controls,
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
    fn echos_and_lg_tvs_take_text() {
        let states = json!([
            { "entity_id": "media_player.echo", "state": "idle", "attributes": { "friendly_name": "Echo" } },
            { "entity_id": "media_player.tv", "state": "on", "attributes": { "friendly_name": "TV" } },
            { "entity_id": "media_player.other", "state": "on", "attributes": { "friendly_name": "Other" } }
        ]);
        let entities = json!([
            { "entity_id": "media_player.echo", "platform": "alexa_devices" },
            { "entity_id": "media_player.tv", "platform": "webostv" },
            { "entity_id": "media_player.other", "platform": "sonos" }
        ]);
        let d = build_discovery(&states, &json!([]), None, &json!([]), &entities, &[], &[]);
        let takes = |id: &str, action: &str| {
            d.entities.iter().find(|e| e.external_id == id).unwrap().actions.iter().any(|a| a == action)
        };
        assert!(takes("media_player.echo", "ask_assistant") && !takes("media_player.echo", "show_message"));
        assert!(takes("media_player.tv", "show_message") && !takes("media_player.tv", "ask_assistant"));
        assert!(!takes("media_player.other", "ask_assistant") && !takes("media_player.other", "show_message"));
    }

    #[test]
    fn text_goes_out_as_plain_words() {
        let a = |id: &str, action: &str, text: &str| Action {
            external_id: id.into(),
            action: action.into(),
            option: Some(text.into()),
            ..Default::default()
        };
        assert_eq!(
            text_step(&a("media_player.echo", "ask_assistant", " play jazz ")).unwrap(),
            json!({ "action": "alexa_devices.send_text_command",
                    "data": { "device_id": "{{ device_id('media_player.echo') }}", "text_command": "play jazz" } })
        );
        let tv = text_step(&a("media_player.tv", "show_message", "{{ states('lock.front') }}")).unwrap();
        assert_eq!(tv["action"], "notify.{{ config_entry_attr(config_entry_id('media_player.tv'), 'title') | slugify }}");
        assert_eq!(tv["data"]["message"], "(( states('lock.front') ))");
        assert!(text_step(&a("media_player.tv", "show_message", "  ")).is_none());
        assert!(text_step(&a("media_player.tv') }}", "show_message", "hi")).is_none());
        assert!(text_step(&a("light.tv", "show_message", "hi")).is_none());
        assert!(text_step(&a("media_player.tv", "turn_on", "hi")).is_none());
        assert!(!repeatable("show_message") && !repeatable("ask_assistant"));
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
        Action { external_id: id.into(), action: action.into(), value, saturation: None, option: None }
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
        // A light that says nothing keeps everything but effects, which
        // need a list to choose from.
        assert_eq!(
            entity_actions("light", &json!({})),
            ["turn_on", "turn_off", "toggle", "set_brightness", "set_color", "set_color_temp"]
        );
    }

    #[test]
    fn blinds_with_position_and_tilt_get_sliders() {
        // open + close + set_position + stop + set_tilt_position.
        let st = json!({ "state": "open", "attributes": { "supported_features": 1 + 2 + 4 + 8 + 128, "current_position": 40 } });
        assert_eq!(entity_actions("cover", &st), ["open", "close", "stop", "set_position", "set_tilt"]);
        assert_eq!(
            service_for(&act("cover.blind", "set_position", Some(42.4))),
            Some(("cover".into(), "set_cover_position", json!({ "position": 42.0 })))
        );
        assert_eq!(
            service_for(&act("cover.blind", "set_tilt", Some(101.0))),
            Some(("cover".into(), "set_cover_tilt_position", json!({ "tilt_position": 100.0 })))
        );
    }

    fn opt(id: &str, action: &str, option: &str) -> Action {
        Action { external_id: id.into(), action: action.into(), option: Some(option.into()), ..Default::default() }
    }

    #[test]
    fn fans_report_speeds_presets_oscillation_and_direction() {
        let st = json!({ "state": "on", "attributes": {
            "supported_features": 1 + 2 + 4 + 8 + 16 + 32,
            "percentage": 66, "percentage_step": 33.333333, "oscillating": false, "direction": "forward",
            "preset_modes": ["breeze", "sleep"], "preset_mode": null
        } });
        let actions = entity_actions("fan", &st);
        assert_eq!(actions, ["turn_on", "turn_off", "toggle", "set_speed", "oscillate", "set_direction", "set_preset"]);
        let c = entity_controls("fan", &st, &actions).unwrap();
        assert_eq!(c.options_for("set_preset"), ["breeze", "sleep"]);
        assert_eq!(c.options_for("set_direction"), ["forward", "reverse"]);
        let speed = c.ranges["set_speed"];
        assert_eq!((speed.min, speed.max), (0.0, 100.0));
        assert!((speed.step.unwrap() - 33.33).abs() < 0.01);

        // An on/off fan with no mask offers on and off only.
        let plain = json!({ "state": "off", "attributes": {} });
        assert_eq!(entity_actions("fan", &plain), ["turn_on", "turn_off", "toggle"]);
        assert_eq!(entity_controls("fan", &plain, &entity_actions("fan", &plain)), Some(Controls::default()));

        assert_eq!(
            service_for(&act("fan.f", "set_speed", Some(33.4))),
            Some(("fan".into(), "set_percentage", json!({ "percentage": 33.0 })))
        );
        assert_eq!(
            service_for(&act("fan.f", "oscillate", Some(1.0))),
            Some(("fan".into(), "oscillate", json!({ "oscillating": true })))
        );
        assert_eq!(
            service_for(&opt("fan.f", "set_direction", "reverse")),
            Some(("fan".into(), "set_direction", json!({ "direction": "reverse" })))
        );
        assert_eq!(
            service_for(&opt("fan.f", "set_preset", "sleep")),
            Some(("fan".into(), "set_preset_mode", json!({ "preset_mode": "sleep" })))
        );
        // Option actions without an option are refused.
        assert_eq!(service_for(&act("fan.f", "set_preset", None)), None);
        assert_eq!(service_for(&opt("fan.f", "set_preset", "  ")), None);
    }

    #[test]
    fn thermostats_report_modes_and_limits() {
        let st = json!({ "state": "heat", "attributes": {
            // target temperature, fan mode, preset, turn off, turn on.
            "supported_features": 1 + 8 + 16 + 128 + 256,
            "hvac_modes": ["off", "heat", "cool", "heat_cool"], "fan_modes": ["auto", "on"],
            "preset_modes": ["home", "away"], "swing_modes": ["on", "off"],
            "min_temp": 7, "max_temp": 35, "target_temp_step": 0.5, "temperature": 21
        } });
        let actions = entity_actions("climate", &st);
        assert_eq!(actions, ["set_temperature", "turn_on", "turn_off", "set_mode", "set_fan_mode", "set_preset"]);
        let c = entity_controls("climate", &st, &actions).unwrap();
        assert_eq!(c.options_for("set_mode"), ["off", "heat", "cool", "heat_cool"]);
        assert_eq!(c.options_for("set_fan_mode"), ["auto", "on"]);
        // Swing modes listed, but the mask says no: left out.
        assert!(c.options_for("set_swing_mode").is_empty());
        assert_eq!(c.ranges["set_temperature"], ValueRange { min: 7.0, max: 35.0, step: Some(0.5) });
        assert_eq!(
            service_for(&opt("climate.c", "set_mode", "cool")),
            Some(("climate".into(), "set_hvac_mode", json!({ "hvac_mode": "cool" })))
        );
        assert_eq!(service_for(&opt("climate.c", "set_fan_mode", "on")).unwrap().1, "set_fan_mode");
        assert_eq!(service_for(&opt("climate.c", "set_preset", "away")).unwrap().1, "set_preset_mode");

        // Older climate entities set neither turn bit yet take both.
        let old = json!({ "state": "heat", "attributes": { "supported_features": 1, "hvac_modes": ["off", "heat"] } });
        assert_eq!(entity_actions("climate", &old), ["set_temperature", "turn_on", "turn_off", "set_mode"]);
    }

    #[test]
    fn media_players_report_transport_and_sources() {
        // pause, volume set, mute, previous, next, on, off, select source, play.
        let st = json!({ "state": "playing", "attributes": {
            "supported_features": 1 + 4 + 8 + 16 + 32 + 128 + 256 + 2048 + 16384,
            "source_list": ["TV", "Spotify"], "source": "TV", "sound_mode_list": ["movie"]
        } });
        let actions = entity_actions("media_player", &st);
        assert_eq!(
            actions,
            ["turn_on", "turn_off", "set_volume", "mute", "play_pause", "next", "previous", "select_source"]
        );
        let c = entity_controls("media_player", &st, &actions).unwrap();
        assert_eq!(c.options_for("select_source"), ["TV", "Spotify"]);
        assert!(c.options_for("set_sound_mode").is_empty());
        assert_eq!(
            service_for(&act("media_player.tv", "mute", Some(0.0))),
            Some(("media_player".into(), "volume_mute", json!({ "is_volume_muted": false })))
        );
        assert_eq!(service_for(&act("media_player.tv", "next", None)).unwrap().1, "media_next_track");
        assert_eq!(service_for(&opt("media_player.tv", "select_source", "Spotify")).unwrap().1, "select_source");
    }

    #[test]
    fn lights_follow_their_color_modes_and_list_effects() {
        let relay = json!({ "state": "on", "attributes": { "supported_color_modes": ["onoff"] } });
        assert_eq!(entity_actions("light", &relay), ["turn_on", "turn_off", "toggle"]);
        let white = json!({ "state": "on", "attributes": {
            "supported_color_modes": ["color_temp"], "min_color_temp_kelvin": 2200, "max_color_temp_kelvin": 6500,
            "supported_features": 4, "effect_list": ["candle", "fireplace"]
        } });
        let actions = entity_actions("light", &white);
        assert_eq!(actions, ["turn_on", "turn_off", "toggle", "set_brightness", "set_color_temp", "set_effect"]);
        let c = entity_controls("light", &white, &actions).unwrap();
        assert_eq!(c.ranges["set_color_temp"], ValueRange { min: 2200.0, max: 6500.0, step: None });
        assert_eq!(c.options_for("set_effect"), ["candle", "fireplace"]);
        assert_eq!(
            service_for(&opt("light.l", "set_effect", "candle")),
            Some(("light".into(), "turn_on", json!({ "effect": "candle" })))
        );
    }

    #[test]
    fn buttons_join_only_devices_with_more_to_show() {
        let states = json!([
            { "entity_id": "fan.bedroom", "state": "on", "attributes": { "friendly_name": "Bedroom fan" } },
            { "entity_id": "button.bedroom_start_dimmer", "state": "unknown", "attributes": { "friendly_name": "Bedroom fan Start dimmer" } },
            { "entity_id": "button.lonely", "state": "unknown", "attributes": { "friendly_name": "Lonely" } },
            { "entity_id": "button.no_device", "state": "unknown", "attributes": {} }
        ]);
        let devices = json!([{ "id": "dev_fan", "name": "Bedroom fan" }, { "id": "dev_other", "name": "Hub" }]);
        let entities = json!([
            { "entity_id": "fan.bedroom", "device_id": "dev_fan" },
            { "entity_id": "button.bedroom_start_dimmer", "device_id": "dev_fan" },
            { "entity_id": "button.lonely", "device_id": "dev_other" }
        ]);
        let d = build_discovery(&states, &json!([]), None, &devices, &entities, &[], &[]);
        let ids: Vec<_> = d.entities.iter().map(|e| e.external_id.as_str()).collect();
        assert_eq!(ids, ["button.bedroom_start_dimmer", "fan.bedroom"]);
        assert_eq!(d.entities[0].actions, ["press"]);
        assert_eq!(service_for(&act("button.bedroom_start_dimmer", "press", None)).unwrap().1, "press");
    }

    #[test]
    fn bond_remote_buttons_get_their_meaning() {
        let states = json!([
            { "entity_id": "fan.bedroom", "state": "on", "attributes": {} },
            { "entity_id": "button.bedroom_start_dimmer", "state": "unknown", "attributes": {} },
            { "entity_id": "button.bedroom_stop_actions", "state": "unknown", "attributes": {} },
            { "entity_id": "button.bedroom_toggle_light_temperature", "state": "unknown", "attributes": {} },
            { "entity_id": "button.bedroom_toggle_power", "state": "unknown", "attributes": {} }
        ]);
        let reg = |id: &str, key: &str| json!({ "entity_id": id, "device_id": "dev_fan", "platform": "bond", "translation_key": key });
        let entities = json!([
            { "entity_id": "fan.bedroom", "device_id": "dev_fan", "platform": "bond" },
            reg("button.bedroom_start_dimmer", "start_dimmer"),
            reg("button.bedroom_stop_actions", "stop_actions"),
            reg("button.bedroom_toggle_light_temperature", "toggle_light_temp"),
            reg("button.bedroom_toggle_power", "toggle_power"),
        ]);
        let d = build_discovery(&states, &json!([]), None, &json!([{ "id": "dev_fan", "name": "Bedroom fan" }]), &entities, &[], &[]);
        let action = |id: &str| d.entities.iter().find(|e| e.external_id == id).unwrap().actions.clone();
        assert_eq!(action("button.bedroom_start_dimmer"), ["start_dimming"]);
        assert_eq!(action("button.bedroom_stop_actions"), ["stop_dimming"]);
        assert_eq!(action("button.bedroom_toggle_light_temperature"), ["cycle_white"]);
        assert_eq!(action("button.bedroom_toggle_power"), ["press"]);
        // Another integration's button with the same key means nothing special.
        assert_eq!(button_action(Some("other"), Some("start_dimmer")), "press");
        assert_eq!(service_for(&act("button.bedroom_stop_actions", "stop_dimming", None)).unwrap().1, "press");
        assert_eq!(service_for(&act("fan.bedroom", "stop_dimming", None)), None);
    }

    #[test]
    fn bond_lights_can_have_their_assumed_state_corrected() {
        let states = json!([
            { "entity_id": "light.fan_light", "state": "on", "attributes": { "supported_color_modes": ["onoff"] } },
            { "entity_id": "light.hue", "state": "on", "attributes": { "supported_color_modes": ["onoff"] } }
        ]);
        let entities = json!([
            { "entity_id": "light.fan_light", "platform": "bond" },
            { "entity_id": "light.hue", "platform": "hue" }
        ]);
        let d = build_discovery(&states, &json!([]), None, &json!([]), &entities, &[], &[]);
        assert_eq!(d.entities[0].actions, ["turn_on", "turn_off", "toggle", "set_believed_on"]);
        assert_eq!(d.entities[1].actions, ["turn_on", "turn_off", "toggle"]);
        assert_eq!(
            service_for(&act("light.fan_light", "set_believed_on", Some(0.0))),
            Some(("bond".into(), "set_light_power_tracked_state", json!({ "power_state": false })))
        );
    }

    #[test]
    fn choice_lists_are_bounded() {
        let many: Vec<String> = (0..300).map(|i| format!("effect {i}")).collect();
        let st = json!({ "state": "on", "attributes": {
            "supported_color_modes": ["hs"], "supported_features": 4,
            "effect_list": many, "effect": "effect 1"
        } });
        let actions = entity_actions("light", &st);
        let c = entity_controls("light", &st, &actions).unwrap();
        assert_eq!(c.options_for("set_effect").len(), MAX_OPTIONS);
    }

    #[test]
    fn an_unavailable_entity_keeps_its_stored_controls() {
        let st = json!({ "state": "unavailable", "attributes": { "friendly_name": "Fan" } });
        assert_eq!(entity_controls("fan", &st, &entity_actions("fan", &st)), None);
        // Home Assistant keeps capability attributes on an unavailable entity
        // when it can; then they still count.
        let st = json!({ "state": "unavailable", "attributes": { "supported_features": 8, "preset_modes": ["eco"] } });
        assert!(entity_controls("fan", &st, &entity_actions("fan", &st)).is_some());
    }

    #[test]
    fn pushed_states_keep_current_values_but_not_choice_lists() {
        let s = entity_state(&json!({ "state": "on", "attributes": {
            "preset_mode": "sleep", "preset_modes": ["sleep", "breeze"], "oscillating": true, "percentage": 50
        } }))
        .unwrap();
        assert_eq!(s.attributes.get("preset_mode"), Some(&json!("sleep")));
        assert_eq!(s.attributes.get("oscillating"), Some(&json!(true)));
        assert!(!s.attributes.contains_key("preset_modes"));
    }
}
