//! Settings come from the environment (a systemd `EnvironmentFile` on the Pi).
//! Secrets such as the Home Assistant token live only there.

use std::net::SocketAddr;

use arbitrator_core::sync::DEFAULT_EVENT_DAYS;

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
        });
        Ok(Config {
            db_path: var("ARB_DB").unwrap_or_else(|| "arbitrator.db".into()),
            listen: listen.parse().map_err(|e| anyhow::anyhow!("ARB_LISTEN={listen}: {e}"))?,
            event_days: var("ARB_EVENT_DAYS").and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_EVENT_DAYS),
            sync_on_start: var("ARB_SYNC_ON_START").is_none_or(|v| v != "0"),
            home_assistant,
        })
    }
}
