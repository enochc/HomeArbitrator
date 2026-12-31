//! Ready-made rules: turned on per room with one switch, no editor.
//!
//! A rule that is on is one Home Assistant automation with a fixed id
//! (`arbitrator_room_rule__<rule>_<room id>`) plus a row in the `rules` table;
//! turning it off removes both. The config is built from the room as it is
//! now, so [`resync`] sends it again after the room, its lights or their
//! routes change.
//!
//! To add a rule: a name in [`RULES`], its config in [`compile`], and its
//! title and text in the app (`RoomRuleCard` in automations.slint).

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use arbitrator_api::{codes, room_key, room_rules, Device, Entity, Home, RoomLight, RoomRule, RoomRulePatch, RuleLight, RuleOptions};
use arbitrator_core::{home, house};
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};

use super::{
    entity_label, escape_jinja, room_spellings,
    welcome::{screens, NOT_ON},
    HaAutoState,
};
use crate::{
    bad_body, error, internal,
    voice::{
        self,
        lexicon::{lex, normalize, Lexicon},
    },
    App,
};

/// Every rule the app can offer.
pub const RULES: &[&str] = &[room_rules::LIGHTS_FOLLOW];

/// The double underscore keeps these apart from the ids `slug_for` makes.
const ID_PREFIX: &str = "arbitrator_room_rule__";
/// `kind` of these rows in the `rules` table.
const KIND: &str = "room_rule";
/// The same for a rule's settings, one row per rule for the whole house.
const OPTIONS_KIND: &str = "room_rule_options";
/// The longest wait before the lights go off, in minutes.
const MAX_OFF_AFTER: u32 = 240;

/// One change at a time, so a resync can't bring back a rule being turned off.
static CHANGING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) fn rule_id(rule: &str, room: i64) -> String {
    format!("{ID_PREFIX}{rule}_{room}")
}

/// The rule and room an id stands for.
fn parse_id(id: &str) -> Option<(&'static str, i64)> {
    let (rule, room) = id.strip_prefix(ID_PREFIX)?.rsplit_once('_')?;
    Some((RULES.iter().find(|r| **r == rule)?, room.parse().ok()?))
}

/// These have their own list and switches, so the automation list skips them.
pub fn is_room_rule(id: &str) -> bool {
    id.starts_with(ID_PREFIX)
}

/// How long the light rule waits for a light that is off the network.
const LIGHT_BACK: &str = "00:10:00";
/// How long it waits to see a command take effect, or the light drop out.
const LIGHT_ANSWERS: &str = "00:01:00";
/// How often it tries a light that keeps dropping out.
const LIGHT_TRIES: u32 = 3;

/// Which devices a person put in or took out (`home::lights_follow`).
pub(crate) type Choices = HashMap<i64, bool>;

/// What to switch for a device the light rule could control: its light, or
/// the switch of a plug. The preferred route comes first. `None` for the rest.
fn light_of(d: &Device) -> Option<&Entity> {
    let can = |e: &&Entity| ["turn_on", "turn_off"].iter().all(|a| e.actions.iter().any(|x| x == a));
    let mut usable = d.entities.iter().filter(can);
    usable.clone().find(|e| e.domain == "light").or_else(|| usable.find(|e| d.kind == "light" || (d.kind == "switch" && e.domain == "switch")))
}

/// Whether a device is a light unless someone says otherwise: it is one to
/// Home Assistant, or it is a plug whose name says it powers one ("Smart
/// Light1 Socket"). The words are the voice lexicon's, so they follow its
/// language. Any other plug could be a heater or a computer.
fn is_light(d: &Device, e: &Entity) -> bool {
    if e.domain == "light" || d.kind == "light" {
        return true;
    }
    let Some(words) = lex().kinds.get("light") else { return false };
    // "Light1" is the word "light" too.
    let says = |name: &str| Lexicon::says(&normalize(&name.replace(|c: char| c.is_numeric(), " ")), words);
    says(&d.name) || says(&e.name) || d.aliases.iter().any(|a| says(a))
}

/// Every device in the room the light rule could control, and whether it does.
fn candidates<'a>(home: &'a Home, choices: &Choices, room: i64) -> Vec<(&'a Device, &'a Entity, bool)> {
    home.devices
        .iter()
        .filter(|d| !d.hidden && d.room_id == Some(room))
        .filter_map(|d| light_of(d).map(|e| (d, e, choices.get(&d.id).copied().unwrap_or_else(|| is_light(d, e)))))
        .collect()
}

fn lights_in<'a>(home: &'a Home, choices: &Choices, room: i64) -> Vec<&'a Entity> {
    candidates(home, choices, room).into_iter().filter(|(.., on)| *on).map(|(_, e, _)| e).collect()
}

/// The same, as clients get them (`Room::lights`).
pub(crate) fn room_lights(home: &Home, choices: &Choices, room: i64) -> Vec<RoomLight> {
    let lights = candidates(home, choices, room).into_iter().filter(|(.., on)| *on);
    lights.map(|(d, e, _)| RoomLight { device_id: d.id, entity_id: e.id.clone() }).collect()
}

/// What people have set for the light rule.
pub(super) struct Settings {
    choices: Choices,
    /// [`off_after`].
    pub(super) off_after: u32,
    /// Rooms where nothing happens at sunset (`home::no_lights_at_sunset`).
    not_at_sunset: HashSet<i64>,
    /// Rooms where a TV that is on keeps the lights off (`home::tv_welcome`).
    tv_welcome: HashSet<i64>,
}

pub(super) fn settings(c: &rusqlite::Connection) -> rusqlite::Result<Settings> {
    Ok(Settings {
        choices: home::lights_follow(c)?,
        off_after: off_after(c)?,
        not_at_sunset: home::no_lights_at_sunset(c)?,
        tv_welcome: home::tv_welcome(c)?,
    })
}

/// What the rules are made from.
fn load(c: &rusqlite::Connection) -> rusqlite::Result<(Home, Settings)> {
    Ok((home::load_home(c, false)?, settings(c)?))
}

fn options_name(rule: &str) -> String {
    format!("{rule}_options")
}

/// Minutes the lights stay on after the last person leaves; 0 until it is set.
fn off_after(c: &rusqlite::Connection) -> rusqlite::Result<u32> {
    let saved = house::get_rule(c, &options_name(room_rules::LIGHTS_FOLLOW))?;
    Ok(saved.and_then(|v| serde_json::from_value::<RuleOptions>(v).ok()).map_or(0, |o| o.off_after_min))
}

/// How many people are in the room, compared with `test`. `occupants` holds
/// the scanners' spelling of the room ("ViewRoom"), so both sides are reduced
/// the way [`room_key`] does it: lower case, letters and digits only.
fn occupied(presence_entity: &str, home: &Home, room: &str, test: &str) -> String {
    let mut keys: Vec<String> = room_spellings(home, &[], room).iter().map(|n| room_key(n)).filter(|k| !k.is_empty()).collect();
    keys.sort();
    keys.dedup();
    let keys: Vec<String> = keys.iter().map(|k| format!("'{k}'")).collect();
    format!(
        "{{{{ (state_attr('{}', 'occupants') or {{}}).values() | map('lower') | map('regex_replace', '[\\\\W_]+', '') \
         | select('in', [{}]) | list | length {test} }}}}",
        escape_jinja(presence_entity),
        keys.join(", ")
    )
}

/// Steps that switch one light, and catch up with one that is off the network.
/// Home Assistant drops a command to an unavailable light, so this waits for it
/// to come back. A light can also drop out just as the command is sent and miss
/// it: then the command goes again once it is back.
///
/// A light only gets a command when it is in the other state, and only again
/// after dropping out: some remotes only toggle, and a repeated "off" could
/// turn one on. `homeassistant.turn_on` also takes a switch that runs a light.
fn switch_light(light: &str, service: &str, from: &str, to: &str) -> Value {
    json!({
        "if": [{ "condition": "template", "value_template": format!("{{{{ not is_state('{light}', '{to}') }}}}") }],
        "then": [{ "repeat": {
            "sequence": [
                {
                    "wait_template": format!("{{{{ states('{light}') in ['on', 'off'] }}}}"),
                    "timeout": LIGHT_BACK,
                    "continue_on_timeout": true,
                },
                {
                    "if": [{ "condition": "state", "entity_id": light, "state": from }],
                    "then": [{
                        "action": format!("homeassistant.{service}"),
                        "target": { "entity_id": light },
                        "continue_on_error": true,
                    }],
                },
                // Long enough for the cloud to notice that the light is gone.
                {
                    "wait_template": format!("{{{{ states('{light}') != '{from}' }}}}"),
                    "timeout": LIGHT_ANSWERS,
                    "continue_on_timeout": true,
                },
            ],
            "until": [{
                "condition": "template",
                "value_template": format!("{{{{ states('{light}') in ['on', 'off'] or repeat.index >= {LIGHT_TRIES} }}}}"),
            }],
        } }],
    })
}

/// The automation for `rule` in `room`, or `None` when either is gone. With
/// nothing to control right now (its lights may only be missing while Home
/// Assistant starts) it does nothing but stays on.
fn compile(rule: &str, room: i64, home: &Home, set: &Settings, presence_entity: &str) -> Option<Value> {
    let name = &home.rooms.iter().find(|r| r.id == room)?.name;
    match rule {
        room_rules::LIGHTS_FOLLOW => {
            let mut lights: Vec<&str> = lights_in(home, &set.choices, room).iter().map(|e| e.id.as_str()).collect();
            lights.sort_unstable();
            // All at once, so a slow or missing light doesn't hold up the rest.
            let switch = |service: &str, from: &str, to: &str| -> Value {
                json!({ "parallel": lights.iter().map(|l| switch_light(l, service, from, to)).collect::<Vec<_>>() })
            };
            let night = json!({ "condition": "state", "entity_id": "sun.sun", "state": "below_horizon" });
            // The run that turned the lights on stays until the room empties
            // (`mode: restart` ends it). So one still running when the last
            // person leaves means the lights are ours to turn off, even after
            // sunrise. Nothing else happens by day.
            let ours = json!({ "condition": "template", "value_template": "{{ this.attributes.current | default(0) | int(0) > 0 }}" });
            // The last person turned their phone's beacon off. They may still be
            // there, so the lights stay as they are, and theirs to turn off.
            let left = json!({ "condition": "template", "value_template": format!(
                "{{{{ not is_state('{}', '{}') }}}}", escape_jinja(presence_entity), crate::presence::UNKNOWN
            ) });
            let enter = json!([switch("turn_on", "off", "on"), { "wait_template": "{{ false }}" }]);
            // Someone coming back in the meantime starts the automation again,
            // which ends the wait.
            let mut leave = vec![switch("turn_off", "on", "off")];
            if set.off_after > 0 {
                leave.insert(0, json!({ "delay": { "minutes": set.off_after } }));
            }
            // Someone is already there when the sun sets: the same as coming in.
            let at_sunset = !set.not_at_sunset.contains(&room);
            let on_at = if at_sunset { json!(["enter", "sunset"]) } else { json!("enter") };
            let mut turn_on_if = vec![json!({ "condition": "trigger", "id": on_at }), night.clone()];
            let tvs = if set.tv_welcome.contains(&room) { screens(home, room) } else { vec![] };
            if !tvs.is_empty() {
                // Someone is watching: `welcome` greets whoever comes in instead.
                let mut tvs: Vec<String> = tvs.iter().map(|e| format!("states('{}')", e.id)).collect();
                tvs.sort_unstable();
                turn_on_if.push(json!({ "condition": "template", "value_template": format!(
                    "{{{{ [{}] | reject('in', ['{}']) | list | length == 0 }}}}", tvs.join(", "), NOT_ON.join("', '")
                ) }));
            }
            let mut choose = vec![
                json!({ "conditions": turn_on_if, "sequence": enter }),
                json!({
                    "conditions": [{ "condition": "trigger", "id": "leave" }, left, { "condition": "or", "conditions": [night, ours] }],
                    "sequence": leave,
                }),
            ];
            if set.off_after > 0 {
                // Back during the wait, after sunrise: nothing to turn on, but
                // the lights are still ours to turn off next time.
                choose.push(json!({ "conditions": [{ "condition": "trigger", "id": "enter" }, ours], "sequence": [{ "wait_template": "{{ false }}" }] }));
            }
            let actions = if lights.is_empty() { json!([]) } else { json!([{ "choose": choose }]) };
            let someone = occupied(presence_entity, home, name, "> 0");
            // A template trigger fires when it turns true: for the first
            // person in and the last one out, whoever they are.
            let mut triggers = vec![
                json!({ "trigger": "template", "id": "enter", "value_template": someone }),
                json!({ "trigger": "template", "id": "leave", "value_template": occupied(presence_entity, home, name, "== 0") }),
            ];
            let mut conditions = vec![];
            if at_sunset {
                // `from`, so that Home Assistant starting at night isn't a sunset.
                triggers.push(json!({
                    "trigger": "state", "id": "sunset", "entity_id": "sun.sun", "from": "above_horizon", "to": "below_horizon",
                }));
                // Checked before the run starts: in an empty room, sunset must
                // not end a wait to turn the lights off.
                conditions.push(json!({ "condition": "or", "conditions": [
                    { "condition": "trigger", "id": ["enter", "leave"] },
                    { "condition": "template", "value_template": someone },
                ] }));
            }
            Some(json!({
                "id": rule_id(rule, room),
                "alias": format!("{name}: lights follow people"),
                "description": "Made by Home Arbitrator. Turn it on or off in the app, under Automations.",
                "mode": "restart",
                // Also turns it back on if it was switched off in Home Assistant.
                "initial_state": true,
                "triggers": triggers,
                "conditions": conditions,
                "actions": actions,
            }))
        }
        _ => None,
    }
}

/// Every rule in every room, for `GET /v1/automations`. `live` is what Home
/// Assistant has now, `None` when it couldn't be asked.
pub(super) fn list(home: &Home, set: &Settings, saved: &[String], live: Option<&HashMap<String, &HaAutoState>>) -> Vec<RoomRule> {
    let mut out = Vec::new();
    for rule in RULES {
        for r in &home.rooms {
            let id = rule_id(rule, r.id);
            // Removed or switched off in Home Assistant counts as off.
            let runs = live.is_none_or(|l| l.get(&id).is_some_and(|s| s.enabled));
            out.push(RoomRule {
                rule: rule.to_string(),
                room_id: r.id,
                enabled: runs && saved.contains(&id),
                controls: lights_in(home, &set.choices, r.id).iter().map(|e| entity_label(home, &e.id)).collect(),
                lights: candidates(home, &set.choices, r.id)
                    .into_iter()
                    .map(|(d, e, included)| RuleLight { device_id: d.id, name: entity_label(home, &e.id), included })
                    .collect(),
                at_sunset: Some(!set.not_at_sunset.contains(&r.id)),
                tv_welcome: (!screens(home, r.id).is_empty()).then(|| set.tv_welcome.contains(&r.id)),
            });
        }
    }
    out
}

pub(super) fn saved_ids(c: &rusqlite::Connection) -> rusqlite::Result<Vec<String>> {
    Ok(house::list_rules(c, KIND)?.into_iter().map(|(id, _)| id).collect())
}

/// Send one request to Home Assistant; an answer in `ok` is a success.
async fn send(app: &Arc<App>, method: &'static str, id: &str, body: Option<Value>, ok: fn(u16) -> bool) -> Result<u16, &'static str> {
    let (a, path) = (app.clone(), format!("/api/config/automation/config/{id}"));
    match tokio::task::spawn_blocking(move || voice::ha(&a.voice, method, &path, body.as_ref())).await {
        Ok(Ok((status, _))) if ok(status) => Ok(status),
        Ok(Ok((status, body))) => {
            tracing::warn!(%id, method, status, body = %body.chars().take(240).collect::<String>(), "Home Assistant refused a room rule");
            Err(codes::SOURCE_ERROR)
        }
        Ok(Err(e)) => {
            tracing::warn!(%id, method, "Home Assistant unreachable for a room rule: {e:#}");
            Err(codes::SOURCE_UNREACHABLE)
        }
        Err(e) => {
            tracing::error!("{e}");
            Err(codes::INTERNAL)
        }
    }
}

fn accepted(status: u16) -> bool {
    (200..300).contains(&status)
}

fn accepted_or_gone(status: u16) -> bool {
    accepted(status) || status == 404
}

/// `PUT /v1/rooms/{id}/rules/{rule} {"enabled": true}`. `204`, or `422
/// no_lights` when the room has nothing for the rule to control.
pub async fn put(
    State(app): State<Arc<App>>,
    Path((room, rule)): Path<(i64, String)>,
    body: Result<Json<RoomRulePatch>, JsonRejection>,
) -> Response {
    let Json(patch) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if !RULES.contains(&rule.as_str()) {
        return error(StatusCode::NOT_FOUND, codes::NOT_FOUND);
    }
    if app.voice.config().ha.is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, codes::AUTOMATIONS_OFF);
    }
    let _guard = CHANGING.lock().await;
    let id = rule_id(&rule, room);
    if !patch.enabled {
        if let Err(code) = send(&app, "DELETE", &id, None, accepted_or_gone).await {
            return error(StatusCode::BAD_GATEWAY, code);
        }
        tracing::info!(%id, "room rule off");
        return match app.db(move |c| house::delete_rule(c, &id)).await {
            Ok(_) => StatusCode::NO_CONTENT.into_response(),
            Err(e) => internal(e),
        };
    }
    let (home, set) = match app.db(|c| load(c)).await {
        Ok(h) => h,
        Err(e) => return internal(e),
    };
    if !home.rooms.iter().any(|r| r.id == room) {
        return error(StatusCode::NOT_FOUND, codes::NOT_FOUND);
    }
    if lights_in(&home, &set.choices, room).is_empty() {
        return error(StatusCode::UNPROCESSABLE_ENTITY, codes::NO_LIGHTS);
    }
    let Some(config) = compile(&rule, room, &home, &set, app.presence.tracker.entity_id()) else {
        return error(StatusCode::NOT_FOUND, codes::NOT_FOUND);
    };
    if let Err(code) = send(&app, "POST", &id, Some(config.clone()), accepted).await {
        return error(StatusCode::BAD_GATEWAY, code);
    }
    tracing::info!(%id, "room rule on");
    match app.db(move |c| house::set_rule(c, &id, KIND, &config, arbitrator_core::now())).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal(e),
    }
}

/// `PUT /v1/rules/{rule} {"off_after_min": 5}`: a rule's settings, for every
/// room. Answers `204` once saved; the rooms where it is on follow right after.
pub async fn put_options(State(app): State<Arc<App>>, Path(rule): Path<String>, body: Result<Json<RuleOptions>, JsonRejection>) -> Response {
    let Json(options) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if !RULES.contains(&rule.as_str()) {
        return error(StatusCode::NOT_FOUND, codes::NOT_FOUND);
    }
    if options.off_after_min > MAX_OFF_AFTER {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    let saved = json!(options);
    if let Err(e) = app.db(move |c| house::set_rule(c, &options_name(&rule), OPTIONS_KIND, &saved, arbitrator_core::now())).await {
        return internal(e);
    }
    tracing::info!(minutes = options.off_after_min, "room rules: wait before the lights go off");
    resync_soon(&app);
    StatusCode::NO_CONTENT.into_response()
}

/// Room `from` was merged into `into`: its rules carry on there.
pub async fn room_merged(app: &Arc<App>, from: i64, into: i64) {
    {
        let _guard = CHANGING.lock().await;
        for rule in RULES {
            let old = rule_id(rule, from);
            let known = old.clone();
            match app.db(move |c| house::get_rule(c, &known)).await {
                Ok(Some(_)) => {}
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!("could not read the rules of a merged room: {e:#}");
                    continue;
                }
            }
            let (home, set) = match app.db(|c| load(c)).await {
                Ok(h) => h,
                Err(e) => {
                    tracing::warn!("could not move a room rule: {e:#}");
                    continue;
                }
            };
            let Some(config) = compile(rule, into, &home, &set, app.presence.tracker.entity_id()) else { continue };
            let new = rule_id(rule, into);
            // The old one stays saved if this fails; `resync` then removes it.
            if send(app, "POST", &new, Some(config.clone()), accepted).await.is_ok() {
                let now = arbitrator_core::now();
                if let Err(e) = app.db(move |c| house::set_rule(c, &new, KIND, &config, now)).await {
                    tracing::warn!("could not save a room rule: {e:#}");
                }
            }
        }
    }
    resync(app).await;
}

/// Bring the rules that are on in line with their rooms: send the ones whose
/// automation came out different, and remove those whose room is gone. Does nothing, without asking Home Assistant, when nothing changed.
pub async fn resync(app: &Arc<App>) {
    if app.voice.config().ha.is_none() {
        return;
    }
    let _guard = CHANGING.lock().await;
    let ((home, set), saved) = match app.db(|c| Ok((load(c)?, house::list_rules(c, KIND)?))).await {
        Ok(x) => x,
        Err(e) => {
            tracing::warn!("could not check the room rules: {e:#}");
            return;
        }
    };
    for (id, old) in saved {
        let config = parse_id(&id).and_then(|(rule, room)| compile(rule, room, &home, &set, app.presence.tracker.entity_id()));
        let Some(config) = config else {
            if send(app, "DELETE", &id, None, accepted_or_gone).await.is_ok() {
                tracing::info!(%id, "room rule removed: its room is gone");
                if let Err(e) = app.db(move |c| house::delete_rule(c, &id)).await {
                    tracing::warn!("could not remove a room rule: {e:#}");
                }
            }
            continue;
        };
        if config == old {
            continue;
        }
        // Not one that was deleted in Home Assistant: a POST would bring it back.
        match send(app, "GET", &id, None, accepted_or_gone).await {
            Ok(404) | Err(_) => continue,
            Ok(_) => {}
        }
        if send(app, "POST", &id, Some(config.clone()), accepted).await.is_ok() {
            tracing::info!(%id, "room rule follows its room");
            let now = arbitrator_core::now();
            if let Err(e) = app.db(move |c| house::set_rule(c, &id, KIND, &config, now)).await {
                tracing::warn!("could not save a room rule: {e:#}");
            }
        }
    }
}

/// [`resync`] in the background, so an edit doesn't wait for Home Assistant.
pub fn resync_soon(app: &Arc<App>) {
    let app = app.clone();
    tokio::spawn(async move { resync(&app).await });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_and_never_clash_with_named_automations() {
        let id = rule_id(room_rules::LIGHTS_FOLLOW, 12);
        assert_eq!(parse_id(&id), Some((room_rules::LIGHTS_FOLLOW, 12)));
        assert_eq!(parse_id("arbitrator_room_rule__gone_1"), None);
        assert!(super::super::is_valid_managed_id(&id));
        assert!(!is_room_rule(&super::super::slug_for("Room rule: lights follow 12", &[])));
        assert!(!is_room_rule(&super::super::slug_for("Room rule__lights follow 12", &[])));
    }
}
