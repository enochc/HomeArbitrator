//! Room presence: who is in which room, from the BLE room scanners.
//!
//! The engine is in tracker.rs. This module is its HTTP side and its link to
//! Home Assistant:
//!
//! - Scanners report what they hear with `POST /v1/presence/report`. They
//!   reach Arbitrator through MeatHandler, which fronts it with TLS and passes
//!   their old `/api/voice/presence` route on, so no scanner needs changing.
//! - Phones register a name, and report motion, stairs, leaving home and
//!   their beacon being turned off.
//! - The app reads `GET /v1/presence` and corrects the room, renames or
//!   forgets a phone.
//! - A client that wants to know about a move at once holds
//!   `GET /v1/presence/watch` open; it answers when the room changes.
//! - Each room change is written to Home Assistant as
//!   `sensor.homevoice_room_<person>` and the house-wide "Current Room"
//!   sensor, for automations.
//! - While someone is placed in a room but no scanner has heard their phone
//!   for a while, Home Assistant's `person.*` states are checked every 30 s,
//!   and anyone it says left home is cleared.
//!
//! Only phone names (the `phones` table) and what the scanners hear in a
//! marked room (`room_marks`, with no phone or time) are saved, plus how the
//! scanners overlap ([health], likewise). Rooms and last
//! heard times are memory only, and reset on restart.

pub mod edges;
pub mod health;
pub mod marks;
pub mod options;
pub mod replay;
pub mod trace;
pub mod tracker;

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use arbitrator_api::{codes, EdgeTried, EdgeTry, PersonPresence, Presence, MarkedRoom, PresenceForget, PresenceMark, PresenceName, PresenceRoom, PresenceUnmark, RoomChange, RoomEdge, RoomFit, RoomSince, ScannerDismiss, ScannerLed, ScannerReading, ScannerStatus};
use arbitrator_core::{home, phones, room_marks};
use axum::{
    extract::{rejection::JsonRejection, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::watch;

use self::tracker::{floors_from_home, person_entity_id, PhoneWrite, Update};
use crate::{bad_body, error, internal, App};

/// Floors are read again from the database when a phone starts walking, at
/// most this often, so a room or floor edit counts from the next walk.
const FLOORS_EVERY: Duration = Duration::from_secs(10);
/// How often to check Home Assistant's `person.*` states while someone may
/// have left without their phone saying so.
const AWAY_CHECK_EVERY: Duration = Duration::from_secs(30);
/// How long `GET /v1/presence/watch` holds on without a change, at most.
/// Below MeatHandler's own limit on a forwarded request.
const MAX_WATCH: Duration = Duration::from_secs(60);

/// The engine plus what the HTTP side needs alongside it.
pub struct PresenceState {
    pub tracker: tracker::Presence,
    pub trace: trace::Trace,
    pub options: options::ScannerOptions,
    pub health: health::Health,
    floors_loaded: Mutex<Option<Instant>>,
    /// Held while one change is written to Home Assistant, so two changes
    /// can't interleave there.
    ha_writes: Mutex<()>,
    /// Bumped on every room change, to wake the held `watch` requests. `true`
    /// once the server is stopping, so they answer instead of delaying it.
    moves: watch::Sender<bool>,
}

impl PresenceState {
    pub fn new(entity_id: String, phones: Vec<phones::Phone>, options: options::ScannerOptions, health: health::Health) -> Self {
        let entity_id = if entity_id.trim().is_empty() { "sensor.homevoice_room".to_string() } else { entity_id };
        PresenceState { tracker: tracker::Presence::new(entity_id, phones), trace: Default::default(), options, health, floors_loaded: Mutex::new(None), ha_writes: Mutex::new(()), moves: watch::Sender::new(false) }
    }

    /// Answer every held `watch` request now, and any later one at once.
    pub fn release_watchers(&self) {
        self.moves.send_replace(true);
    }

    /// True (and marks the time) when the floors are due to be read again.
    fn floors_due(&self, now: Instant) -> bool {
        let mut at = self.floors_loaded.lock().unwrap_or_else(|p| p.into_inner());
        if at.is_some_and(|t| now.saturating_duration_since(t) < FLOORS_EVERY) {
            return false;
        }
        *at = Some(now);
        true
    }
}

/// Read every room's floor from the database into the engine.
pub async fn load_floors(app: &Arc<App>) {
    match app.db(|c| home::load_home(c, false)).await {
        Ok(h) => app.presence.tracker.set_floors(floors_from_home(&h)),
        Err(e) => tracing::warn!("presence: could not read room floors: {e:#}"),
    }
}

/// Save the name changes the engine queued.
async fn save_names(app: &Arc<App>) {
    let writes = app.presence.tracker.take_writes();
    if writes.is_empty() {
        return;
    }
    app.live.note_people();
    let now = arbitrator_core::now();
    let out = app
        .db(move |c| {
            for w in &writes {
                match w {
                    PhoneWrite::Save(p) => phones::save(c, p, now)?,
                    PhoneWrite::Remove(b) => {
                        phones::remove(c, b)?;
                    }
                }
            }
            Ok(())
        })
        .await;
    if let Err(e) = out {
        tracing::warn!("presence: could not save phone names: {e:#}");
    }
}

// ---------- What the app reads and corrects ----------

/// Who is where right now.
pub fn now(app: &App) -> Presence {
    let mut p = parse(&app.presence.tracker.people());
    for s in &mut p.scanners {
        s.led = app.presence.options.led(&s.room);
    }
    p.troubles = app.presence.health.troubles_at(Instant::now());
    p.edges = app.presence.tracker.room_edges();
    p
}

#[derive(Debug, Deserialize)]
pub struct PresenceQuery {
    /// Say how each phone's room is being decided (`why=1`).
    #[serde(default)]
    why: u8,
}

pub async fn get_presence(State(app): State<Arc<App>>, Query(q): Query<PresenceQuery>) -> Response {
    let mut p = now(&app);
    if q.why == 1 {
        for person in &mut p.people {
            person.choice = app.presence.tracker.choice_at(&person.beacon, Instant::now());
        }
    }
    Json(p).into_response()
}

#[derive(Debug, Deserialize)]
pub struct PhoneQuery {
    #[serde(default)]
    beacon: Option<String>,
    #[serde(default)]
    person: Option<String>,
}

/// `GET /v1/presence/phone?beacon=...[&person=...]`: one phone's room, its
/// scanner readings and who else is where, in the shape MeatHandler's
/// `GET /api/voice/presence` had, for the older phone app. `person` also
/// registers the name.
pub async fn get_phone(State(app): State<Arc<App>>, Query(q): Query<PhoneQuery>) -> Response {
    let beacon = q.beacon.as_deref().map(str::trim).filter(|b| !b.is_empty());
    if let (Some(b), Some(p)) = (beacon, q.person.as_deref().map(str::trim).filter(|p| !p.is_empty() && p.len() <= 60)) {
        if let Some(upd) = app.presence.tracker.register_person(b, p) {
            save_names(&app).await;
            if upd.room.is_some() && upd.person.is_some() {
                announce(&app, upd);
            }
        }
    }
    Json(app.presence.tracker.snapshot(beacon)).into_response()
}

#[derive(Debug, Deserialize)]
pub struct WatchQuery {
    beacon: String,
    /// The room the caller last knew; empty for none. Left out: answer now.
    #[serde(default)]
    room: Option<String>,
    #[serde(default)]
    wait_s: u64,
}

/// `GET /v1/presence/watch?beacon=...&room=...&wait_s=...`: answers
/// `{"room": ...}` as soon as the phone's room is not `room`, or after
/// `wait_s` seconds with the room unchanged.
pub async fn get_watch(State(app): State<Arc<App>>, Query(q): Query<WatchQuery>) -> Response {
    if q.beacon.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    // Listen before the first look, so a change in between isn't missed.
    let mut moves = app.presence.moves.subscribe();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(q.wait_s).min(MAX_WATCH);
    loop {
        let stopping = *moves.borrow_and_update();
        let room = app.presence.tracker.announced_room(&q.beacon);
        let moved = q.room.as_deref().is_none_or(|known| known.trim() != room.as_deref().unwrap_or(""));
        if moved || stopping || !matches!(tokio::time::timeout_at(deadline, moves.changed()).await, Ok(Ok(()))) {
            return Json(json!({ "room": room })).into_response();
        }
    }
}

/// `POST /v1/presence/room {beacon, room}`: "I'm here". Puts the person in
/// the room now, whatever the scanners say, and counts stairs from there.
/// Answers `204`.
pub async fn post_room(State(app): State<Arc<App>>, body: Result<Json<PresenceRoom>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.beacon.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    let Some(upd) = app.presence.tracker.set_room_at(&req.beacon, &req.room, Instant::now()) else {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    };
    if upd.changed {
        tracing::info!(beacon = %upd.beacon, person = ?upd.person, room = ?upd.room, "presence: room set by hand");
        app.presence.trace.add(json!({ "e": "room", "beacon": upd.beacon, "room": upd.room, "why": "by hand" }));
        announce(&app, upd);
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /v1/presence/mark {room, beacon}`: someone walked into `room` just
/// now. What the scanners hear of `beacon` in the next [marks::LISTEN_FOR] is
/// saved, to recognise the room by. It moves nobody.
///
/// It also puts the last and next 10 minutes in the log (see [trace]), to see
/// how long presence took to notice; without a `beacon` that is all it does.
/// Answers `204`, or `404` for a phone no scanner has heard.
pub async fn post_mark(State(app): State<Arc<App>>, body: Result<Json<PresenceMark>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let room = req.room.trim();
    if room.is_empty() || room.len() > 60 {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    let tracker = &app.presence.tracker;
    app.presence.trace.mark(json!(tracker.floors()), room);
    app.presence.trace.add(json!({ "e": "edges", "edges": tracker.edges().list() }));
    app.presence.trace.add(json!({ "e": "marks", "marks": tracker.marks().iter().map(mark_json).collect::<Vec<_>>() }));
    if let Some(beacon) = req.beacon.filter(|b| !b.trim().is_empty()) {
        if !tracker.start_mark_at(&beacon, room, Instant::now()) {
            return error(StatusCode::NOT_FOUND, codes::NOT_FOUND);
        }
        finish_mark_later(app.clone(), beacon);
    }
    StatusCode::NO_CONTENT.into_response()
}

fn mark_json(m: &room_marks::RoomMark) -> Value {
    json!({ "room": m.room, "levels": m.levels })
}

/// Save the mark being made with `beacon` once it has listened long enough. A
/// newer mark with the same phone replaces it, and then this finds nothing.
fn finish_mark_later(app: Arc<App>, beacon: String) {
    tokio::spawn(async move {
        tokio::time::sleep(marks::LISTEN_FOR + Duration::from_millis(50)).await;
        if let Some(mark) = app.presence.tracker.finish_mark_at(&beacon, Instant::now()) {
            tracing::info!(room = %mark.room, levels = ?mark.levels, "presence: room marked");
            app.presence.trace.add(json!({ "e": "saved", "mark": mark_json(&mark) }));
            save_marks(&app).await;
        } else {
            tracing::info!("presence: room mark not saved, too few reports or replaced by a newer one");
        }
    });
}

async fn save_marks(app: &Arc<App>) {
    // Read once the database is ours, so the newest set is saved last.
    let a = app.clone();
    if let Err(e) = app.db(move |c| room_marks::replace(c, &a.presence.tracker.marks())).await {
        tracing::warn!("presence: could not save room marks: {e:#}");
    }
}

/// `POST /v1/presence/unmark {room}`: forget what was saved for `room`, such
/// as after its scanner was moved. Answers `204`.
pub async fn post_unmark(State(app): State<Arc<App>>, body: Result<Json<PresenceUnmark>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.room.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    if app.presence.tracker.forget_marks(&req.room) {
        tracing::info!(room = %req.room.trim(), "presence: marks forgotten");
        save_marks(&app).await;
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /v1/presence/scanner {room, led}`: switch a scanner's light. It gets
/// the news in the answer to its next report. Answers `204`, or `404` when no
/// scanner in that room has a light to switch.
pub async fn post_scanner(State(app): State<Arc<App>>, body: Result<Json<ScannerLed>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if app.presence.options.led(&req.room).is_none() {
        return error(StatusCode::NOT_FOUND, codes::NOT_FOUND);
    }
    let (room, now) = (req.room.clone(), arbitrator_core::now());
    if let Err(e) = app.db(move |c| options::save_led(c, &room, req.led, now)).await {
        return internal(e);
    }
    app.presence.options.pick_led(&req.room, req.led);
    app.live.note_people();
    tracing::info!(room = %req.room.trim(), led = req.led, "presence: scanner light switched");
    StatusCode::NO_CONTENT.into_response()
}

/// The status and code for an edge that can't be set, if so.
fn edge_problem(app: &App, e: &RoomEdge) -> Option<Response> {
    if !e.db.is_finite() || e.db.abs() > arbitrator_api::MAX_EDGE_DB {
        return Some(error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST));
    }
    let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
    let pair = |x: &RoomEdge| same(&x.room, &e.room) && same(&x.next_to, &e.next_to) || same(&x.room, &e.next_to) && same(&x.next_to, &e.room);
    let known = app.presence.tracker.room_edges().iter().any(pair);
    (!known).then(|| error(StatusCode::NOT_FOUND, codes::NOT_FOUND))
}

/// `POST /v1/presence/edge {room, next_to, db}`: move the line between two
/// rooms (see [edges]). Answers `204`, or `404` when the two aren't rooms on the
/// same floor with a scanner that has reported.
pub async fn post_edge(State(app): State<Arc<App>>, body: Result<Json<RoomEdge>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if let Some(res) = edge_problem(&app, &req) {
        return res;
    }
    tracing::info!(room = %req.room, next_to = %req.next_to, db = req.db, "presence: room edge set");
    let (edge, now) = (req.clone(), arbitrator_core::now());
    // Saved first, so what is in use is never gone after a restart.
    let saved = app
        .db(move |c| {
            let mut edges = edges::Edges::load(c)?;
            edges.set(&edge);
            edges.save(c, now)
        })
        .await;
    if let Err(e) = saved {
        return internal(e);
    }
    app.presence.tracker.set_edge(&req);
    app.live.note_people();
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /v1/presence/edge/try {beacon, edge}`: the rooms the last minutes
/// would have given that phone, with the edges as saved and with this one.
pub async fn post_edge_try(State(app): State<Arc<App>>, body: Result<Json<EdgeTry>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if let Some(res) = edge_problem(&app, &req.edge) {
        return res;
    }
    // Thousands of reports, twice: not on the thread that answers requests.
    match tokio::task::spawn_blocking(move || try_edge(&app, &req)).await {
        Ok(tried) => Json(tried).into_response(),
        Err(e) => internal(e),
    }
}

fn try_edge(app: &App, req: &EdgeTry) -> EdgeTried {
    let tracker = &app.presence.tracker;
    let beacon = tracker::norm_beacon(&req.beacon);
    let mut events = app.presence.trace.recent(&beacon);
    let Some(first) = events.first().map(replay::at) else { return EdgeTried::default() };
    // How it moved before that isn't known: most likely not at all.
    if tracker.knows_motion(&beacon) {
        events.insert(0, json!({ "e": "motion", "t": first, "beacon": beacon, "moving": false }));
    }
    let end = trace::now_ms();
    let rooms = |edges: edges::Edges| {
        let p = tracker::Presence::new(String::new(), Vec::new());
        p.set_floors(tracker.floors());
        p.set_edges(edges);
        let moves = replay::run(&p, &events).into_iter().filter(|m| m.beacon == beacon);
        moves.map(|m| RoomSince { room: m.room, ago_s: end.saturating_sub(m.t) / 1000 }).collect()
    };
    let mut edges = tracker.edges();
    let saved = rooms(edges.clone());
    edges.set(&req.edge);
    EdgeTried { saved, tried: rooms(edges) }
}

/// `POST /v1/presence/scanner/dismiss {room}`: stop warning about a scanner,
/// such as one unplugged on purpose. Answers `204`, or `404` when nothing was
/// wrong with it.
pub async fn post_scanner_dismiss(State(app): State<Arc<App>>, body: Result<Json<ScannerDismiss>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if !app.presence.health.dismiss_at(&req.room, Instant::now()) {
        return error(StatusCode::NOT_FOUND, codes::NOT_FOUND);
    }
    tracing::info!(room = %req.room, "presence: scanner warning dismissed");
    app.live.note_people();
    save_health(&app).await;
    StatusCode::NO_CONTENT.into_response()
}

async fn save_health(app: &Arc<App>) {
    // Read once the database is ours, so the newest is saved last.
    let (a, now) = (app.clone(), arbitrator_core::now());
    if let Err(e) = app.db(move |c| a.presence.health.save(c, now)).await {
        tracing::warn!("presence: could not save how the scanners overlap: {e:#}");
    }
}

/// Watch for scanners that went quiet or keep dropping out (see [health]).
fn check_scanners(app: &Arc<App>, room: &str, beacon: &str, dbm: f64) {
    let out = app.presence.health.heard_at(room, beacon, dbm, Instant::now());
    if out.changed {
        let troubles = app.presence.health.troubles_at(Instant::now());
        tracing::warn!(?troubles, "presence: scanners with a problem changed");
        app.live.note_people();
    }
    if out.save {
        let app = app.clone();
        tokio::spawn(async move { save_health(&app).await });
    }
}

/// `POST /v1/presence/forget {beacon}`: drop a stale phone and its saved
/// name. Answers `204`.
pub async fn post_forget(State(app): State<Arc<App>>, body: Result<Json<PresenceForget>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.beacon.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    if app.presence.tracker.forget(&req.beacon) {
        tracing::info!(beacon = %tracker::norm_beacon(&req.beacon), "presence: phone forgotten");
        save_names(&app).await;
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /v1/presence/name {beacon, name}`: rename a phone by hand. The name
/// sticks over the one the phone registers; an empty name hands naming back
/// to the phone. Answers `204`, or `404` for a phone that isn't known.
pub async fn post_name(State(app): State<Arc<App>>, body: Result<Json<PresenceName>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.beacon.trim().is_empty() || req.name.trim().chars().count() > 40 {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    if !app.presence.tracker.set_name(&req.beacon, &req.name) {
        return error(StatusCode::NOT_FOUND, codes::NOT_FOUND);
    }
    tracing::info!(beacon = %tracker::norm_beacon(&req.beacon), name = %req.name.trim(), "presence: phone renamed by hand");
    save_names(&app).await;
    StatusCode::NO_CONTENT.into_response()
}

// ---------- Scanner reports ----------

#[derive(Debug, Deserialize)]
pub struct ScannerReport {
    room: String,
    rssi: f64,
    #[serde(default)]
    beacon: String,
    /// Added to `rssi`, to even out scanners that hear louder or quieter.
    #[serde(default)]
    offset: f64,
    /// Its own setting for its light, from a scanner that has one to switch.
    #[serde(default)]
    led: Option<bool>,
}

/// `POST /v1/presence/report {room, beacon, rssi, offset, led}`: a scanner in
/// `room` heard a phone. Answers the phone's room as it stands now, and `led`
/// when the app picked whether that scanner's light blinks.
pub async fn post_report(State(app): State<Arc<App>>, body: Result<Json<ScannerReport>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let room = req.room.trim();
    let sane = |x: f64| x.is_finite() && x.abs() <= 200.0;
    if room.is_empty() || room.len() > 60 || req.beacon.trim().is_empty() || !sane(req.rssi) || !sane(req.offset) {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    let was = app.presence.tracker.announced_room(&req.beacon);
    let upd = app.presence.tracker.record_at(&req.beacon, room, req.rssi, req.offset, Instant::now());
    app.presence.trace.add(json!({ "e": "report", "beacon": upd.beacon, "room": room, "rssi": req.rssi, "offset": req.offset, "was": was }));
    check_scanners(&app, room, &upd.beacon, req.rssi + req.offset);
    let led = app.presence.options.reported(room, req.led);
    let mut resp = json!({
        "ok": true,
        "beacon": upd.beacon,
        "person": upd.person,
        "room": upd.room,
        "changed": upd.changed,
    });
    if let Some(on) = led {
        resp["led"] = json!(on);
    }
    if upd.changed {
        room_changed(&app, upd);
    }
    Json(resp).into_response()
}

/// Announce the room if it is another one now, without a new report.
fn look_again(app: &Arc<App>, beacon: &str) {
    if let Some(upd) = app.presence.tracker.recheck_at(beacon, Instant::now()).filter(|u| u.changed) {
        room_changed(app, upd);
    }
}

fn room_changed(app: &Arc<App>, upd: Update) {
    tracing::info!(beacon = %upd.beacon, person = ?upd.person, room = ?upd.room, scanners = ?upd.scanners, why = %app.presence.tracker.why(&upd.beacon), "presence: room changed");
    trace_room(app, &upd);
    recheck_later(app.clone(), upd.beacon.clone());
    announce(app, upd);
}

fn trace_room(app: &App, upd: &Update) {
    app.presence.trace.add(json!({ "e": "room", "beacon": upd.beacon, "room": upd.room, "why": app.presence.tracker.why(&upd.beacon) }));
}

/// After a room change, look again once [tracker::MIN_STAY] is over: a move
/// it held back goes through then, even if no scanner reports again.
fn recheck_later(app: Arc<App>, beacon: String) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(tracker::MIN_STAY + Duration::from_millis(50)).await;
            match app.presence.tracker.recheck_at(&beacon, Instant::now()) {
                Some(upd) if upd.changed => {
                    tracing::info!(beacon = %upd.beacon, person = ?upd.person, room = ?upd.room, scanners = ?upd.scanners, why = %app.presence.tracker.why(&upd.beacon), "presence: room changed");
                    trace_room(&app, &upd);
                    announce(&app, upd);
                }
                _ => return,
            }
        }
    });
}

// ---------- The phone's own reports ----------
//
// The app on the phone advertises a BLE beacon and watches its motion and
// stairs. Each answers `204`.

#[derive(Debug, Deserialize)]
pub struct PhoneRegister {
    beacon: String,
    /// Empty: the phone has no name to give (a name set by hand stays).
    #[serde(default)]
    person: String,
}

#[derive(Debug, Deserialize)]
pub struct PhoneMotion {
    beacon: String,
    /// `None` when the phone can't tell (no permission or no sensor).
    #[serde(default)]
    moving: Option<bool>,
    /// Metres climbed (negative: down) since the phone started walking, from
    /// the barometer.
    #[serde(default)]
    climb_m: Option<f64>,
    /// For the log: what made the phone say so ("step"), and how old that
    /// sensor reading was.
    #[serde(default)]
    why: Option<String>,
    #[serde(default)]
    lag_ms: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct PhoneAway {
    beacon: String,
}

/// `POST /v1/presence/register {beacon, person}`: this phone's beacon is this person.
pub async fn post_register(State(app): State<Arc<App>>, body: Result<Json<PhoneRegister>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let (beacon, person) = (req.beacon.trim(), req.person.trim());
    if beacon.is_empty() || person.len() > 60 {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    if let Some(upd) = app.presence.tracker.register_person(beacon, person) {
        save_names(&app).await;
        if upd.room.is_some() && upd.person.is_some() {
            announce(&app, upd);
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /v1/presence/motion {beacon, moving, climb_m}`: the phone started or
/// stopped moving, or climbed stairs. Sent on changes, plus about once a
/// minute while walking.
pub async fn post_motion(State(app): State<Arc<App>>, body: Result<Json<PhoneMotion>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.beacon.trim().is_empty() || req.climb_m.is_some_and(|c| !c.is_finite() || c.abs() > 100.0) {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    let now = Instant::now();
    let beacon = tracker::norm_beacon(&req.beacon);
    let why: Option<String> = req.why.map(|w| w.chars().take(40).collect());
    if app.presence.tracker.set_motion_at(&req.beacon, req.moving, req.climb_m, now) {
        tracing::info!(%beacon, moving = ?req.moving, climb_m = ?req.climb_m, ?why, lag_ms = ?req.lag_ms, "presence: motion");
    }
    app.presence.trace.add(json!({ "e": "motion", "beacon": beacon, "moving": req.moving, "climb_m": req.climb_m, "why": why, "lag_ms": req.lag_ms }));
    if req.moving == Some(true) && app.presence.floors_due(now) {
        // A walk starts from the floors as they are in the database now.
        load_floors(&app).await;
    }
    // Stairs change the room as soon as they are sure, not when a scanner next
    // hears the phone.
    if req.climb_m.is_some() {
        look_again(&app, &beacon);
        let app = app.clone();
        tokio::spawn(async move {
            tokio::time::sleep(tracker::FLIGHT_FOR + Duration::from_millis(50)).await;
            look_again(&app, &beacon);
        });
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /v1/presence/away {beacon}`: the phone left home Wi-Fi.
pub async fn post_away(State(app): State<Arc<App>>, body: Result<Json<PhoneAway>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.beacon.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    let upd = app.presence.tracker.mark_away(&req.beacon);
    if upd.changed {
        tracing::info!(beacon = %upd.beacon, person = ?upd.person, "presence: left home Wi-Fi, away");
        announce(&app, upd);
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /v1/presence/off {beacon}`: the phone's beacon or Bluetooth was turned
/// off, so nobody can tell where it is. It stops counting in any room, but
/// not as someone leaving: see [`UNKNOWN`].
pub async fn post_off(State(app): State<Arc<App>>, body: Result<Json<PhoneAway>, JsonRejection>) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    if req.beacon.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    let upd = app.presence.tracker.beacon_off_at(&req.beacon, Instant::now());
    if upd.changed {
        tracing::info!(beacon = %upd.beacon, person = ?upd.person, "presence: beacon turned off, in no room");
        announce(&app, upd);
    }
    StatusCode::NO_CONTENT.into_response()
}

// ---------- Telling others ----------

/// What the room sensors say in Home Assistant for a phone whose beacon was
/// turned off. Its person may still be sitting there, so rules for leaving a
/// room skip a change to this. "away" is someone who really left.
pub const UNKNOWN: &str = "unknown";


/// Pass a room change on: to whoever holds a `watch` request, then to Home
/// Assistant.
fn announce(app: &Arc<App>, upd: Update) {
    // Wakes the watchers without touching the value.
    app.presence.moves.send_modify(|_| {});
    app.live.note_people();
    push_to_ha(app, upd);
}

/// Write a room change to Home Assistant: the house-wide "Current Room"
/// sensor, then the person's own (when the phone has a name). Runs in the
/// background; a failure is only logged.
///
/// The order matters. Automations trigger on the person's sensor and their
/// "nobody is in the room" conditions read `occupants` on the house-wide one,
/// so `occupants` has to be current before the trigger fires.
fn push_to_ha(app: &Arc<App>, upd: Update) {
    if app.voice.config().ha.is_none() {
        return;
    }
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let v = &app.voice;
        let tracker = &app.presence.tracker;
        let _one_at_a_time = app.presence.ha_writes.lock().unwrap_or_else(|p| p.into_inner());
        // Read under the lock, not when the change happened: whichever write
        // comes last then leaves Home Assistant with the newest picture.
        let state = tracker
            .announced_room(&upd.beacon)
            .unwrap_or_else(|| if tracker.is_off(&upd.beacon) { UNKNOWN } else { "away" }.to_string());
        let occupants = tracker.occupants_now();
        let occupied = !upd.others_in_room.is_empty();
        let house = tracker.entity_id().to_string();
        let body = json!({
            "state": state,
            "attributes": {
                "friendly_name": "Current Room",
                "icon": "mdi:floor-plan",
                "person": upd.person,
                "beacon": upd.beacon,
                "room_already_occupied": occupied,
                "others_in_room": upd.others_in_room,
                "scanners": upd.scanners,
                "occupants": occupants,
            }
        });
        let started = Instant::now();
        let told = crate::voice::ha(v, "POST", &format!("/api/states/{house}"), Some(&body));
        app.presence.trace.add(json!({ "e": "ha", "room": state, "ms": started.elapsed().as_millis() as u64 }));
        match told {
            Ok((s, _)) if (200..300).contains(&s) => {}
            Ok((s, _)) => tracing::warn!(status = s, "presence: Home Assistant refused {house}"),
            Err(e) => tracing::warn!("presence: Home Assistant {house}: {e:#}"),
        }
        if let Some(person) = &upd.person {
            let entity = person_entity_id(person);
            let body = json!({
                "state": state,
                "attributes": {
                    "friendly_name": format!("{person} Room"),
                    "icon": "mdi:account-location",
                    "beacon": upd.beacon,
                    "room_already_occupied": occupied,
                    "others_in_room": upd.others_in_room,
                    "scanners": upd.scanners,
                }
            });
            match crate::voice::ha(v, "POST", &format!("/api/states/{entity}"), Some(&body)) {
                Ok((s, _)) if (200..300).contains(&s) => {}
                Ok((s, _)) => tracing::warn!(status = s, "presence: Home Assistant refused {entity}"),
                Err(e) => tracing::warn!("presence: Home Assistant {entity}: {e:#}"),
            }
        }
    });
}

/// Every `person.*` entity in the shape of `/api/states`, without the rest
/// of the house's states.
const PERSONS_TEMPLATE: &str = "[{% for s in states.person %}{\"entity_id\": {{ s.entity_id | tojson }}, \
\"state\": {{ s.state | tojson }}, \"attributes\": {\"friendly_name\": {{ s.name | tojson }}}}\
{% if not loop.last %},{% endif %}{% endfor %}]";

/// Start the background check of Home Assistant's `person.*` states. It
/// only asks while someone is in a room with a quiet phone.
pub fn spawn_away_check(app: Arc<App>) {
    if app.voice.config().ha.is_none() {
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(AWAY_CHECK_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if !app.presence.tracker.needs_ha_person_check(Instant::now()) {
                continue;
            }
            let a = app.clone();
            let states = tokio::task::spawn_blocking(move || {
                let tpl = json!({ "template": PERSONS_TEMPLATE });
                match crate::voice::ha(&a.voice, "POST", "/api/template", Some(&tpl)) {
                    Ok((200, body)) => serde_json::from_str::<Value>(body.trim()).ok(),
                    Ok((status, _)) => {
                        tracing::warn!(status, "presence: Home Assistant refused the person states");
                        None
                    }
                    Err(e) => {
                        tracing::warn!("presence: person states: {e:#}");
                        None
                    }
                }
            })
            .await
            .ok()
            .flatten();
            let Some(states) = states else { continue };
            for upd in app.presence.tracker.apply_ha_states(&states, Instant::now()) {
                tracing::info!(beacon = %upd.beacon, person = ?upd.person, "presence: Home Assistant says they left home, away");
                announce(&app, upd);
            }
        }
    });
}

/// The room a phone is in now, for voice commands that came without one.
pub fn room_for(app: &App, beacon: &str) -> Option<String> {
    let b = beacon.trim();
    if b.is_empty() {
        return None;
    }
    app.presence.tracker.room_for(Some(b))
}

/// The engine's people list, `{"people": [...]}`, as the API's [Presence].
/// A one-phone snapshot also works: its `occupants` map (name to room) still
/// says who is where, just without scanner readings.
pub fn parse(v: &Value) -> Presence {
    if let Some(list) = v.get("people").and_then(Value::as_array) {
        let people = list
            .iter()
            .map(|p| PersonPresence {
                beacon: str_of(p, "beacon").unwrap_or_default(),
                name: str_of(p, "person"),
                room: str_of(p, "room"),
                last_heard_s: p.get("last_heard_s").and_then(Value::as_u64),
                scanners: p
                    .get("scanners")
                    .and_then(Value::as_array)
                    .map(|s| {
                        s.iter()
                            .filter_map(|r| {
                                Some(ScannerReading {
                                    room: str_of(r, "room")?,
                                    rssi: r.get("rssi").and_then(Value::as_f64)?,
                                    age_s: r.get("age_s").and_then(Value::as_u64).unwrap_or(0),
                                    fresh: r.get("fresh").and_then(Value::as_bool).unwrap_or(false),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                marking: str_of(p, "marking"),
                mark_failed: p.get("mark_failed").and_then(Value::as_bool).unwrap_or(false),
                fits: p.get("fits").and_then(|f| Vec::<RoomFit>::deserialize(f).ok()).unwrap_or_default(),
                choice: None,
            })
            .collect();
        let list = |key: &str| v.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        let scanners = list("scanners")
            .iter()
            .filter_map(|s| {
                Some(ScannerStatus {
                    room: str_of(s, "room")?,
                    last_report_s: s.get("last_report_s").and_then(Value::as_u64).unwrap_or(0),
                    reports: s.get("reports").and_then(Value::as_u64).unwrap_or(0),
                    beacon: str_of(s, "beacon").unwrap_or_default(),
                    name: str_of(s, "person"),
                    rssi: s.get("rssi").and_then(Value::as_f64).unwrap_or(0.0),
                    led: None,
                })
            })
            .collect();
        let changes = list("changes")
            .iter()
            .map(|c| RoomChange {
                ago_s: c.get("ago_s").and_then(Value::as_u64).unwrap_or(0),
                beacon: str_of(c, "beacon").unwrap_or_default(),
                name: str_of(c, "person"),
                from: str_of(c, "from"),
                to: str_of(c, "to"),
            })
            .collect();
        let marks = v.get("marks").and_then(|m| Vec::<MarkedRoom>::deserialize(m).ok()).unwrap_or_default();
        return Presence { people, scanners, changes, marks, ..Default::default() };
    }
    let mut people: Vec<PersonPresence> = v
        .get("occupants")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .map(|(name, room)| PersonPresence {
                    name: Some(name.clone()),
                    room: room.as_str().map(str::to_string),
                    ..Default::default()
                })
                .collect()
        })
        .unwrap_or_default();
    people.sort_by(|a, b| a.name.cmp(&b.name));
    Presence { people, ..Default::default() }
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_every_phone_with_scanners() {
        let v = json!({ "people": [
            { "beacon": "1111-2222", "person": "Enoch", "room": "Office", "last_heard_s": 3,
              "scanners": [ { "room": "Office", "rssi": -54.0, "age_s": 3, "fresh": true },
                            { "room": "Loft", "rssi": -81.5, "age_s": 50, "fresh": false } ] },
            { "beacon": "3333-4444", "person": null, "room": null, "last_heard_s": null, "scanners": [] }
        ],
          "scanners": [ { "room": "Office", "last_report_s": 3, "reports": 120, "beacon": "1111-2222", "person": "Enoch", "rssi": -54.0 } ],
          "changes": [ { "ago_s": 60, "beacon": "1111-2222", "person": "Enoch", "from": "Family Room", "to": "Office" },
                       { "ago_s": 900, "beacon": "1111-2222", "person": "Enoch", "from": "Office", "to": null } ]
        });
        let p = parse(&v);
        assert_eq!(p.people.len(), 2);
        assert_eq!(p.people[0].name.as_deref(), Some("Enoch"));
        assert_eq!(p.people[0].scanners[1].room, "Loft");
        assert!(!p.people[0].scanners[1].fresh);
        assert_eq!(p.people[1].name, None);
        assert_eq!(p.people[1].room, None);
        assert_eq!(p.scanners[0].reports, 120);
        assert_eq!(p.scanners[0].name.as_deref(), Some("Enoch"));
        assert_eq!(p.changes[0].to.as_deref(), Some("Office"));
        assert_eq!(p.changes[1].to, None);
    }

    #[test]
    fn older_meathandler_still_says_who_is_where() {
        let v = json!({ "room": "Office", "beacon": "1111-2222", "occupants": { "Sarah": "Kitchen", "Enoch": "Office" } });
        let p = parse(&v);
        let names: Vec<_> = p.people.iter().map(|x| (x.name.clone().unwrap(), x.room.clone().unwrap())).collect();
        assert_eq!(names, vec![("Enoch".into(), "Office".into()), ("Sarah".into(), "Kitchen".into())]);
        assert!(p.people[0].scanners.is_empty());
    }
}
