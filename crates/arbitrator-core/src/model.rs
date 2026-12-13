//! What a source hands the core. Connectors build these; [`crate::sync`]
//! turns them into rows.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Everything one source exposes, from a full discovery run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Discovery {
    pub areas: Vec<DiscoveredArea>,
    pub entities: Vec<DiscoveredEntity>,
}

/// A room as the source knows it (a Home Assistant area).
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredArea {
    pub external_id: String,
    pub name: String,
    pub floor: Option<String>,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredEntity {
    pub external_id: String,
    pub name: String,
    pub domain: String,
    /// The source's grouping of entities into one physical device, if it has
    /// one. Entities sharing it become one Arbitrator device.
    pub device: Option<DiscoveredDevice>,
    /// `external_id` of the area this entity sits in, after the source's own
    /// rules (in Home Assistant an entity's area overrides its device's).
    pub area: Option<String>,
    pub actions: Vec<String>,
    /// The source hides it. New devices made only of hidden entities start hidden.
    pub hidden: bool,
    pub state: Option<EntityState>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredDevice {
    pub external_id: String,
    /// Suggested name for the Arbitrator device. Used until a person renames it.
    pub name: String,
    pub area: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityState {
    pub value: String,
    #[serde(default)]
    pub attributes: Map<String, Value>,
    pub changed: Option<String>,
}

/// A pushed update from a source that supports subscriptions.
#[derive(Debug, Clone, PartialEq)]
pub struct StateChange {
    pub source: String,
    pub external_id: String,
    pub state: EntityState,
}

/// One command for one entity, in Arbitrator's action vocabulary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub external_id: String,
    /// `turn_on`, `turn_off`, `toggle`, `set_brightness`, `set_temperature`,
    /// `set_volume`, `open`, `close`, `lock`, `unlock`, `trigger`.
    pub action: String,
    /// Percent for brightness and volume, degrees for temperature.
    pub value: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub ok: bool,
}

/// Which domain best describes a device made of several entities. A ceiling
/// fan with a light is a fan; a thermostat with a fan mode is a climate.
pub fn device_kind<'a>(domains: impl IntoIterator<Item = &'a str>) -> String {
    const PRIORITY: [&str; 10] =
        ["climate", "fan", "light", "cover", "lock", "media_player", "switch", "scene", "script", "automation"];
    let domains: Vec<&str> = domains.into_iter().collect();
    PRIORITY
        .iter()
        .find(|p| domains.contains(p))
        .map(|s| s.to_string())
        .or_else(|| domains.first().map(|s| s.to_string()))
        .unwrap_or_else(|| "unknown".into())
}
