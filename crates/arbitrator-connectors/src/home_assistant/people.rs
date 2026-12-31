//! People in Home Assistant, and the phones that say whether they are home.
//!
//! A `person.*` entity follows the device trackers linked to it. The phones
//! are the trackers of the Home Assistant app (`mobile_app`), which go by GPS.
//! Only home or away is read here, never a location.

use arbitrator_core::{SourcePeople, SourcePerson, SourcePhone};
use serde_json::{json, Value};

use super::ws;
use crate::ConnectorError;

pub(super) fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

pub(super) fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

/// `Some(true)` at home, `Some(false)` anywhere else (another zone counts),
/// `None` when Home Assistant doesn't know.
fn at_home(state: &str) -> Option<bool> {
    match state {
        "unknown" | "unavailable" | "" => None,
        s => Some(s == "home"),
    }
}

fn name_of(state: &Value, id: &str) -> String {
    state.pointer("/attributes/friendly_name").and_then(Value::as_str).unwrap_or(id).to_string()
}

/// Entity ids of the Home Assistant app's trackers that are in use.
fn phone_ids(entities: &Value) -> Vec<&str> {
    list(entities)
        .filter(|e| text(e, "platform") == Some("mobile_app") && e.get("disabled_by").is_none_or(Value::is_null))
        .filter_map(|e| text(e, "entity_id"))
        .filter(|id| id.starts_with("device_tracker."))
        .collect()
}

/// The person in one `state_changed` event, without the location that comes
/// along. `None` for everything else.
pub fn pushed_person(event: &Value) -> Option<SourcePerson> {
    if event.pointer("/event/event_type").and_then(Value::as_str) != Some("state_changed") {
        return None;
    }
    let state = event.pointer("/event/data/new_state").filter(|s| !s.is_null())?;
    person(state, &[])
}

fn person(state: &Value, phones: &[&str]) -> Option<SourcePerson> {
    let id = text(state, "entity_id").filter(|id| id.starts_with("person."))?;
    let linked = state.pointer("/attributes/device_trackers").into_iter().flat_map(list).filter_map(Value::as_str);
    Some(SourcePerson {
        external_id: id.to_string(),
        name: name_of(state, id),
        home: at_home(text(state, "state")?),
        phones: linked.filter(|t| phones.contains(t)).map(str::to_string).collect(),
    })
}

/// Everyone and every phone, from the states and the entity registry.
pub fn build_people(states: &Value, entities: &Value) -> SourcePeople {
    let ids = phone_ids(entities);
    let mut people: Vec<_> = list(states).filter_map(|s| person(s, &ids)).collect();
    people.sort_by_key(|p| p.name.to_lowercase());
    let state_of = |id: &str| list(states).find(|s| text(s, "entity_id") == Some(id));
    let mut phones: Vec<_> = ids
        .iter()
        .map(|id| {
            let state = state_of(id);
            SourcePhone {
                external_id: id.to_string(),
                name: state.map_or_else(|| id.to_string(), |s| name_of(s, id)),
                home: state.and_then(|s| text(s, "state")).and_then(at_home),
            }
        })
        .collect();
    phones.sort_by_key(|p| p.name.to_lowercase());
    SourcePeople { people, phones }
}

/// The trackers a person should have so that `phone` is their only phone.
/// Trackers that aren't phones stay. They have to be sent along: Home
/// Assistant takes a missing list for an empty one.
fn trackers(now: &Value, phones: &[&str], phone: Option<&str>) -> Vec<String> {
    let kept = list(now).filter_map(Value::as_str).filter(|t| !phones.contains(t));
    kept.chain(phone).map(str::to_string).collect()
}

pub(super) async fn people(s: &mut ws::Session) -> Result<SourcePeople, ConnectorError> {
    let states = s.request(json!({ "type": "get_states" })).await?;
    let entities = s.request(json!({ "type": "config/entity_registry/list" })).await?;
    Ok(build_people(&states, &entities))
}

/// Make `phone` the phone of `person` (an entity id), or of a new person
/// called `name` when there is none.
pub(super) async fn link_phone(
    s: &mut ws::Session,
    person: Option<&str>,
    name: &str,
    phone: Option<&str>,
) -> Result<(), ConnectorError> {
    let entities = s.request(json!({ "type": "config/entity_registry/list" })).await?;
    let phones = phone_ids(&entities);
    if phone.is_some_and(|p| !phones.contains(&p)) {
        return Err(ConnectorError::Unsupported);
    }
    let Some(person) = person else {
        let Some(phone) = phone else { return Ok(()) };
        s.request(json!({ "type": "person/create", "name": name, "device_trackers": [phone] })).await?;
        return Ok(());
    };
    // The registry knows a person's own id under `unique_id`.
    let id = list(&entities)
        .find(|e| text(e, "entity_id") == Some(person))
        .and_then(|e| text(e, "unique_id"))
        .ok_or(ConnectorError::Unsupported)?;
    let saved = s.request(json!({ "type": "person/list" })).await?;
    // People written in configuration.yaml can't be changed from outside.
    let now = saved.get("storage").into_iter().flat_map(list).find(|p| text(p, "id") == Some(id)).ok_or(ConnectorError::Unsupported)?;
    let want = trackers(&now["device_trackers"], &phones, phone);
    s.request(json!({ "type": "person/update", "person_id": id, "device_trackers": want })).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entities() -> Value {
        json!([
            { "entity_id": "device_tracker.pixel", "platform": "mobile_app", "disabled_by": null },
            { "entity_id": "device_tracker.old", "platform": "mobile_app", "disabled_by": "user" },
            { "entity_id": "sensor.pixel_battery", "platform": "mobile_app", "disabled_by": null },
            { "entity_id": "device_tracker.router_pixel", "platform": "router", "disabled_by": null }
        ])
    }

    #[test]
    fn people_and_phones_come_with_home_or_away_only() {
        let states = json!([
            { "entity_id": "person.sam", "state": "Work", "attributes": { "friendly_name": "Sam", "latitude": 1.0,
              "device_trackers": ["device_tracker.router_pixel", "device_tracker.pixel"] } },
            { "entity_id": "person.alex", "state": "unknown", "attributes": { "friendly_name": "Alex" } },
            { "entity_id": "device_tracker.pixel", "state": "not_home", "attributes": { "friendly_name": "Pixel" } },
            { "entity_id": "light.one", "state": "on", "attributes": {} }
        ]);
        let all = build_people(&states, &entities());
        let people: Vec<_> = all.people.iter().map(|p| (p.name.as_str(), p.home, p.phones.len())).collect();
        assert_eq!(people, [("Alex", None, 0), ("Sam", Some(false), 1)]);
        assert_eq!(all.phones, [SourcePhone { external_id: "device_tracker.pixel".into(), name: "Pixel".into(), home: Some(false) }]);
    }

    #[test]
    fn a_new_phone_replaces_the_old_one_and_keeps_other_trackers() {
        let now = json!(["device_tracker.router_pixel", "device_tracker.pixel"]);
        let phones = ["device_tracker.pixel", "device_tracker.new"];
        assert_eq!(trackers(&now, &phones, Some("device_tracker.new")), ["device_tracker.router_pixel", "device_tracker.new"]);
        assert_eq!(trackers(&now, &phones, Some("device_tracker.pixel")).len(), 2, "no doubles");
        assert_eq!(trackers(&now, &phones, None), ["device_tracker.router_pixel"]);
    }

    #[test]
    fn only_people_are_read_from_events() {
        let event = |id: &str, state: &str| json!({ "event": { "event_type": "state_changed", "data": { "entity_id": id,
            "new_state": { "entity_id": id, "state": state, "attributes": { "friendly_name": "Sam" } } } } });
        assert_eq!(pushed_person(&event("person.sam", "home")).unwrap().home, Some(true));
        assert_eq!(pushed_person(&event("person.sam", "not_home")).unwrap().home, Some(false));
        assert!(pushed_person(&event("device_tracker.pixel", "home")).is_none());
    }
}
