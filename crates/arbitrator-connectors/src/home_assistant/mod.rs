//! Home Assistant, over its websocket API.
//!
//! Discovery opens one websocket, authenticates with a long-lived access
//! token, asks for states plus the area, floor, device and entity registries,
//! and closes. Nothing stays connected between refreshes, so with on-demand
//! sync there is no traffic at all until someone asks.
//!
//! Push (`subscribe_events` for `state_changed`) is not wired up yet; see
//! [`Connector::subscribe`]. The websocket session here is the piece it would
//! reuse.

mod map;
mod ws;

use std::time::Duration;

use arbitrator_core::{Action, Discovery, Outcome};
use async_trait::async_trait;
use serde_json::json;

use crate::{Connector, ConnectorError};
pub use map::{actions_for, build_discovery, service_for, tidy_name, DEFAULT_DOMAINS};

const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct Config {
    /// Instance ID, e.g. `ha_main`.
    pub id: String,
    /// Base URL, e.g. `http://10.43.1.77`. `https` is accepted too.
    pub url: String,
    /// Long-lived access token. Comes from the environment, never from a file
    /// in the repo.
    pub token: String,
    /// Entity domains to bring in. Others are ignored.
    pub domains: Vec<String>,
}

pub struct HomeAssistant {
    cfg: Config,
}

impl HomeAssistant {
    pub fn new(cfg: Config) -> Self {
        Self { cfg }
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
        Ok(build_discovery(&states, &areas, floors.as_ref(), &devices, &entities, &self.cfg.domains))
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ha(url: &str) -> HomeAssistant {
        HomeAssistant::new(Config { id: "ha_main".into(), url: url.into(), token: "t".into(), domains: vec![] })
    }

    #[test]
    fn websocket_url_follows_the_base_url() {
        assert_eq!(ha("http://10.43.1.77").ws_url(), "ws://10.43.1.77/api/websocket");
        assert_eq!(ha("http://10.43.1.77:8123/").ws_url(), "ws://10.43.1.77:8123/api/websocket");
        assert_eq!(ha("https://ha.example").ws_url(), "wss://ha.example/api/websocket");
        assert_eq!(ha("10.43.1.77").ws_url(), "ws://10.43.1.77/api/websocket");
    }
}
