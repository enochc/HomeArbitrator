//! Keeping an open app in sync: `GET /v1/changes`.
//!
//! An app on screen holds one request open. It answers when something the app
//! shows has changed, with just that, and the app asks again from there. So a
//! light switched at the wall shows up at once, nothing is asked on a timer,
//! and an app that is closed costs nothing. It is a plain request and answer
//! rather than a stream or a websocket, so it gets through MeatHandler's
//! forwarding as it is, like `GET /v1/presence/watch`.
//!
//! What changed is a number per device ([`Live::note`]), never a queue: an app
//! that fell behind gets each changed device once, as it is now, however often
//! it changed. The memory this takes is bounded by the number of devices.
//!
//! Sensors change all day and nobody waits for them, so they go along with the
//! next thing that matters, or by themselves after [`SENSORS`].

use std::{
    collections::HashMap,
    hash::{BuildHasher, Hasher, RandomState},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use arbitrator_api::{Changes, Device, Duplicate, Home};
use arbitrator_core::{edit, home};
use axum::{
    extract::{Query, State},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::{
    sync::watch,
    time::{timeout_at, Instant},
};

use crate::{internal, presence, room_lights, App};

/// How long a request is held without a change, at most. Below MeatHandler's
/// own limit on a forwarded request.
const MAX_WAIT: Duration = Duration::from_secs(60);
/// How long an answer waits for what changes together (a room's lights).
const GATHER: Duration = Duration::from_millis(60);
/// How long a request is held when only sensors changed.
const SENSORS: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Seen {
    /// Counts every change. The rest are this number at their last change.
    now: u64,
    /// Per device: any change, and one that shouldn't wait.
    devices: HashMap<i64, (u64, u64)>,
    /// Anything but a state: names, rooms, floors, which devices there are.
    home: u64,
    /// Who is in which room.
    people: u64,
    /// Which look-alikes someone said are not the same.
    duplicates: u64,
    /// What `home` stood for, to tell an edit that changed nothing.
    shape: Option<[u8; 32]>,
}

pub struct Live {
    /// Tells cursors from before a restart apart.
    epoch: String,
    seen: Mutex<Seen>,
    /// Wakes the held requests. `true` once the server is stopping.
    wake: watch::Sender<bool>,
}

impl Default for Live {
    fn default() -> Self {
        let epoch = format!("{:016x}", RandomState::new().build_hasher().finish());
        Live { epoch, seen: Default::default(), wake: watch::Sender::new(false) }
    }
}

/// What happened after some point.
#[derive(Default)]
struct Since {
    now: u64,
    home: bool,
    people: bool,
    duplicates: bool,
    prompt: bool,
    devices: Vec<i64>,
}

impl Live {
    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn wake(&self) {
        self.wake.send_modify(|_| {});
    }

    /// These devices' states changed. `prompt` says whether it shouldn't wait.
    pub fn note(&self, devices: impl IntoIterator<Item = (i64, bool)>) {
        let mut any = false;
        {
            let mut s = self.seen();
            let next = s.now + 1;
            for (id, prompt) in devices {
                let d = s.devices.entry(id).or_default();
                d.0 = next;
                if prompt {
                    d.1 = next;
                }
                any = true;
            }
            if any {
                s.now = next;
            }
        }
        if any {
            self.wake();
        }
    }

    /// Someone changed rooms, or is called something else.
    pub fn note_people(&self) {
        {
            let mut s = self.seen();
            s.now += 1;
            s.people = s.now;
        }
        self.wake();
    }

    /// Someone said two devices are not the same, or had that forgotten.
    pub fn note_duplicates(&self) {
        {
            let mut s = self.seen();
            s.now += 1;
            s.duplicates = s.now;
        }
        self.wake();
    }

    /// The home may have been edited: note it if anything but states changed.
    fn note_home(&self, home: Home) {
        let shape = shape(home);
        {
            let mut s = self.seen();
            if s.shape.replace(shape) == Some(shape) {
                return;
            }
            s.now += 1;
            s.home = s.now;
        }
        self.wake();
    }

    /// The server is stopping: answer every held request now.
    pub fn release(&self) {
        self.wake.send_replace(true);
    }

    fn cursor(&self, at: u64) -> String {
        format!("{}-{at}", self.epoch)
    }

    /// The point a cursor stands for, if it is one of this run's.
    fn point(&self, cursor: &str) -> Option<u64> {
        let (epoch, at) = cursor.rsplit_once('-')?;
        at.parse().ok().filter(|at| epoch == self.epoch && *at <= self.seen().now)
    }

    fn since(&self, at: u64) -> Since {
        let s = self.seen();
        Since {
            now: s.now,
            home: s.home > at,
            people: s.people > at,
            duplicates: s.duplicates > at,
            prompt: s.devices.values().any(|d| d.1 > at),
            devices: s.devices.iter().filter(|(_, d)| d.0 > at).map(|(id, _)| *id).collect(),
        }
    }
}

/// A home without its states, as a hash.
fn shape(mut home: Home) -> [u8; 32] {
    home.synced_at = None;
    home.devices.iter_mut().flat_map(|d| &mut d.entities).for_each(|e| e.state = None);
    Sha256::digest(serde_json::to_vec(&home).unwrap_or_default()).into()
}

/// The devices in `after` whose states are not as in `before`.
fn changed_states(before: &Home, after: &Home) -> Vec<(i64, bool)> {
    let old: HashMap<i64, &Device> = before.devices.iter().map(|d| (d.id, d)).collect();
    let same = |d: &Device| {
        old.get(&d.id).is_some_and(|o| {
            o.entities.len() == d.entities.len() && o.entities.iter().zip(&d.entities).all(|(a, b)| a.state == b.state)
        })
    };
    after.devices.iter().filter(|d| !same(d)).map(|d| (d.id, true)).collect()
}

/// The home as it is, hidden devices included.
pub async fn whole_home(app: &App) -> Option<Home> {
    app.db(|c| room_lights::load_home(c, true)).await.inspect_err(|e| tracing::warn!("live: {e:#}")).ok()
}

/// After a refresh: tell what it changed since `before`.
pub async fn refreshed(app: &App, before: Option<Home>) {
    let Some(after) = whole_home(app).await else { return };
    if let Some(before) = before {
        app.live.note(changed_states(&before, &after));
    }
    app.live.note_home(after);
}

/// After a request that may have edited the home: tell if it did.
/// Updates `Seen::shape` under the DB lock so concurrent edits stay ordered.
pub fn edited(app: &Arc<App>) {
    let app = app.clone();
    tokio::spawn(async move {
        let live_app = app.clone();
        if let Err(e) = app
            .db(move |c| {
                let home = room_lights::load_home(c, true)?;
                live_app.live.note_home(home);
                Ok(())
            })
            .await
        {
            tracing::warn!("live: {e:#}");
        }
    });
}

#[derive(Debug, Deserialize)]
pub struct ChangesQuery {
    /// From the last answer. Left out the first time.
    #[serde(default)]
    cursor: Option<String>,
    /// The ETag of the caller's `GET /v1/home?include_hidden=true`, when it
    /// still shows exactly that.
    #[serde(default)]
    home: Option<String>,
    #[serde(default)]
    wait_s: u64,
}

/// `GET /v1/changes?cursor=...&home=...&wait_s=...`: answers with what changed
/// after `cursor` as soon as something did, or after `wait_s` seconds.
/// `reload` says to fetch the home instead: it was edited, or the cursor is
/// not known (the server restarted), and `home` isn't the current one either.
pub async fn get_changes(State(app): State<Arc<App>>, Query(q): Query<ChangesQuery>) -> Response {
    let live = &app.live;
    // Listen before the first look, so a change in between isn't missed.
    let mut wake = live.wake.subscribe();
    let started = Instant::now();
    let deadline = started + Duration::from_secs(q.wait_s).min(MAX_WAIT);
    let mut known = q.cursor.as_deref().and_then(|c| live.point(c));
    loop {
        let stopping = *wake.borrow_and_update();
        let look = live.since(known.unwrap_or(0));
        if known.is_none() || look.home {
            // A caller that has the current home (it made the edit itself) is
            // up to date. Read after the look, so nothing falls in between.
            let current = match &q.home {
                None => None,
                Some(_) => match app.db(|c| room_lights::load_home(c, true)).await {
                    Ok(h) => serde_json::to_vec(&h).ok().map(|b| crate::etag_of(&b)),
                    Err(e) => return internal(e),
                },
            };
            let has = q.home.as_deref().map(|h| h.trim_matches('"')).zip(current.as_deref().map(|c| c.trim_matches('"')));
            if !has.is_some_and(|(theirs, ours)| theirs == ours) {
                return answer(Changes { cursor: live.cursor(look.now), reload: true, ..Default::default() });
            }
            // Who is where isn't part of the home, nor are the look-alikes.
            let people = (look.people && known.is_some()).then(|| presence::now(&app));
            let duplicates = match duplicates(&app, look.duplicates && known.is_some()).await {
                Ok(d) => d,
                Err(e) => return internal(e),
            };
            known = Some(look.now);
            if people.is_some() || duplicates.is_some() {
                return answer(Changes { cursor: live.cursor(look.now), presence: people, duplicates, ..Default::default() });
            }
            continue;
        }

        let now = Instant::now();
        let over = stopping || now >= deadline;
        let sensors = !look.devices.is_empty() && !look.prompt;
        if look.people || look.duplicates || look.prompt || (sensors && (over || now >= started + SENSORS)) {
            if !over {
                tokio::time::sleep(GATHER).await;
            }
            let look = live.since(known.unwrap_or(0));
            if look.home {
                continue;
            }
            let ids = look.devices;
            let found = app
                .db(move |c| ids.iter().filter_map(|id| home::load_device(c, *id).transpose()).collect::<rusqlite::Result<Vec<_>>>())
                .await;
            let mut devices = match found {
                Ok(d) => d,
                Err(e) => return internal(e),
            };
            // Nobody sees a hidden device's state.
            devices.retain(|d| !d.hidden);
            devices.sort_by_key(|d| d.id);
            let duplicates = match duplicates(&app, look.duplicates).await {
                Ok(d) => d,
                Err(e) => return internal(e),
            };
            known = Some(look.now);
            if look.people || duplicates.is_some() || !devices.is_empty() {
                let people = look.people.then(|| presence::now(&app));
                return answer(Changes { cursor: live.cursor(look.now), devices, presence: people, duplicates, ..Default::default() });
            }
            continue;
        }
        if over {
            return answer(Changes { cursor: live.cursor(look.now), ..Default::default() });
        }
        let until = if sensors { deadline.min(started + SENSORS) } else { deadline };
        let _ = timeout_at(until, wake.changed()).await;
    }
}

/// The look-alikes to ask about, if `wanted`.
async fn duplicates(app: &App, wanted: bool) -> anyhow::Result<Option<Vec<Duplicate>>> {
    if !wanted {
        return Ok(None);
    }
    app.db(|c| edit::find_duplicates(c)).await.map(Some)
}

fn answer(c: Changes) -> Response {
    Json(c).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_sees_each_device_once_and_only_this_run() {
        let l = Live::default();
        l.note([(1, true), (2, false)]);
        let c = l.cursor(l.since(0).now);
        l.note([(2, false)]);
        l.note([(2, false)]);
        let at = l.point(&c).unwrap();
        let s = l.since(at);
        assert_eq!((s.devices, s.prompt, s.people, s.home), (vec![2], false, false, false));
        l.note([(2, true)]);
        assert!(l.since(at).prompt);
        assert_eq!(Live::default().point(&c), None, "another run");
        assert_eq!(l.point(&l.cursor(99)), None, "from the future");
        assert_eq!(l.point("nonsense"), None);
    }
}
