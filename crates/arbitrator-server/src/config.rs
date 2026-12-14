//! Settings come from the environment (a systemd `EnvironmentFile` on the Pi).
//! Secrets such as the Home Assistant token live only there.

use std::net::SocketAddr;

use arbitrator_core::sync::DEFAULT_EVENT_DAYS;

use crate::voice::{HaRest, VoiceConfig};

#[derive(Debug, Clone)]
pub struct Config {
    /// `ARB_DB`, default `arbitrator.db` in the working directory.
    pub db_path: String,
    /// `ARB_LISTEN`, default `127.0.0.1:8095`. MeatHandler fronts it with TLS.
    pub listen: SocketAddr,
    /// `ARB_EVENT_DAYS`, default 30.
    pub event_days: i64,
    /// `ARB_SYNC_ON_START`, default on. `0` turns it off.
    pub sync_on_start: bool,
    pub home_assistant: Option<HaSettings>,
    pub voice: VoiceConfig,
}

#[derive(Debug, Clone)]
pub struct HaSettings {
    /// `ARB_HA_ID`, default `ha_main`.
    pub id: String,
    /// `ARB_HA_URL`, default `http://10.43.1.77`.
    pub url: String,
    /// `ARB_HA_TOKEN`, a Home Assistant long-lived access token. Without it
    /// the Home Assistant connector is off.
    pub token: String,
    /// `ARB_HA_DOMAINS`, comma separated. Empty means the default set.
    pub domains: Vec<String>,
    /// `ARB_HA_PUSH`, default on: keep a subscription to Home Assistant's
    /// state changes open. `0` turns it off (state then only updates on refresh).
    pub push: bool,
    /// `ARB_HA_IGNORE`, comma separated Home Assistant integrations whose
    /// entities are left out. Empty means `proximity`.
    pub ignore_platforms: Vec<String>,
}

fn var(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let listen = var("ARB_LISTEN").unwrap_or_else(|| "127.0.0.1:8095".into());
        let home_assistant = var("ARB_HA_TOKEN").map(|token| HaSettings {
            id: var("ARB_HA_ID").unwrap_or_else(|| "ha_main".into()),
            url: var("ARB_HA_URL").unwrap_or_else(|| "http://10.43.1.77".into()),
            token,
            domains: var("ARB_HA_DOMAINS")
                .map(|d| d.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
                .unwrap_or_default(),
            push: var("ARB_HA_PUSH").is_none_or(|v| v != "0"),
            ignore_platforms: var("ARB_HA_IGNORE")
                .map(|d| d.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
                .unwrap_or_default(),
        });
        // Voice:
        // ARB_LLM_URL, default http://10.43.1.211:8080 (the EVK); `off` turns the model off.
        // ARB_LLM_WARM, default on: keep the model's prompt cache warm. `0` turns it off.
        // ARB_HA_ASSIST, default on: try Home Assistant's Assist before the model.
        // ARB_WEATHER_ENTITY: the weather entity, when the first one found is wrong.
        let voice = VoiceConfig {
            llm_url: match var("ARB_LLM_URL") {
                Some(u) if u == "off" => None,
                Some(u) => Some(u.trim_end_matches('/').to_string()),
                None => Some("http://10.43.1.211:8080".into()),
            },
            ha: home_assistant.as_ref().map(|h| HaRest { url: h.url.clone(), token: h.token.clone() }),
            assist: var("ARB_HA_ASSIST").is_none_or(|v| v != "0"),
            weather_entity: var("ARB_WEATHER_ENTITY"),
            keep_warm: var("ARB_LLM_WARM").is_none_or(|v| v != "0"),
        };
        Ok(Config {
            db_path: var("ARB_DB").unwrap_or_else(|| "arbitrator.db".into()),
            listen: listen.parse().map_err(|e| anyhow::anyhow!("ARB_LISTEN={listen}: {e}"))?,
            event_days: var("ARB_EVENT_DAYS").and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_EVENT_DAYS),
            sync_on_start: var("ARB_SYNC_ON_START").is_none_or(|v| v != "0"),
            home_assistant,
            voice,
        })
    }
}
