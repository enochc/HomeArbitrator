//! Settings come from the environment (a systemd `EnvironmentFile` on the Pi).
//! Secrets such as the Home Assistant token live only there, and so do the
//! home's addresses and ports: nothing here defaults to a real one.

use std::net::SocketAddr;

use arbitrator_core::sync::DEFAULT_EVENT_DAYS;

use crate::voice::{HaRest, VoiceConfig};

#[derive(Debug, Clone)]
pub struct Config {
    /// `ARB_DB`, default `arbitrator.db` in the working directory.
    pub db_path: String,
    /// `ARB_LISTEN`, e.g. `127.0.0.1:<port>`. MeatHandler fronts it with TLS.
    /// Required to serve; the CLI subcommands run without it.
    pub listen: Option<SocketAddr>,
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
    /// `ARB_HA_URL`, Home Assistant's base URL. Required for the connector.
    pub url: String,
    /// `ARB_HA_TOKEN`, a Home Assistant long-lived access token. Without it
    /// (or without `ARB_HA_URL`) the Home Assistant connector is off.
    pub token: String,
    /// `ARB_HA_DOMAINS`, comma separated. Empty means the default set.
    pub domains: Vec<String>,
    /// `ARB_HA_PUSH`, default on: keep a subscription to Home Assistant's
    /// state changes open. `0` turns it off (state then only updates on refresh).
    pub push: bool,
    /// `ARB_HA_IGNORE`, comma separated Home Assistant integrations whose
    /// entities are left out. Empty means `proximity`.
    pub ignore_platforms: Vec<String>,
    /// `ARB_HA_WRITE_LAYOUT`, default on: layout edits made in Arbitrator
    /// (room name, its floor, room merges, new floors, floor order, moving a
    /// device to another room) are written back to Home Assistant's area,
    /// floor, device and entity registries. `0` turns it off.
    pub write_layout: bool,
}

/// Fills in settings from the nearest `.env` (the current folder or a parent),
/// for local runs. The file is gitignored, so real addresses stay out of the
/// repo. Variables already in the environment win, and a missing file is fine:
/// on the Pi the settings come from systemd's `EnvironmentFile` instead.
/// Call before any other thread starts.
pub fn load_dotenv() -> Option<std::path::PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    let path = loop {
        let candidate = dir.join(".env");
        if candidate.is_file() {
            break candidate;
        }
        if !dir.pop() {
            return None;
        }
    };
    let text = std::fs::read_to_string(&path).ok()?;
    for (key, value) in parse_dotenv(&text) {
        if std::env::var_os(&key).is_none() {
            std::env::set_var(key, value);
        }
    }
    Some(path)
}

/// `KEY=value` lines; `#` comments, blank lines and an optional `export ` are
/// skipped, and one pair of surrounding quotes is removed.
fn parse_dotenv(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (key, value) = line.split_once('=')?;
            let key = key.trim();
            if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return None;
            }
            let value = value.trim();
            let value = ['"', '\'']
                .iter()
                .find_map(|q| value.strip_prefix(*q).and_then(|v| v.strip_suffix(*q)))
                .unwrap_or(value);
            Some((key.to_string(), value.to_string()))
        })
        .collect()
}

fn var(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let home_assistant = var("ARB_HA_TOKEN").zip(var("ARB_HA_URL")).map(|(token, url)| HaSettings {
            id: var("ARB_HA_ID").unwrap_or_else(|| "ha_main".into()),
            url,
            token,
            domains: var("ARB_HA_DOMAINS")
                .map(|d| d.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
                .unwrap_or_default(),
            push: var("ARB_HA_PUSH").is_none_or(|v| v != "0"),
            ignore_platforms: var("ARB_HA_IGNORE")
                .map(|d| d.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
                .unwrap_or_default(),
            write_layout: var("ARB_HA_WRITE_LAYOUT").is_none_or(|v| v != "0"),
        });
        // Voice:
        // ARB_LLM_URL: llama-server's base URL. Unset or `off` turns the model off.
        // ARB_LLM_WARM, default on: keep the model's prompt cache warm. `0` turns it off.
        // ARB_HA_ASSIST, default on: try Home Assistant's Assist before the model.
        // ARB_WEATHER_ENTITY: the weather entity, when the first one found is wrong.
        let voice = VoiceConfig {
            llm_url: match var("ARB_LLM_URL") {
                Some(u) if u == "off" => None,
                Some(u) => Some(u.trim_end_matches('/').to_string()),
                None => None,
            },
            ha: home_assistant.as_ref().map(|h| HaRest { url: h.url.clone(), token: h.token.clone() }),
            assist: var("ARB_HA_ASSIST").is_none_or(|v| v != "0"),
            weather_entity: var("ARB_WEATHER_ENTITY"),
            keep_warm: var("ARB_LLM_WARM").is_none_or(|v| v != "0"),
            // ARB_MEATHANDLER_URL + ARB_MEATHANDLER_TOKEN (MeatHandler's
            // MH_VOICE_TOKEN): where GET /v1/presence asks who is in which room.
            presence: var("ARB_MEATHANDLER_URL").zip(var("ARB_MEATHANDLER_TOKEN")).map(|(url, token)| {
                crate::presence::PresenceSource { url: url.trim_end_matches('/').to_string(), token }
            }),
            // ARB_ALEXA_SKILL_ID turns on POST /v1/alexa for that skill.
            // ARB_ALEXA_ROOMS: `deviceId=Room; deviceId=Room` for the Echos.
            // ARB_ALEXA_DEADLINE_MS, default 6500: then Alexa says "Working on it".
            alexa: var("ARB_ALEXA_SKILL_ID").map(|id| {
                crate::alexa::AlexaConfig::new(
                    id,
                    var("ARB_ALEXA_ROOMS").as_deref(),
                    var("ARB_ALEXA_DEADLINE_MS").and_then(|v| v.parse().ok()),
                )
            }),
        };
        Ok(Config {
            db_path: var("ARB_DB").unwrap_or_else(|| "arbitrator.db".into()),
            listen: var("ARB_LISTEN")
                .map(|l| l.parse().map_err(|e| anyhow::anyhow!("ARB_LISTEN={l}: {e}")))
                .transpose()?,
            event_days: var("ARB_EVENT_DAYS").and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_EVENT_DAYS),
            sync_on_start: var("ARB_SYNC_ON_START").is_none_or(|v| v != "0"),
            home_assistant,
            voice,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::parse_dotenv;

    #[test]
    fn dotenv_lines() {
        let text = "# comment\n\nARB_LISTEN=127.0.0.1:1234\nexport ARB_HA_URL=\"http://ha.example\"\nbad line\n K = 'v' \n";
        assert_eq!(
            parse_dotenv(text),
            [
                ("ARB_LISTEN".into(), "127.0.0.1:1234".into()),
                ("ARB_HA_URL".into(), "http://ha.example".into()),
                ("K".into(), "v".into()),
            ]
        );
    }
}
