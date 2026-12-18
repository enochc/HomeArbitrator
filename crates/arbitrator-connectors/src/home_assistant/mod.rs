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
//! entities it already knows; new devices still need a refresh.

mod map;
mod ws;

use std::{collections::HashMap, time::Duration};

use arbitrator_core::{Action, Discovery, EntityState, LayoutChange, Outcome, SourceTraffic, StateChange, TrafficCounter};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::{Connector, ConnectorError, Push};
pub use map::{
    actions_for, build_discovery, entity_state, ignored_entities, service_for, tidy_name, wanted_domain,
    DEFAULT_DOMAINS, DEFAULT_IGNORE_PLATFORMS,
};

const TIMEOUT: Duration = Duration::from_secs(30);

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
    /// Write room and floor changes made in Arbitrator back to Home
    /// Assistant's area and floor registries.
    pub write_layout: bool,
}

pub struct HomeAssistant {
    cfg: Config,
    traffic: TrafficCounter,
    /// Entities of ignored integrations, from the last discovery. Push drops
    /// their events before anything else looks at them.
    ignored: std::sync::Mutex<std::collections::HashSet<String>>,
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
        Self { cfg, traffic, ignored: Default::default() }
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

    async fn execute_inner(&self, action: &Action) -> Result<Outcome, ConnectorError> {
        let (domain, service, data) = service_for(action).ok_or(ConnectorError::Unsupported)?;
        let mut s = ws::Session::connect(&self.ws_url(), &self.cfg.token).await?;
        let res = s
            .request(json!({
                "type": "call_service",
                "domain": domain,
                "service": service,
                "service_data": data,
                "target": { "entity_id": action.external_id },
            }))
            .await;
        s.close().await;
        res.map(|_| Outcome { ok: true })
    }

    async fn change_layout_inner(&self, change: &LayoutChange) -> Result<Option<String>, ConnectorError> {
        let msg = layout_command(change);
        let mut s = ws::Session::connect(&self.ws_url(), &self.cfg.token).await?;
        let res = s.request(msg).await;
        s.close().await;
        let res = res?;
        Ok(match change {
            // `{"floor_id": "basement", "name": ..., "level": ...}`
            LayoutChange::CreateFloor { .. } => res.get("floor_id").and_then(Value::as_str).map(str::to_string),
            _ => None,
        })
    }

    async fn subscribe_inner(&self, tx: mpsc::Sender<Push>) -> Result<(), ConnectorError> {
        let mut s = tokio::time::timeout(TIMEOUT, ws::Session::connect(&self.ws_url(), &self.cfg.token))
            .await
            .map_err(|_| ConnectorError::Unreachable("timed out".into()))??;
        s.request(json!({ "type": "subscribe_events", "event_type": "state_changed" })).await?;
        if tx.send(Push::Subscribed(self.cfg.id.clone())).await.is_err() {
            return Ok(());
        }
        // Last state sent per entity. Home Assistant reports attribute
        // changes Arbitrator drops (media positions, pictures); those stop here.
        let mut last: HashMap<String, EntityState> = HashMap::new();
        loop {
            let (event, bytes) = s.next_event().await?;
            let entity = event.pointer("/event/data/entity_id").and_then(Value::as_str);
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
                s.close().await;
                return Ok(());
            }
        }
    }
}

/// The registry command for one layout change.
pub fn layout_command(change: &LayoutChange) -> Value {
    match change {
        LayoutChange::AreaFloor { area, floor } => {
            json!({ "type": "config/area_registry/update", "area_id": area, "floor_id": floor })
        }
        LayoutChange::RenameArea { area, name } => {
            json!({ "type": "config/area_registry/update", "area_id": area, "name": name })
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
    }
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
        tokio::time::timeout(TIMEOUT, self.execute_inner(action))
            .await
            .map_err(|_| ConnectorError::Unreachable("timed out".into()))?
    }

    fn supports_push(&self) -> bool {
        self.cfg.push
    }

    async fn change_layout(&self, change: &LayoutChange) -> Result<Option<String>, ConnectorError> {
        if !self.cfg.write_layout {
            return Err(ConnectorError::Unsupported);
        }
        tokio::time::timeout(TIMEOUT, self.change_layout_inner(change))
            .await
            .map_err(|_| ConnectorError::Unreachable("timed out".into()))?
    }

    async fn subscribe(&self, tx: mpsc::Sender<Push>) -> Result<(), ConnectorError> {
        self.subscribe_inner(tx).await
    }

    fn traffic(&self) -> Option<SourceTraffic> {
        self.cfg.push.then(|| self.traffic.snapshot())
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
