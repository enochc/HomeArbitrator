//! Who is home, as told by the source that follows people's phones (Home
//! Assistant's `person.*`, by the GPS of its phone app).
//!
//! The scanners can't tell a phone that left from one that went quiet on a
//! nightstand, so this is what takes someone who left out of their room.
//! Changes are pushed; the source is asked for the whole list only when its
//! subscription (re)starts and when the app shows it. Memory only, and never
//! a location: just home, away or unknown.
//!
//! A person here and one there are the same by name: see [`find`].

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use arbitrator_api::{codes, HomePeople, HomePerson, HomePhone, PersonPhone};
use arbitrator_connectors::{Connector, ConnectorError};
use arbitrator_core::{SourcePeople, SourcePerson};
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use super::{announce, tracker};
use crate::{bad_body, error, App};

/// GPS can say someone left while the scanners still hear their phone, on
/// the driveway for instance. Then this looks again every so often, here and
/// not at the source, until the phone is quiet.
const LOOK_AGAIN: Duration = Duration::from_secs(15);
/// A phone still heard this long after its person "left" is at home after all.
const LEAVING_FOR: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub struct Household(Mutex<Known>);

#[derive(Default)]
struct Known {
    /// By the source's id.
    people: HashMap<String, SourcePerson>,
    /// Who left and hasn't been taken out of their room yet, since when.
    leaving: HashMap<String, Instant>,
    /// Monotonic generation bumped on every live `moved()` update per person.
    gen: u64,
    updated_at_gen: HashMap<String, u64>,
    /// Someone is looking again already.
    looking: bool,
}

impl Household {
    fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// The source's person for someone called `name` here: the one with the same
/// name or id, else the only one with it as a first name ("Sam", "Sam Hill").
pub fn find<'a>(name: &str, people: impl Iterator<Item = &'a SourcePerson> + Clone) -> Option<&'a SourcePerson> {
    let name = name.trim().to_lowercase();
    if name.is_empty() {
        return None;
    }
    let slug = tracker::slugify(&name);
    let is = |p: &&SourcePerson| {
        p.name.trim().to_lowercase() == name || (!slug.is_empty() && p.external_id.split_once('.').is_some_and(|(_, s)| s == slug))
    };
    let first = format!("{name} ");
    people.clone().find(is).or_else(|| {
        let mut named = people.filter(|p| p.name.trim().to_lowercase().starts_with(&first));
        named.next().filter(|_| named.next().is_none())
    })
}

/// Someone came home or left.
pub fn moved(app: &Arc<App>, p: SourcePerson) {
    let mut known = app.presence.household.known();
    known.gen += 1;
    let g = known.gen;
    known.updated_at_gen.insert(p.external_id.clone(), g);
    note_locked(&mut known, p);
    drop(known);
    settle(app);
}

fn note_locked(known: &mut Known, p: SourcePerson) {
    if p.home == Some(false) {
        known.leaving.entry(p.external_id.clone()).or_insert_with(Instant::now);
    } else {
        known.leaving.remove(&p.external_id);
    }
    known.people.insert(p.external_id.clone(), p);
}

/// The subscription is live: hear who is home now, as changes before it were
/// missed.
pub async fn catch_up(app: &Arc<App>, source: &str) {
    let Some(c) = app.connectors.iter().find(|c| c.id() == source) else { return };
    let Some(h) = c.household() else { return };
    let start_gen = app.presence.household.known().gen;
    match h.people().await {
        Ok(all) => {
            let mut known = app.presence.household.known();
            let mut seen = std::collections::HashSet::with_capacity(all.people.len());
            for p in all.people {
                seen.insert(p.external_id.clone());
                if known.updated_at_gen.get(&p.external_id).is_some_and(|&g| g > start_gen) {
                    continue;
                }
                note_locked(&mut known, p);
            }
            let known_ref = &mut *known;
            let updated = &known_ref.updated_at_gen;
            known_ref.people.retain(|id, _| seen.contains(id) || updated.get(id).is_some_and(|&g| g > start_gen));
            known_ref.leaving.retain(|id, _| seen.contains(id) || updated.get(id).is_some_and(|&g| g > start_gen));
            drop(known);
            settle(app);
        }
        Err(e) => tracing::warn!(source, "presence: could not ask who is home: {e}"),
    }
}

/// Take whoever left out of their room, and look again later for those whose
/// phone is still heard.
fn settle(app: &Arc<App>) {
    if !take_out(app, Instant::now()) {
        return;
    }
    if std::mem::replace(&mut app.presence.household.known().looking, true) {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(LOOK_AGAIN).await;
            let more = take_out(&app, Instant::now());
            let mut known = app.presence.household.known();
            // Someone may have left since that look.
            if !more && known.leaving.is_empty() {
                known.looking = false;
                return;
            }
        }
    });
}

/// `true` while someone who left is still heard.
fn take_out(app: &Arc<App>, now: Instant) -> bool {
    let mut out = Vec::new();
    let more = {
        let mut known = app.presence.household.known();
        let Known { people, leaving, .. } = &mut *known;
        leaving.retain(|id, since| {
            let mine = |name: &str| find(name, people.values()).is_some_and(|p| p.external_id == *id);
            let (gone, heard) = app.presence.tracker.left_home_at(mine, now);
            out.extend(gone);
            heard && now.saturating_duration_since(*since) < LEAVING_FOR
        });
        !leaving.is_empty()
    };
    for upd in out {
        tracing::info!(beacon = %upd.beacon, person = ?upd.person, "presence: left home by GPS, away");
        announce(app, upd);
    }
    more
}

// ---------- What the app shows and changes ----------

pub(super) fn source(app: &App) -> Option<&Arc<dyn Connector>> {
    app.connectors.iter().find(|c| c.household().is_some())
}

pub(super) fn refused(e: ConnectorError) -> Response {
    tracing::warn!("presence: people: {e}");
    let status = match e {
        ConnectorError::Unsupported => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::BAD_GATEWAY,
    };
    error(status, e.code())
}

fn shown(names: Vec<String>, all: SourcePeople) -> HomePeople {
    let people = names
        .into_iter()
        .map(|name| {
            let p = find(&name, all.people.iter());
            HomePerson { home: p.and_then(|p| p.home), phones: p.map(|p| p.phones.clone()).unwrap_or_default(), name }
        })
        .collect();
    let of = |id: &String| all.people.iter().find(|p| p.phones.contains(id)).map(|p| p.name.clone());
    let phones = all.phones.iter().map(|p| HomePhone { id: p.external_id.clone(), name: p.name.clone(), home: p.home, of: of(&p.external_id) }).collect();
    HomePeople { people, phones }
}

/// `GET /v1/people`: who is home, and by which phone.
pub async fn get_people(State(app): State<Arc<App>>) -> Response {
    let Some(h) = source(&app).and_then(|c| c.household()) else {
        return error(StatusCode::NOT_FOUND, codes::PEOPLE_OFF);
    };
    match h.people().await {
        Ok(all) => Json(shown(app.presence.tracker.names(), all)).into_response(),
        Err(e) => refused(e),
    }
}

/// `PUT /v1/people/phone {name, phone}`: follow someone by this phone. Answers
/// like [`get_people`].
pub async fn put_phone(State(app): State<Arc<App>>, body: Result<Json<PersonPhone>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let Some(h) = source(&app).and_then(|c| c.household()) else {
        return error(StatusCode::NOT_FOUND, codes::PEOPLE_OFF);
    };
    let Some(name) = app.presence.tracker.names().into_iter().find(|n| n == req.name.trim()) else {
        return error(StatusCode::NOT_FOUND, codes::NOT_FOUND);
    };
    let all = match h.people().await {
        Ok(all) => all,
        Err(e) => return refused(e),
    };
    let person = find(&name, all.people.iter()).map(|p| p.external_id.as_str());
    if let Err(e) = h.link_phone(person, &name, req.phone.as_deref()).await {
        return refused(e);
    }
    tracing::info!(person = %name, phone = ?req.phone, "presence: followed by another phone");
    get_people(State(app)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(id: &str, name: &str) -> SourcePerson {
        SourcePerson { external_id: id.into(), name: name.into(), home: None, phones: vec![] }
    }

    #[test]
    fn people_are_matched_by_name() {
        let all = [p("person.sam_hill", "Sam Hill"), p("person.alex", "Alexandra"), p("person.kim_a", "Kim A"), p("person.kim_b", "Kim B")];
        let of = |name: &str| find(name, all.iter()).map(|p| p.external_id.as_str());
        assert_eq!(of("sam"), Some("person.sam_hill"));
        assert_eq!(of("Alex"), Some("person.alex"));
        assert_eq!(of("Kim B"), Some("person.kim_b"));
        assert_eq!(of("Kim"), None, "either could be meant");
        assert_eq!(of("Al"), None);
        assert_eq!(of(" "), None);
    }
}
