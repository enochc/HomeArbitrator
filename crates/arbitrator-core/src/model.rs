//! What a source hands the core. Connectors build these; [`crate::sync`]
//! turns them into rows.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use arbitrator_api::{Controls, ValueRange};

/// Everything one source exposes, from a full discovery run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Discovery {
    pub floors: Vec<DiscoveredFloor>,
    pub areas: Vec<DiscoveredArea>,
    pub entities: Vec<DiscoveredEntity>,
}

/// A floor as the source knows it (Home Assistant's floor registry).
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredFloor {
    pub external_id: String,
    pub name: String,
    pub level: Option<i64>,
}

/// A room as the source knows it (a Home Assistant area).
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredArea {
    pub external_id: String,
    pub name: String,
    /// `external_id` of its floor.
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
    /// The route inside the source: integration, then maker if different.
    pub via: Vec<String>,
    /// The source hides it. New devices made only of hidden entities start hidden.
    pub hidden: bool,
    pub state: Option<EntityState>,
    /// The choices and ranges behind its actions. `None` keeps what is
    /// stored: a source that can't say right now (the entity is unavailable
    /// and reports nothing) must not wipe what it said before.
    pub controls: Option<arbitrator_api::Controls>,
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

/// Someone a source tracks, such as a Home Assistant person.
#[derive(Debug, Clone, PartialEq)]
pub struct SourcePerson {
    pub external_id: String,
    pub name: String,
    /// `None` when the source doesn't know.
    pub home: Option<bool>,
    /// The phones it goes by. A pushed change leaves them out.
    pub phones: Vec<String>,
}

/// A phone that reports to a source whether it is home.
#[derive(Debug, Clone, PartialEq)]
pub struct SourcePhone {
    pub external_id: String,
    pub name: String,
    pub home: Option<bool>,
}

/// A phone that tells Arbitrator itself whether it is home.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnPhone {
    /// Its beacon's id.
    pub id: String,
    /// Whose it is, as called here.
    pub name: String,
}

/// What such a phone says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneMove {
    Left,
    /// Came home, how if the phone is sure, and whether it was connected to
    /// its person's own car. `None` there when no car was picked.
    Arrived { by: Option<Travel>, own_car: Option<bool> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Travel {
    Driving,
    Biking,
    Walking,
}

/// Where home is. Handed to phones and never saved here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HomePlace {
    pub lat: f64,
    pub lon: f64,
    pub radius_m: f64,
}

/// Everyone a source tracks, and every phone it could track them by.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourcePeople {
    pub people: Vec<SourcePerson>,
    pub phones: Vec<SourcePhone>,
}

/// How much push traffic one entity has caused since the subscription
/// counters started (the service started).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EntityTraffic {
    pub entity_id: String,
    /// Events the source sent for it.
    pub received: u64,
    /// Bytes of those events as sent over the wire.
    pub bytes: u64,
    /// Events passed on to the database: the state or a kept attribute changed.
    pub kept: u64,
    /// Events dropped: unwanted domain, or only unkept attributes changed.
    pub dropped: u64,
    /// Unix seconds of the last event.
    pub last_at: i64,
}

/// Push traffic for one source.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SourceTraffic {
    pub source: String,
    /// Unix seconds the counters started.
    pub since: i64,
    /// Every event the subscription read, including other event types.
    pub events: u64,
    pub bytes: u64,
    /// Busiest first.
    pub entities: Vec<EntityTraffic>,
}

/// Counters a connector keeps while subscribed. Cheap enough for every event.
#[derive(Debug)]
pub struct TrafficCounter {
    source: String,
    since: i64,
    inner: std::sync::Mutex<(u64, u64, std::collections::HashMap<String, EntityTraffic>)>,
}

impl TrafficCounter {
    /// Most entities counted one by one; a few hundred is a big house.
    pub const MAX_TRACKED: usize = 2000;
    /// The row that counts everything past [`Self::MAX_TRACKED`].
    pub const OTHER: &'static str = "(other)";

    pub fn new(source: &str) -> Self {
        TrafficCounter { source: source.to_string(), since: crate::now(), inner: Default::default() }
    }

    /// One event of `bytes` bytes; `entity` is None for events about no entity.
    pub fn record(&self, entity: Option<&str>, bytes: usize, kept: bool) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.0 += 1;
        g.1 += bytes as u64;
        if let Some(id) = entity {
            // Bounded: past MAX_TRACKED entities, new ones share one row.
            let id = if g.2.len() >= Self::MAX_TRACKED && !g.2.contains_key(id) { Self::OTHER } else { id };
            let e = g.2.entry(id.to_string()).or_insert_with(|| EntityTraffic { entity_id: id.to_string(), ..Default::default() });
            e.received += 1;
            e.bytes += bytes as u64;
            if kept {
                e.kept += 1;
            } else {
                e.dropped += 1;
            }
            e.last_at = crate::now();
        }
    }

    pub fn snapshot(&self) -> SourceTraffic {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut entities: Vec<EntityTraffic> = g.2.values().cloned().collect();
        entities.sort_by(|a, b| b.received.cmp(&a.received).then_with(|| a.entity_id.cmp(&b.entity_id)));
        SourceTraffic { source: self.source.clone(), since: self.since, events: g.0, bytes: g.1, entities }
    }
}

/// A layout change made in Arbitrator (rooms, floors, which room a device is
/// in), sent back to a source so the two show the same house. The words are
/// Arbitrator's, not any one source's: a connector maps them onto its own
/// registries. Ids are the source's own (for Home Assistant, area, floor,
/// device registry and entity ids).
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutChange {
    /// Make a room. The connector answers with the new room's id.
    CreateRoom { name: String },
    RenameRoom { room: String, name: String },
    /// Put a room on a floor, or on none.
    RoomFloor { room: String, floor: Option<String> },
    /// Fold room `from` into room `into`: its devices move over, `names`
    /// (the old room's name and aliases) become aliases of `into`, and
    /// `from` is deleted.
    MergeRooms { from: String, into: String, names: Vec<String> },
    /// Make a floor. The connector answers with the new floor's id.
    CreateFloor { name: String, level: Option<i64> },
    /// Rename a floor or change its level; `None` keeps that field.
    UpdateFloor { floor: String, name: Option<String>, level: Option<i64> },
    /// Put one Arbitrator device in `room`, or in none. `entities` are the
    /// device's entities in this source; every source device they belong to
    /// moves with them.
    MoveDevice { entities: Vec<MovedEntity>, room: Option<String> },
}

/// One entity of a device being moved, for [`LayoutChange::MoveDevice`].
#[derive(Debug, Clone, PartialEq)]
pub struct MovedEntity {
    pub external_id: String,
    /// The source's own device grouping for the entity, if it has one. A
    /// grouping always moves whole: a fan and the light built into it are
    /// one thing, so one is never moved without the other.
    pub group: Option<String>,
}

/// One command for one entity, in Arbitrator's action vocabulary.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub external_id: String,
    /// The words of [`arbitrator_api::ActionRequest::action`].
    pub action: String,
    /// Percent for brightness, volume, fan speed, position, tilt and
    /// humidity, degrees for temperature, hue (0 to 360) for `set_color`,
    /// kelvin for `set_color_temp`, 1 or 0 for `oscillate` and `mute`.
    pub value: Option<f64>,
    /// Saturation percent for `set_color`; full when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saturation: Option<f64>,
    /// The choice for actions that take one (`set_preset`, `set_mode`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub ok: bool,
}

/// Domains that only report something: a temperature, a door, the sun. They
/// change all day, and nobody waits for one of their changes.
pub fn only_reports(domain: &str) -> bool {
    matches!(domain, "sensor" | "binary_sensor" | "sun" | "weather")
}

/// Which domain best describes a device made of several entities. A ceiling
/// fan with a light is a fan; a thermostat with a fan mode is a climate; a
/// garage door opener with a light (and often a remote lockout) is a cover.
pub fn device_kind<'a>(domains: impl IntoIterator<Item = &'a str>) -> String {
    const PRIORITY: [&str; 10] =
        ["climate", "fan", "cover", "light", "lock", "media_player", "switch", "scene", "script", "automation"];
    let domains: Vec<&str> = domains.into_iter().collect();
    PRIORITY
        .iter()
        .find(|p| domains.contains(p))
        .map(|s| s.to_string())
        // A button is a remote's extra command, never what a device is.
        .or_else(|| domains.iter().find(|d| **d != "button").or(domains.first()).map(|s| s.to_string()))
        .unwrap_or_else(|| "unknown".into())
}

#[cfg(test)]
mod traffic_tests {
    use super::*;

    #[test]
    fn a_garage_opener_with_a_light_is_a_cover() {
        assert_eq!(device_kind(["light", "cover", "lock", "binary_sensor"]), "cover");
        assert_eq!(device_kind(["light", "fan"]), "fan");
        assert_eq!(device_kind(["sensor", "light"]), "light");
        assert_eq!(device_kind(["button", "sensor"]), "sensor");
    }

    #[test]
    fn traffic_counts_are_bounded() {
        let t = TrafficCounter::new("ha");
        for i in 0..TrafficCounter::MAX_TRACKED + 50 {
            t.record(Some(&format!("sensor.s{i}")), 10, false);
        }
        let s = t.snapshot();
        assert_eq!(s.entities.len(), TrafficCounter::MAX_TRACKED + 1);
        assert_eq!(s.entities[0].entity_id, TrafficCounter::OTHER);
        assert_eq!(s.entities[0].received, 50);
        assert_eq!(s.events, (TrafficCounter::MAX_TRACKED + 50) as u64);
    }
}
