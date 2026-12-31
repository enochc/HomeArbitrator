//! Home Assistant, over its websocket API.
//!
//! Discovery opens one websocket, authenticates with a long-lived access
//! token, asks for states plus the area, floor, device and entity registries,
//! and closes. Nothing stays connected between refreshes, so with on-demand
//! sync there is no traffic at all until someone asks.
//!
//! Push keeps one more websocket open with `subscribe_events` for
//! `state_changed`. Home Assistant sends every entity's changes, so the
//! connector drops other domains and changes to attributes Arbitrator does
//! not keep before anything reaches the server. The server writes only
//! entities it already knows; new devices still need a refresh. If nothing
//! arrives for [`QUIET`], one ping checks that Home Assistant is still there;
//! no answer ends the subscription, and the server reconnects.
//!
//! Actions go out on that open connection too (see [`link`]). Without it, or
//! with push off, an action opens a connection of its own.

mod link;
mod map;
mod own_phone;
mod people;
mod ws;

use std::{collections::HashMap, time::Duration};

use arbitrator_core::{
    Action, Discovery, EntityState, HomePlace, LayoutChange, MovedEntity, Outcome, OwnPhone, PhoneMove, SourcePeople, SourceTraffic, StateChange,
    TrafficCounter,
};
use async_trait::async_trait;
use futures_util::future::join_all;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::{Assistant, Connector, ConnectorError, Household, LayoutSync, Push, PushSource, Understood};
pub use map::{
    actions_for, build_discovery, entity_state, ignored_entities, repeatable, service_for, text_step, tidy_name, wanted_domain,
    DEFAULT_DOMAINS, DEFAULT_IGNORE_PLATFORMS,
};

const TIMEOUT: Duration = Duration::from_secs(30);
/// How long the push connection may be silent before it is checked with a ping.
const QUIET: Duration = Duration::from_secs(300);

/// What Assist can be asked that changes nothing. Any other intent acts.
const ANSWERS: [&str; 6] = [
    "HassGetState",
    "HassClimateGetTemperature",
    "HassGetWeather",
    "HassGetCurrentTime",
    "HassGetCurrentDate",
    "HassTimerStatus",
];

/// A Home Assistant service call without its target: domain, service, data.
type Service = (String, &'static str, Value);

#[derive(Debug, Clone)]
pub struct Config {
    /// Instance ID, e.g. `ha_main`.
    pub id: String,
    /// Base URL, e.g. `http://homeassistant.local`. `https` is accepted too.
    pub url: String,
    /// Long-lived access token. Comes from the environment, never from a file
    /// in the repo.
    pub token: String,
    /// Entity domains to bring in. Others are ignored.
    pub domains: Vec<String>,
    /// Keep a `state_changed` subscription open.
    pub push: bool,
    /// Integrations (registry `platform`) whose entities are left out, in
    /// discovery and in push. Empty means [`DEFAULT_IGNORE_PLATFORMS`].
    pub ignore_platforms: Vec<String>,
    /// Write room, floor and device-room changes made in Arbitrator back to
    /// Home Assistant's area, floor, device and entity registries.
    pub write_layout: bool,
}

pub struct HomeAssistant {
    cfg: Config,
    traffic: TrafficCounter,
    /// To the push connection, for actions.
    line: link::Line,
    /// Entities of ignored integrations, from the last discovery. Push drops
    /// their events before anything else looks at them.
    ignored: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Silence on the push connection before a ping, and how long the ping
    /// may go unanswered.
    quiet: Duration,
    answer: Duration,
}

/// The entity and its kept state from one `state_changed` event, or `None`
/// for other events, unwanted domains and removed entities.
pub fn pushed_state(event: &Value, domains: &[String]) -> Option<(String, EntityState)> {
    let data = event.pointer("/event/data")?;
    if event.pointer("/event/event_type").and_then(Value::as_str) != Some("state_changed") {
        return None;
    }
    let id = data.get("entity_id")?.as_str()?;
    if !wanted_domain(id, domains) {
        return None;
    }
    let state = entity_state(data.get("new_state").filter(|s| !s.is_null())?)?;
    Some((id.to_string(), state))
}

impl HomeAssistant {
    pub fn new(cfg: Config) -> Self {
        let traffic = TrafficCounter::new(&cfg.id);
        let mut cfg = cfg;
        if cfg.ignore_platforms.is_empty() {
            cfg.ignore_platforms = DEFAULT_IGNORE_PLATFORMS.iter().map(|s| s.to_string()).collect();
        }
        Self { cfg, traffic, line: Default::default(), ignored: Default::default(), quiet: QUIET, answer: TIMEOUT }
    }

    /// Check a silent push connection after `quiet`, and give the ping
    /// `answer` to be answered. For tests; the defaults suit a real home.
    pub fn with_quiet_check(mut self, quiet: Duration, answer: Duration) -> Self {
        self.quiet = quiet;
        self.answer = answer;
        self
    }

    /// `f` on a connection of its own.
    async fn session<T>(&self, f: impl AsyncFnOnce(&mut ws::Session) -> Result<T, ConnectorError>) -> Result<T, ConnectorError> {
        ws::within(TIMEOUT, async {
            let mut s = ws::Session::connect(&self.ws_url(), &self.cfg.token).await?;
            let res = f(&mut s).await;
            s.close().await;
            res
        })
        .await
    }

    fn http(&self) -> own_phone::Http {
        own_phone::Http { base: self.cfg.url.clone(), token: self.cfg.token.clone() }
    }

    fn ws_url(&self) -> String {
        let base = self.cfg.url.trim_end_matches('/');
        let base = if let Some(rest) = base.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = base.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            format!("ws://{base}")
        };
        format!("{base}/api/websocket")
    }

    async fn discover_inner(&self) -> Result<Discovery, ConnectorError> {
        let mut s = ws::Session::connect(&self.ws_url(), &self.cfg.token).await?;
        let states = s.request(json!({ "type": "get_states" })).await?;
        let areas = s.request(json!({ "type": "config/area_registry/list" })).await?;
        // Floors arrived in Home Assistant 2024.4; older versions just lack them.
        let floors = s.request(json!({ "type": "config/floor_registry/list" })).await.ok();
        let devices = s.request(json!({ "type": "config/device_registry/list" })).await?;
        let entities = s.request(json!({ "type": "config/entity_registry/list" })).await?;
        s.close().await;
        *self.ignored.lock().unwrap_or_else(|p| p.into_inner()) =
            ignored_entities(&entities, &self.cfg.ignore_platforms);
        Ok(build_discovery(
            &states,
            &areas,
            floors.as_ref(),
            &devices,
            &entities,
            &self.cfg.domains,
            &self.cfg.ignore_platforms,
        ))
    }

    /// Run one service on every entity in `entities`, as one message.
    async fn call_service(&self, call: &Service, entities: &[&str], repeatable: bool) -> Result<Outcome, ConnectorError> {
        let (domain, service, data) = call;
        let target = if let [one] = entities { json!(one) } else { json!(entities) };
        let msg = json!({
            "type": "call_service",
            "domain": domain,
            "service": service,
            "service_data": data,
            "target": { "entity_id": target },
        });
        ws::within(TIMEOUT, self.command(msg, repeatable)).await.map(|_| Outcome { ok: true })
    }

    /// Send a command over the open connection, or over one of its own when
    /// there is none.
    async fn command(&self, msg: Value, repeatable: bool) -> Result<Value, ConnectorError> {
        match self.line.call(msg.clone()).await {
            Ok(answer) => return answer,
            // It may have run already, and running it twice is not the same.
            Err(link::Lost::Unanswered) if !repeatable => {
                return Err(ConnectorError::Unreachable("connection lost before the answer".into()))
            }
            Err(_) => {}
        }
        let mut s = ws::Session::connect(&self.ws_url(), &self.cfg.token).await?;
        let res = s.request(msg).await;
        s.close().await;
        res
    }

    async fn apply_layout_inner(&self, change: &LayoutChange) -> Result<Option<String>, ConnectorError> {
        let mut s = ws::Session::connect(&self.ws_url(), &self.cfg.token).await?;
        let res = match change {
            LayoutChange::MergeRooms { from, into, names } => merge_area(&mut s, from, into, names).await,
            LayoutChange::MoveDevice { entities, room } => move_device(&mut s, entities, room.as_deref()).await,
            _ => match layout_command(change) {
                Some(msg) => s.request(msg).await,
                None => Err(ConnectorError::Unsupported),
            },
        };
        s.close().await;
        let res = res?;
        Ok(match change {
            // `{"area_id": "loft", "name": ..., ...}`
            LayoutChange::CreateRoom { .. } => res.get("area_id").and_then(Value::as_str).map(str::to_string),
            // `{"floor_id": "basement", "name": ..., "level": ...}`
            LayoutChange::CreateFloor { .. } => res.get("floor_id").and_then(Value::as_str).map(str::to_string),
            _ => None,
        })
    }

    async fn subscribe_inner(&self, tx: mpsc::Sender<Push>) -> Result<(), ConnectorError> {
        let s = ws::within(TIMEOUT, async {
            let mut s = ws::Session::connect(&self.ws_url(), &self.cfg.token).await?;
            s.request(json!({ "type": "subscribe_events", "event_type": "state_changed" })).await?;
            Ok(s)
        })
        .await?;
        let mut link = link::Link::new(s, &self.line, self.quiet, self.answer);
        if tx.send(Push::Subscribed(self.cfg.id.clone())).await.is_err() {
            return Ok(());
        }
        // Last state sent per entity. Home Assistant reports attribute
        // changes Arbitrator drops (media positions, pictures); those stop here.
        let mut last: HashMap<String, EntityState> = HashMap::new();
        // The same for people, whose location changes all the time.
        let mut home: HashMap<String, Option<bool>> = HashMap::new();
        loop {
            let (event, bytes) = link.next_event().await?;
            let entity = event.pointer("/event/data/entity_id").and_then(Value::as_str);
            if let Some(p) = people::pushed_person(&event) {
                let news = home.insert(p.external_id.clone(), p.home) != Some(p.home);
                self.traffic.record(entity, bytes, news);
                if news && tx.send(Push::Person(p)).await.is_err() {
                    link.close().await;
                    return Ok(());
                }
                continue;
            }
            let ignored =
                entity.is_some_and(|id| self.ignored.lock().unwrap_or_else(|p| p.into_inner()).contains(id));
            let Some((id, state)) = pushed_state(&event, &self.cfg.domains).filter(|_| !ignored) else {
                self.traffic.record(entity, bytes, false);
                continue;
            };
            if last.get(&id) == Some(&state) {
                self.traffic.record(entity, bytes, false);
                continue;
            }
            self.traffic.record(entity, bytes, true);
            last.insert(id.clone(), state.clone());
            let change = StateChange { source: self.cfg.id.clone(), external_id: id, state };
            if tx.send(Push::Change(change)).await.is_err() {
                // The server stopped listening: shutting down.
                link.close().await;
                return Ok(());
            }
        }
    }
}

/// Puts one Arbitrator device in `room` (or none) using the current entity
/// registry. See [`move_device_commands`].
async fn move_device(
    s: &mut ws::Session,
    entities: &[MovedEntity],
    room: Option<&str>,
) -> Result<Value, ConnectorError> {
    let registry = s.request(json!({ "type": "config/entity_registry/list" })).await?;
    let mut last = Value::Null;
    for msg in move_device_commands(entities, room, &registry) {
        last = s.request(msg).await?;
    }
    Ok(last)
}

/// The registry commands that put one Arbitrator device in area `room`.
///
/// Every Home Assistant device the entities belong to moves as a whole
/// (`device_registry/update`), so a fan and its built-in light always stay
/// together, and entities pinned to some other area are set back to follow
/// their device. An entity with no device gets its own area. Entities missing
/// from the registry (YAML ones without a unique id) can't hold an area and
/// are left out.
pub fn move_device_commands(entities: &[MovedEntity], room: Option<&str>, registry: &Value) -> Vec<Value> {
    let area_of = |id: &str| {
        registry
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| e.get("entity_id").and_then(Value::as_str) == Some(id))
            .map(|e| e.get("area_id").and_then(Value::as_str))
    };
    let mut out = Vec::new();
    let mut moved: Vec<&str> = Vec::new();
    for g in entities.iter().filter_map(|e| e.group.as_deref()) {
        if !moved.contains(&g) {
            moved.push(g);
            out.push(json!({ "type": "config/device_registry/update", "device_id": g, "area_id": room }));
        }
    }
    for e in entities {
        let Some(own) = area_of(&e.external_id) else { continue };
        let on_device = e.group.is_some();
        let want = if on_device { None } else { room };
        // Already following its device (or pinned to the new room), or
        // already in the room.
        if own == want || (on_device && own == room) {
            continue;
        }
        out.push(json!({ "type": "config/entity_registry/update", "entity_id": e.external_id, "area_id": want }));
    }
    out
}

/// Moves everything in area `from` to `into`, adds the old names to `into`'s
/// aliases, then deletes `from`. Stops at the first refusal, so the area is
/// only deleted once nothing is left in it.
async fn merge_area(s: &mut ws::Session, from: &str, into: &str, names: &[String]) -> Result<Value, ConnectorError> {
    let areas = s.request(json!({ "type": "config/area_registry/list" })).await?;
    let devices = s.request(json!({ "type": "config/device_registry/list" })).await?;
    let entities = s.request(json!({ "type": "config/entity_registry/list" })).await?;
    let mut last = Value::Null;
    for msg in merge_area_commands(from, into, names, &areas, &devices, &entities) {
        last = s.request(msg).await?;
    }
    Ok(last)
}

/// The registry commands that fold area `from` into `into`, given the area,
/// device and entity registries. Deleting `from` comes last. Entities that
/// follow their device's area have no `area_id` of their own, so only those
/// set to `from` directly need moving.
pub fn merge_area_commands(
    from: &str,
    into: &str,
    names: &[String],
    areas: &Value,
    devices: &Value,
    entities: &Value,
) -> Vec<Value> {
    let in_from = |v: &Value| v.get("area_id").and_then(Value::as_str) == Some(from);
    let mut out = Vec::new();
    for d in devices.as_array().into_iter().flatten().filter(|d| in_from(d)) {
        if let Some(id) = d.get("id").and_then(Value::as_str) {
            out.push(json!({ "type": "config/device_registry/update", "device_id": id, "area_id": into }));
        }
    }
    for e in entities.as_array().into_iter().flatten().filter(|e| in_from(e)) {
        if let Some(id) = e.get("entity_id").and_then(Value::as_str) {
            out.push(json!({ "type": "config/entity_registry/update", "entity_id": id, "area_id": into }));
        }
    }
    let target = areas.as_array().into_iter().flatten().find(|a| a.get("area_id").and_then(Value::as_str) == Some(into));
    if let Some(a) = target {
        let name = a.get("name").and_then(Value::as_str).unwrap_or_default();
        let mut aliases: Vec<String> =
            a.get("aliases").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        let before = aliases.len();
        for n in names {
            let n = n.trim();
            if !n.is_empty() && !n.eq_ignore_ascii_case(name) && !aliases.iter().any(|a| a.eq_ignore_ascii_case(n)) {
                aliases.push(n.to_string());
            }
        }
        if aliases.len() > before {
            out.push(json!({ "type": "config/area_registry/update", "area_id": into, "aliases": aliases }));
        }
    }
    out.push(json!({ "type": "config/area_registry/delete", "area_id": from }));
    out
}

/// The registry command for a layout change that takes just one (all but
/// [`LayoutChange::MergeRooms`] and [`LayoutChange::MoveDevice`]).
pub fn layout_command(change: &LayoutChange) -> Option<Value> {
    Some(match change {
        LayoutChange::CreateRoom { name } => {
            json!({ "type": "config/area_registry/create", "name": name })
        }
        LayoutChange::RoomFloor { room, floor } => {
            json!({ "type": "config/area_registry/update", "area_id": room, "floor_id": floor })
        }
        LayoutChange::RenameRoom { room, name } => {
            json!({ "type": "config/area_registry/update", "area_id": room, "name": name })
        }
        LayoutChange::CreateFloor { name, level } => {
            json!({ "type": "config/floor_registry/create", "name": name, "level": level })
        }
        LayoutChange::UpdateFloor { floor, name, level } => {
            let mut m = json!({ "type": "config/floor_registry/update", "floor_id": floor });
            if let Some(n) = name {
                m["name"] = json!(n);
            }
            if let Some(l) = level {
                m["level"] = json!(l);
            }
            m
        }
        LayoutChange::MergeRooms { .. } | LayoutChange::MoveDevice { .. } => return None,
    })
}

#[async_trait]
impl Connector for HomeAssistant {
    fn id(&self) -> &str {
        &self.cfg.id
    }

    fn kind(&self) -> &'static str {
        "home_assistant"
    }

    async fn discover(&self) -> Result<Discovery, ConnectorError> {
        tokio::time::timeout(TIMEOUT, self.discover_inner())
            .await
            .map_err(|_| ConnectorError::Unreachable("timed out".into()))?
    }

    async fn execute(&self, action: &Action) -> Result<Outcome, ConnectorError> {
        if let Some(step) = text_step(action) {
            let msg = json!({ "type": "execute_script", "sequence": [step] });
            let sent = ws::within(TIMEOUT, self.command(msg, repeatable(&action.action))).await;
            return sent.map(|_| Outcome { ok: true });
        }
        let service = service_for(action).ok_or(ConnectorError::Unsupported)?;
        self.call_service(&service, &[&action.external_id], repeatable(&action.action)).await
    }

    /// Actions that come down to the same service with the same data go out
    /// as one message for all their entities.
    async fn execute_all(&self, actions: &[Action]) -> Vec<Result<Outcome, ConnectorError>> {
        let mut groups: Vec<(Option<Service>, Vec<usize>)> = Vec::new();
        for (i, a) in actions.iter().enumerate() {
            let service = service_for(a);
            match groups.iter_mut().find(|(s, _)| s.is_some() && *s == service && repeatable(&a.action)) {
                Some((_, members)) => members.push(i),
                None => groups.push((service, vec![i])),
            }
        }
        let answers = join_all(groups.iter().map(|(service, members)| async move {
            let one_by_one = || join_all(members.iter().map(|&i| self.execute(&actions[i])));
            let (Some(service), true) = (service, members.len() > 1) else { return one_by_one().await };
            let entities: Vec<&str> = members.iter().map(|&i| actions[i].external_id.as_str()).collect();
            match self.call_service(service, &entities, true).await {
                // One device failing fails the whole message, though the
                // others may have acted. Asking each again finds the one.
                Err(ConnectorError::Source(e)) => {
                    tracing::debug!(entities = entities.len(), "a command for several entities failed, sending each: {e}");
                    one_by_one().await
                }
                res => vec![res; members.len()],
            }
        }))
        .await;
        let mut results: Vec<(usize, _)> =
            groups.iter().zip(answers).flat_map(|((_, members), res)| members.iter().copied().zip(res)).collect();
        results.sort_by_key(|(i, _)| *i);
        results.into_iter().map(|(_, res)| res).collect()
    }

    fn push(&self) -> Option<&dyn PushSource> {
        self.cfg.push.then_some(self as &dyn PushSource)
    }

    fn layout(&self) -> Option<&dyn LayoutSync> {
        self.cfg.write_layout.then_some(self as &dyn LayoutSync)
    }

    fn assistant(&self) -> Option<&dyn Assistant> {
        Some(self)
    }

    fn household(&self) -> Option<&dyn Household> {
        Some(self)
    }
}

/// Assist. When it doesn't know a sentence it picks the closest thing it does
/// know and does that ("fuzzy matching", on since 2025 with no setting to turn
/// it off): Home Assistant 2026.2 switches on the light called Office for "what
/// is the capital of France in the office". This command, which Home Assistant's
/// own developer tools use, says how a sentence was matched and runs nothing.
#[async_trait]
impl Assistant for HomeAssistant {
    async fn understands(&self, sentence: &str) -> Result<Understood, ConnectorError> {
        let msg = json!({
            "type": "conversation/agent/homeassistant/debug",
            "sentences": [sentence],
            "language": "en",
        });
        let res = ws::within(TIMEOUT, self.command(msg, true)).await?;
        let found = res.pointer("/results/0").ok_or_else(|| ConnectorError::Source("no result for the sentence".into()))?;
        Ok(understood(found))
    }
}

/// Reads one result of `conversation/agent/homeassistant/debug`: null, or
/// `{"match": true, "fuzzy_match": false, "source": "builtin", "intent": {"name": "HassGetState"}, ...}`.
fn understood(found: &Value) -> Understood {
    let is = |key: &str, want: bool| found.get(key).and_then(Value::as_bool) == Some(want);
    // A sentence that triggers an automation has no `fuzzy_match`.
    if found["source"] == "trigger" && is("match", true) {
        return Understood::Answers;
    }
    if !is("match", true) || !is("fuzzy_match", false) {
        return Understood::No;
    }
    let intent = found.pointer("/intent/name").and_then(Value::as_str).unwrap_or_default();
    if found["source"] == "custom" || ANSWERS.contains(&intent) {
        Understood::Answers
    } else {
        Understood::Acts
    }
}

#[async_trait]
impl PushSource for HomeAssistant {
    async fn subscribe(&self, tx: mpsc::Sender<Push>) -> Result<(), ConnectorError> {
        self.subscribe_inner(tx).await
    }

    fn traffic(&self) -> SourceTraffic {
        self.traffic.snapshot()
    }
}

#[async_trait]
impl LayoutSync for HomeAssistant {
    async fn apply_layout(&self, change: &LayoutChange) -> Result<Option<String>, ConnectorError> {
        tokio::time::timeout(TIMEOUT, self.apply_layout_inner(change))
            .await
            .map_err(|_| ConnectorError::Unreachable("timed out".into()))?
    }
}

#[async_trait]
impl Household for HomeAssistant {
    async fn people(&self) -> Result<SourcePeople, ConnectorError> {
        self.session(async |s| people::people(s).await).await
    }

    async fn link_phone(&self, person: Option<&str>, name: &str, phone: Option<&str>) -> Result<(), ConnectorError> {
        self.session(async |s| people::link_phone(s, person, name, phone).await).await
    }

    async fn home_place(&self) -> Result<HomePlace, ConnectorError> {
        self.session(async |s| own_phone::home_place(s).await).await
    }

    async fn add_phone(&self, phone: &OwnPhone, person: Option<&str>) -> Result<(), ConnectorError> {
        self.session(async |s| own_phone::add(s, &self.http(), phone, person).await).await
    }

    async fn phone_moved(&self, phone: &OwnPhone, to: PhoneMove) -> Result<bool, ConnectorError> {
        self.session(async |s| own_phone::report(s, phone, to).await).await
    }

    async fn remove_phone(&self, phone: &OwnPhone) -> Result<(), ConnectorError> {
        self.session(async |s| own_phone::remove(s, &self.http(), phone).await).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ha(url: &str) -> HomeAssistant {
        HomeAssistant::new(Config { id: "ha_main".into(), url: url.into(), token: "t".into(), domains: vec![], push: true, ignore_platforms: vec![], write_layout: true })
    }

    #[test]
    fn pushed_states_keep_wanted_domains_and_attributes() {
        let ev = |id: &str, new_state: Value| {
            json!({ "type": "event", "event": { "event_type": "state_changed",
                "data": { "entity_id": id, "new_state": new_state } } })
        };
        let lamp = ev(
            "light.lamp_a",
            json!({ "entity_id": "light.lamp_a", "state": "on", "last_changed": "t1",
                    "attributes": { "brightness": 200, "friendly_name": "Lamp A" } }),
        );
        let (id, st) = pushed_state(&lamp, &[]).unwrap();
        assert_eq!(id, "light.lamp_a");
        assert_eq!(st.value, "on");
        assert_eq!(st.attributes.len(), 1);
        assert_eq!(st.changed.as_deref(), Some("t1"));
        assert!(pushed_state(&ev("update.core", json!({ "state": "off" })), &[]).is_none());
        assert_eq!(pushed_state(&ev("sun.sun", json!({ "state": "below_horizon" })), &[]).unwrap().0, "sun.sun");
        assert!(pushed_state(&ev("light.gone", Value::Null), &[]).is_none());
        assert!(pushed_state(&json!({ "type": "event", "event": { "event_type": "call_service", "data": {} } }), &[])
            .is_none());
    }

    #[test]
    fn websocket_url_follows_the_base_url() {
        assert_eq!(ha("http://192.0.2.10").ws_url(), "ws://192.0.2.10/api/websocket");
        assert_eq!(ha("http://192.0.2.10:1234/").ws_url(), "ws://192.0.2.10:1234/api/websocket");
        assert_eq!(ha("https://ha.example").ws_url(), "wss://ha.example/api/websocket");
        assert_eq!(ha("192.0.2.10").ws_url(), "ws://192.0.2.10/api/websocket");
    }
}
