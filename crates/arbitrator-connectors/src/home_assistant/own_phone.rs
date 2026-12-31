//! Phones that tell Arbitrator themselves when they leave or come home, passed
//! on so that people and automations in Home Assistant can go by them.
//!
//! Each is registered the way Home Assistant's own phone app registers, which
//! gives it a device tracker. It is only ever told whether the phone is in the
//! home zone and how it came there, never a location: Arbitrator doesn't have
//! one.
//!
//! What a registration answers with (its webhook) works like a password, so it
//! isn't kept: it is looked up by the phone's name each time.

use arbitrator_core::{HomePlace, OwnPhone, PhoneMove, Travel};
use serde_json::{json, Value};

use super::{people::list, people::text, ws};
use crate::ConnectorError;

const APP_ID: &str = "home_arbitrator";
/// Home Assistant's own default for the home zone.
const DEFAULT_RADIUS_M: f64 = 100.0;

fn device_id(phone: &OwnPhone) -> String {
    format!("arbitrator-{}", phone.id)
}

/// The start of the id tells two phones of one person apart.
fn device_name(phone: &OwnPhone) -> String {
    format!("{} (Arbitrator {})", phone.name, phone.id.split('-').next().unwrap_or_default())
}

pub(super) async fn home_place(s: &mut ws::Session) -> Result<HomePlace, ConnectorError> {
    let c = s.request(json!({ "type": "get_config" })).await?;
    let n = |key: &str| c.get(key).and_then(Value::as_f64);
    match (n("latitude"), n("longitude")) {
        (Some(lat), Some(lon)) => Ok(HomePlace { lat, lon, radius_m: n("radius").unwrap_or(DEFAULT_RADIUS_M) }),
        _ => Err(ConnectorError::Source("the home has no location".into())),
    }
}

/// Where to report for `phone`, if it is registered under the name it has now.
async fn webhook(s: &mut ws::Session, phone: &OwnPhone) -> Result<Option<String>, ConnectorError> {
    let hooks = s.request(json!({ "type": "webhook/list" })).await?;
    let name = format!("Mobile App: {}", device_name(phone));
    let hook = list(&hooks).find(|h| text(h, "domain") == Some("mobile_app") && text(h, "name") == Some(&name));
    Ok(hook.and_then(|h| text(h, "webhook_id")).map(str::to_string))
}

/// What the "Arrived by" sensor says. A word of its own when the phone isn't
/// sure: over "unknown", a restarted Home Assistant puts back an older state.
fn arrived_by(to: PhoneMove) -> (&'static str, Option<bool>) {
    let PhoneMove::Arrived { by, own_car } = to else { return ("unsure", None) };
    let by = match by {
        Some(Travel::Driving) => "driving",
        Some(Travel::Biking) => "biking",
        Some(Travel::Walking) => "walking",
        None => "unsure",
    };
    (by, own_car)
}

/// The two messages for a move, in order: how they came first, so a rule that
/// starts on the arrival finds it there. Leaving clears it.
fn reports(to: PhoneMove) -> [Value; 2] {
    let zones: &[&str] = if to == PhoneMove::Left { &[] } else { &["zone.home"] };
    let (by, own_car) = arrived_by(to);
    [
        // Registering a sensor that is there already just updates it.
        json!({ "type": "register_sensor", "data": { "type": "sensor", "unique_id": "arrived_by", "name": "Arrived by",
            "state": by, "attributes": { "own_car": own_car }, "icon": "mdi:home-import-outline" } }),
        json!({ "type": "update_location", "data": { "in_zones": zones } }),
    ]
}

/// `false` when the phone has to be added first.
pub(super) async fn report(s: &mut ws::Session, phone: &OwnPhone, to: PhoneMove) -> Result<bool, ConnectorError> {
    let Some(hook) = webhook(s, phone).await? else { return Ok(false) };
    for body in reports(to) {
        let msg = json!({ "type": "webhook/handle", "webhook_id": hook, "method": "POST",
            "headers": { "Content-Type": "application/json" }, "body": body.to_string() });
        let res = s.request(msg).await?;
        // A webhook nobody listens to answers 200 as well, but with nothing in it.
        let taken = res["status"].as_u64().is_some_and(|c| (200..300).contains(&c)) && res["body"].as_str().is_some_and(|b| !b.is_empty());
        if !taken {
            return Err(ConnectorError::Source(format!("the phone's {} was answered with {}", body["type"], res["status"])));
        }
    }
    Ok(true)
}

fn entity<'a>(entities: &'a Value, phone: &OwnPhone) -> Option<&'a Value> {
    let id = device_id(phone);
    list(entities).find(|e| text(e, "platform") == Some("mobile_app") && text(e, "unique_id") == Some(&id) && text(e, "entity_id").is_some_and(|e| e.starts_with("device_tracker.")))
}

/// Which people need other trackers so that `tracker` is `person`'s and nobody
/// else's. Someone who is followed by something already stays with that until
/// another phone is picked for them: two that disagree would have them coming
/// and going. `picked` says this one was theirs before it was registered.
/// `people` can't tell: Home Assistant gives the tracker to whoever the server
/// is logged in as each time it is registered, which is taken back here.
fn links(people: &Value, tracker: &str, picked: bool, person: Option<&str>) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    for p in list(people) {
        let Some(id) = text(p, "id") else { continue };
        let now: Vec<&str> = p.get("device_trackers").into_iter().flat_map(list).filter_map(Value::as_str).collect();
        let mut want: Vec<&str> = now.iter().copied().filter(|t| *t != tracker).collect();
        let theirs = person == Some(id);
        if theirs && (want.is_empty() || (picked && now.contains(&tracker))) {
            want.push(tracker);
        }
        if want.len() != now.len() {
            out.push((id.to_string(), want.into_iter().map(str::to_string).collect()));
        }
    }
    out
}

fn follows(people: &Value, tracker: &str, person: Option<&str>) -> bool {
    let theirs = list(people).find(|p| person.is_some() && text(p, "id") == person);
    theirs.and_then(|p| p.get("device_trackers")).into_iter().flat_map(list).any(|t| t == tracker)
}

/// Register the phone if needed, and have `person` (an entity id) followed by
/// it. Without one, someone with the phone's name is added.
pub(super) async fn add(s: &mut ws::Session, http: &Http, phone: &OwnPhone, person: Option<&str>) -> Result<(), ConnectorError> {
    let registry = json!({ "type": "config/entity_registry/list" });
    let mut entities = s.request(registry.clone()).await?;
    let id = person.and_then(|p| list(&entities).find(|e| text(e, "entity_id") == Some(p))).and_then(|e| text(e, "unique_id")).map(str::to_string);
    let id = id.as_deref();
    let before = s.request(json!({ "type": "person/list" })).await?;
    let picked = entity(&entities, phone).and_then(|e| text(e, "entity_id")).is_some_and(|t| follows(&before["storage"], t, id));
    if webhook(s, phone).await?.is_none() {
        // If this phone was registered under an earlier name, remove the old
        // config entry first so HA doesn't keep a duplicate entry and leave
        // the device_tracker stuck on the old webhook.
        if let Some(entry) = entity(&entities, phone).and_then(|e| text(e, "config_entry_id")) {
            http.send("DELETE", &format!("/api/config/config_entries/entry/{entry}"), None).await?;
        }
        // Home Assistant calls "os_version" optional, but can't set the phone up without it.
        let body = json!({
            "app_id": APP_ID, "app_name": "Home Arbitrator", "app_version": env!("CARGO_PKG_VERSION"),
            "device_id": device_id(phone), "device_name": device_name(phone),
            "manufacturer": "Home Arbitrator", "model": "Phone", "os_name": "Phone", "os_version": "1", "supports_encryption": false,
        });
        http.send("POST", "/api/mobile_app/registrations", Some(body)).await?;
        entities = s.request(registry).await?;
    }
    let tracker = entity(&entities, phone)
        .and_then(|e| text(e, "entity_id"))
        .ok_or_else(|| ConnectorError::Source("the phone was registered but has no tracker".into()))?;
    let saved = s.request(json!({ "type": "person/list" })).await?;
    for (id, trackers) in links(&saved["storage"], tracker, picked, id) {
        s.request(json!({ "type": "person/update", "person_id": id, "device_trackers": trackers })).await?;
    }
    if person.is_none() {
        s.request(json!({ "type": "person/create", "name": phone.name, "device_trackers": [tracker] })).await?;
    }
    Ok(())
}

/// Forget the phone. Its tracker goes with it, also from its person, so nobody
/// stays home or away for good because of a phone that no longer says.
pub(super) async fn remove(s: &mut ws::Session, http: &Http, phone: &OwnPhone) -> Result<(), ConnectorError> {
    let entities = s.request(json!({ "type": "config/entity_registry/list" })).await?;
    match entity(&entities, phone).and_then(|e| text(e, "config_entry_id")) {
        Some(entry) => http.send("DELETE", &format!("/api/config/config_entries/entry/{entry}"), None).await,
        None => Ok(()),
    }
}

/// Home Assistant's REST side, for the two things its websocket can't do.
pub(super) struct Http {
    pub base: String,
    pub token: String,
}

impl Http {
    async fn send(&self, method: &'static str, path: &str, body: Option<Value>) -> Result<(), ConnectorError> {
        let base = self.base.trim_end_matches('/');
        let base = if base.contains("://") { base.to_string() } else { format!("http://{base}") };
        let req = ureq::request(method, &format!("{base}{path}"))
            .timeout(super::TIMEOUT)
            .set("Authorization", &format!("Bearer {}", self.token));
        tokio::task::spawn_blocking(move || {
            let res = match body {
                Some(b) => req.set("Content-Type", "application/json").send_string(&b.to_string()),
                None => req.call(),
            };
            match res {
                Ok(_) => Ok(()),
                Err(ureq::Error::Status(401, _)) => Err(ConnectorError::Auth),
                Err(ureq::Error::Status(code, _)) => Err(ConnectorError::Source(format!("{method} answered {code}"))),
                Err(e) => Err(ConnectorError::Unreachable(e.to_string())),
            }
        })
        .await
        .map_err(|e| ConnectorError::Source(e.to_string()))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "device_tracker.sam_arbitrator";

    fn after(sam: &[&str], alex: &[&str], picked: bool, person: Option<&str>) -> Vec<(String, Vec<String>)> {
        links(&json!([{ "id": "sam", "device_trackers": sam }, { "id": "alex", "device_trackers": alex }]), T, picked, person)
    }

    fn one(id: &str, trackers: &[&str]) -> Vec<(String, Vec<String>)> {
        vec![(id.into(), trackers.iter().map(|t| t.to_string()).collect())]
    }

    #[test]
    fn a_phone_goes_to_its_person_and_to_nobody_else() {
        assert_eq!(after(&[], &[], false, Some("sam")), one("sam", &[T]));
        // Home Assistant gave it to the server's own user, who has a phone.
        assert_eq!(after(&[], &["device_tracker.pixel", T], false, Some("sam")).len(), 2);
        assert_eq!(after(&[T], &[], false, Some("sam")), []);
        assert_eq!(after(&[], &[T], false, None), one("alex", &[]));
    }

    #[test]
    fn someone_followed_already_stays_with_that_until_this_phone_is_picked() {
        let pixel = "device_tracker.pixel";
        assert_eq!(after(&[pixel], &[], false, Some("sam")), []);
        assert_eq!(after(&[pixel, T], &[], false, Some("sam")), one("sam", &[pixel]));
        assert_eq!(after(&[T], &[pixel], true, Some("sam")), []);
        // Picked on the People page, next to a router's tracker.
        assert_eq!(after(&["device_tracker.router", T], &[], true, Some("sam")), []);
    }
}
