//! "Welcome, Sam" on the TV, for a room where "Lights follow people" leaves
//! the lights off while the TV is on (`rooms.tv_welcome`). The rule in Home
//! Assistant keeps the lights off (see [`super::room_rules`]); the words come
//! from here, since only the tracker knows who just came in.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use arbitrator_api::{room_rules, Entity, Home};
use arbitrator_core::{house, Action};

use super::{db_auto_states, room_rules as rules};
use crate::{
    presence::tracker::Update,
    voice::{lexicon::lex, media::SHOW},
    App,
};

/// Someone going back and forth is welcomed in a room once in this long.
const AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);
/// States of a TV nobody is watching, or can't be told anything about.
pub(super) const NOT_ON: [&str; 4] = ["off", "standby", "unavailable", "unknown"];

/// Who was welcomed where, and when. Holds the last [`AGAIN_AFTER`] only.
#[derive(Default)]
pub struct Welcomed(Mutex<HashMap<(String, i64), Instant>>);

impl Welcomed {
    /// Whether this phone's person is due a welcome in `room`; notes it if so.
    fn due(&self, beacon: &str, room: i64, now: Instant) -> bool {
        let mut seen = self.0.lock().unwrap_or_else(|p| p.into_inner());
        seen.retain(|_, at| now.saturating_duration_since(*at) < AGAIN_AFTER);
        let who = (beacon.to_string(), room);
        if seen.contains_key(&who) {
            return false;
        }
        seen.insert(who, now);
        true
    }
}

/// The room's TVs that can show a message, one entity each.
pub(super) fn screens(home: &Home, room: i64) -> Vec<&Entity> {
    let shows = |e: &&Entity| e.actions.iter().any(|a| a == SHOW);
    home.devices.iter().filter(|d| !d.hidden && d.room_id == Some(room)).filter_map(|d| d.entities.iter().find(shows)).collect()
}

fn is_on(e: &Entity) -> bool {
    e.state.as_ref().is_some_and(|s| !NOT_ON.contains(&s.value.as_str()))
}

/// The source of a TV, and its id there.
type Tv = (String, String);

/// The room `name` stands for and its TVs that are on, when someone coming in
/// there now is to be welcomed: the rule and this setting are on. By day too,
/// unlike the lights.
fn watching(c: &rusqlite::Connection, name: &str) -> rusqlite::Result<Option<(i64, Vec<Tv>)>> {
    let wants = arbitrator_core::home::tv_welcome(c)?;
    if wants.is_empty() {
        return Ok(None);
    }
    let home = arbitrator_core::home::load_home(c, false)?;
    let Some(room) = home.room_named(name).map(|r| r.id).filter(|r| wants.contains(r)) else { return Ok(None) };
    let rule = rules::rule_id(room_rules::LIGHTS_FOLLOW, room);
    let paused = || db_auto_states(&home).0.iter().any(|a| a.config_id.as_deref() == Some(&rule) && !a.enabled);
    if house::get_rule(c, &rule)?.is_none() || paused() {
        return Ok(None);
    }
    let on = screens(&home, room).into_iter().filter(|e| is_on(e));
    Ok(Some((room, on.map(|e| (e.source.clone(), e.id.clone())).collect())))
}

/// Someone changed rooms: welcome them on the TV if they walked in on one.
/// In the background; a failure is only logged.
pub fn entered(app: &Arc<App>, upd: &Update) {
    let Some(name) = upd.room.clone() else { return };
    let (app, beacon, person) = (app.clone(), upd.beacon.clone(), upd.person.clone());
    tokio::spawn(async move {
        let (room, tvs) = match app.db(move |c| watching(c, &name)).await {
            Ok(Some(found)) => found,
            Ok(None) => return,
            Err(e) => return tracing::warn!("could not check for a TV to welcome someone on: {e:#}"),
        };
        if tvs.is_empty() || !app.welcomed.due(&beacon, room, Instant::now()) {
            return;
        }
        let text = match person.as_deref() {
            Some(p) => lex().say("welcome", &[("name", p)]),
            None => lex().say("welcome_unnamed", &[]),
        };
        let show = |id: &String| Action { external_id: id.clone(), action: SHOW.into(), option: Some(text.clone()), ..Default::default() };
        let messages: Vec<(&str, Action)> = tvs.iter().map(|(source, id)| (source.as_str(), show(id))).collect();
        for ((_, id), told) in tvs.iter().zip(app.execute_all(&messages).await) {
            match told {
                Ok(_) => tracing::info!(room, tv = %id, "welcomed someone on the TV"),
                Err(e) => tracing::warn!(room, tv = %id, "could not welcome someone on the TV: {e}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_welcome_is_not_repeated_for_a_while() {
        let (w, t) = (Welcomed::default(), Instant::now());
        assert!(w.due("a", 1, t));
        assert!(!w.due("a", 1, t + AGAIN_AFTER / 2));
        assert!(w.due("b", 1, t) && w.due("a", 2, t), "someone else, another room");
        assert!(w.due("a", 1, t + AGAIN_AFTER));
        assert_eq!(w.0.lock().unwrap().len(), 1, "old ones are forgotten");
    }
}
