//! The Arbitrator HTTP service. `main.rs` wires configuration to [`App`] and
//! [`router`]; everything here is testable without a socket.
//!
//! Live state: connectors that support push keep a subscription open and
//! their changes are written as they arrive (push.rs). Discovery runs at start
//! and on `POST /v1/refresh`, which is also how new devices arrive. Nothing
//! polls. An app on screen holds a request open that answers with what changed
//! (live.rs); a closed one gets nothing.

pub mod alexa;
pub mod automations;
pub mod config;
pub mod layout;
mod join;
pub mod live;
pub mod presence;
pub mod push;
pub mod room_lights;
pub mod voice;

use std::sync::{Arc, Mutex};

use arbitrator_api::{
    codes, ActionRequest, ApiError, Device, DevicePair, DevicePatch, Facts, FloorPatch, HousePatch, MergeRequest,
    RefreshReport, RoomPatch,
    SourceReport,
};
use arbitrator_connectors::{Connector, ConnectorError};
use arbitrator_core::{clients, edit, home, house, sync, Action, Outcome};
use axum::{
    extract::{rejection::JsonRejection, Path, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post, put},
    Json, Router,
};
use rusqlite::Connection;
use sha2::{Digest, Sha256};

pub struct App {
    db: Arc<Mutex<Connection>>,
    connectors: Vec<Arc<dyn Connector>>,
    refreshing: tokio::sync::Mutex<()>,
    event_days: i64,
    voice: voice::Voice,
    presence: presence::PresenceState,
    /// Per device, which hold-to-dim is running (see [`DIM_SAFETY_STOP`]).
    dimming: std::sync::Mutex<std::collections::HashMap<i64, u64>>,
    /// Told whenever pushed changes were saved, for actions waiting for theirs.
    state_saved: tokio::sync::Notify,
    /// What changed when, for apps that are open.
    live: live::Live,
    /// Codes that let a new device in.
    join: join::Codes,
    /// Who was welcomed on a TV lately.
    welcomed: automations::welcome::Welcomed,
    /// Sources that have finished at least one successful discovery.
    synced_sources: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl App {
    /// Takes an opened, migrated connection and registers every connector as a source.
    pub fn new(
        conn: Connection,
        connectors: Vec<Arc<dyn Connector>>,
        event_days: i64,
        voice: voice::VoiceConfig,
    ) -> anyhow::Result<Arc<Self>> {
        for c in &connectors {
            sync::ensure_source(&conn, c.id(), c.kind())?;
        }
        let phones = arbitrator_core::phones::list(&conn)?;
        let presence = presence::PresenceState::new(voice.presence_entity.clone(), phones, presence::options::ScannerOptions::load(&conn)?, presence::health::Health::load(&conn)?);
        presence.tracker.set_edges(presence::edges::Edges::load(&conn)?);
        presence.tracker.set_marks(arbitrator_core::room_marks::list(&conn)?);
        Ok(Arc::new(App {
            db: Arc::new(Mutex::new(conn)),
            connectors,
            refreshing: tokio::sync::Mutex::new(()),
            event_days,
            voice: voice::Voice::new(voice),
            presence,
            dimming: Default::default(),
            state_saved: Default::default(),
            live: Default::default(),
            join: Default::default(),
            welcomed: Default::default(),
            synced_sources: Default::default(),
        }))
    }

    pub(crate) fn has_synced(&self, source: &str) -> bool {
        self.synced_sources.lock().unwrap_or_else(|p| p.into_inner()).contains(source)
    }

    pub fn voice_config(&self) -> &voice::VoiceConfig {
        self.voice.config()
    }

    /// The server is stopping: answer the held requests now.
    pub fn release_watchers(&self) {
        self.live.release();
        self.presence.release_watchers();
    }

    /// Run `f` against the database on a blocking thread.
    pub async fn db<T, F>(&self, f: F) -> anyhow::Result<T>
    where
        F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let db = self.db.clone();
        let out = tokio::task::spawn_blocking(move || {
            let mut conn = db.lock().unwrap_or_else(|p| p.into_inner());
            f(&mut conn)
        })
        .await?;
        Ok(out?)
    }

    /// Whether an entity is saved as `value` ("on", "off") by a source that
    /// reports every change. Without push, a saved state may be long out of
    /// date.
    pub(crate) fn is_already(&self, e: &arbitrator_api::Entity, value: &str) -> bool {
        e.state.as_ref().is_some_and(|s| s.value == value)
            && self.connectors.iter().any(|c| c.id() == e.source && c.push().is_some())
    }

    /// Carry out several actions together, each named with its source's id. A
    /// source gets all of its own at once, so they act at the same time. One
    /// result per action, in order.
    pub(crate) async fn execute_all(&self, actions: &[(&str, Action)]) -> Vec<Result<Outcome, ConnectorError>> {
        let mut results: Vec<_> =
            actions.iter().map(|(source, _)| Err(ConnectorError::Unreachable(format!("no connector {source}")))).collect();
        for c in &self.connectors {
            let mine = actions.iter().enumerate().filter(|(_, (source, _))| *source == c.id());
            let (places, mine): (Vec<usize>, Vec<Action>) = mine.map(|(n, (_, a))| (n, a.clone())).unzip();
            if !mine.is_empty() {
                for (n, answer) in places.into_iter().zip(c.execute_all(&mine).await) {
                    results[n] = answer;
                }
            }
        }
        results
    }

    /// Re-run discovery on every source. `None` if a refresh is already running.
    pub async fn refresh(&self) -> Option<RefreshReport> {
        let _guard = self.refreshing.try_lock().ok()?;
        let before = live::whole_home(self).await;
        let mut sources = Vec::new();
        for c in &self.connectors {
            let id = c.id().to_string();
            let report = match c.discover().await {
                Ok(found) => {
                    let sid = id.clone();
                    let now = arbitrator_core::now();
                    match self.db(move |conn| sync::apply_discovery(conn, &sid, &found, now)).await {
                        Ok(r) => {
                            tracing::info!(
                                source = %id,
                                rooms_added = r.rooms_added,
                                devices_added = r.devices_added,
                                entities_added = r.entities_added,
                                entities_removed = r.entities_removed,
                                states_changed = r.states_changed,
                                "sync done"
                            );
                            self.synced_sources.lock().unwrap_or_else(|p| p.into_inner()).insert(id.clone());
                            r
                        }
                        Err(e) => {
                            tracing::error!(source = %id, "sync could not be saved: {e:#}");
                            failed(&id, codes::INTERNAL)
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(source = %id, "discovery failed: {e}");
                    let (sid, code) = (id.clone(), e.code());
                    if let Err(e) = self.db(move |conn| sync::record_failure(conn, &sid, code)).await {
                        tracing::error!("could not record the failure: {e:#}");
                    }
                    failed(&id, code)
                }
            };
            sources.push(report);
        }
        let days = self.event_days;
        if let Err(e) = self.db(move |conn| sync::trim_events(conn, arbitrator_core::now(), days)).await {
            tracing::warn!("event trim failed: {e:#}");
        }
        live::refreshed(self, before).await;
        self.voice.edited();
        Some(RefreshReport { sources })
    }
}

fn failed(source: &str, code: &str) -> SourceReport {
    SourceReport { source: source.to_string(), ok: false, error: Some(code.to_string()), ..Default::default() }
}

fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(ApiError { code: code.to_string() })).into_response()
}

pub fn router(app: Arc<App>) -> Router {
    let authed = Router::new()
        .route("/v1/home", get(get_home))
        .route("/v1/changes", get(live::get_changes))
        .route("/v1/refresh", post(post_refresh))
        .route("/v1/devices/{id}", get(get_device).patch(patch_device))
        .route("/v1/devices/{id}/action", post(post_action))
        .route("/v1/devices/{id}/merge", post(post_merge))
        .route("/v1/duplicates", get(get_duplicates))
        .route("/v1/duplicates/dismiss", post(post_dismiss))
        .route("/v1/duplicates/dismissed", axum::routing::delete(delete_dismissed))
        .route("/v1/rooms/{id}", patch(patch_room))
        .route("/v1/rooms/{id}/merge", post(post_room_merge))
        .route("/v1/rooms/{id}/lights", post(room_lights::post_room_lights))
        .route("/v1/floors", post(post_floor))
        .route("/v1/floors/{id}", patch(patch_floor))
        .route("/v1/houses/{id}", patch(patch_house))
        .route("/v1/facts", get(get_facts).put(put_facts))
        .route("/v1/push/traffic", get(push::get_traffic))
        .route("/v1/clients/code", post(join::post_code))
        .route("/v1/people", get(presence::household::get_people))
        .route("/v1/people/phone", put(presence::household::put_phone))
        .route("/v1/presence", get(presence::get_presence))
        .route("/v1/presence/phone", get(presence::get_phone))
        .route("/v1/presence/watch", get(presence::get_watch))
        .route("/v1/presence/report", post(presence::post_report))
        .route("/v1/presence/room", post(presence::post_room))
        .route("/v1/presence/forget", post(presence::post_forget))
        .route("/v1/presence/name", post(presence::post_name))
        .route("/v1/presence/register", post(presence::post_register))
        .route("/v1/presence/motion", post(presence::post_motion))
        .route("/v1/presence/away", post(presence::post_away))
        .route("/v1/presence/home", post(presence::own_phone::post_home))
        .route("/v1/presence/home-watch", put(presence::own_phone::put_watch))
        .route("/v1/presence/off", post(presence::post_off))
        .route("/v1/presence/scanner", post(presence::post_scanner))
        .route("/v1/presence/scanner/dismiss", post(presence::post_scanner_dismiss))
        .route("/v1/presence/edge", post(presence::post_edge))
        .route("/v1/presence/edge/try", post(presence::post_edge_try))
        .route("/v1/presence/mark", post(presence::post_mark))
        .route("/v1/presence/unmark", post(presence::post_unmark))
        .merge(automations::routes())
        .merge(voice::routes())
        .route_layer(middleware::from_fn_with_state(app.clone(), note_edits))
        .route_layer(middleware::from_fn_with_state(app.clone(), require_token));
    // A new device has no token yet; its code is checked instead.
    let open = Router::new().route("/v1/health", get(|| async { "ok" })).route("/v1/join", get(join::get_page)).route("/v1/clients/join", post(join::post_join));
    // Alexa can't send a bearer token; /v1/alexa checks Amazon's signature instead.
    open.merge(alexa::routes()).merge(authed).with_state(app)
}

/// Names, rooms and facts are part of what the voice model is told, so it is
/// checked after a request that may have changed one. Refreshes say so
/// themselves ([`App::refresh`]), and what slips by is found within minutes.
/// Open apps hear about it too, as they do of a new floor.
async fn note_edits(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let edit = matches!(*req.method(), Method::PATCH | Method::PUT) || req.uri().path().ends_with("/merge");
    let floor = *req.method() == Method::POST && req.uri().path() == "/v1/floors";
    let res = next.run(req).await;
    if edit && res.status().is_success() {
        app.voice.edited();
    }
    if (edit || floor) && res.status().is_success() {
        live::edited(&app);
    }
    res
}

/// Every `/v1` route except health and joining (by an invite's page or a code) needs `Authorization: Bearer
/// <token>` for a client made with `arbitrator client add` or by [`join`].
async fn require_token(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .map(|t| t.trim().to_string());
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return error(StatusCode::UNAUTHORIZED, codes::UNAUTHORIZED);
    };
    match app.db(move |c| clients::authenticate(c, &token, arbitrator_core::now())).await {
        Ok(Some(_)) => next.run(req).await,
        Ok(None) => error(StatusCode::UNAUTHORIZED, codes::UNAUTHORIZED),
        Err(e) => {
            tracing::error!("auth lookup failed: {e:#}");
            error(StatusCode::INTERNAL_SERVER_ERROR, codes::INTERNAL)
        }
    }
}

/// `GET /v1/home`. Answers `304 Not Modified` when the client's `If-None-Match`
/// matches, so an unchanged pull to refresh costs a few hundred bytes.
#[derive(serde::Deserialize, Default)]
struct HomeQuery {
    #[serde(default)]
    include_hidden: bool,
}

async fn get_home(State(app): State<Arc<App>>, Query(q): Query<HomeQuery>, headers: HeaderMap) -> Response {
    let include_hidden = q.include_hidden;
    let home = match app.db(move |c| room_lights::load_home(c, include_hidden)).await {
        Ok(h) => h,
        Err(e) => {
            tracing::error!("load home: {e:#}");
            return error(StatusCode::INTERNAL_SERVER_ERROR, codes::INTERNAL);
        }
    };
    let body = match serde_json::to_vec(&home) {
        Ok(b) => b,
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, codes::INTERNAL),
    };
    let etag = etag_of(&body);
    let etag_value = HeaderValue::from_str(&etag).expect("hex is a valid header");

    let matches = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim().trim_start_matches("W/") == etag));
    if matches {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag_value)]).into_response();
    }
    (
        StatusCode::OK,
        [(header::ETAG, etag_value), (header::CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        body,
    )
        .into_response()
}

/// The ETag of a home's JSON.
fn etag_of(body: &[u8]) -> String {
    let digest = Sha256::digest(body);
    format!("\"{}\"", digest[..12].iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// `POST /v1/refresh`. `409` with `refresh_busy` if one is already running.
async fn post_refresh(State(app): State<Arc<App>>) -> Response {
    match app.refresh().await {
        Some(report) => {
            // New, moved or removed lights change what the room rules control.
            automations::room_rules::resync_soon(&app);
            Json(report).into_response()
        }
        None => error(StatusCode::CONFLICT, codes::REFRESH_BUSY),
    }
}

pub(crate) fn internal(e: impl std::fmt::Display) -> Response {
    tracing::error!("{e}");
    error(StatusCode::INTERNAL_SERVER_ERROR, codes::INTERNAL)
}

pub(crate) fn bad_body(e: JsonRejection) -> Response {
    tracing::debug!("bad request body: {e}");
    error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST)
}

fn edit_error(e: edit::EditError) -> Response {
    let status = match e {
        edit::EditError::NotFound => StatusCode::NOT_FOUND,
        edit::EditError::UnknownRoom
        | edit::EditError::UnknownFloor
        | edit::EditError::EmptyName
        | edit::EditError::UnknownEntity
        | edit::EditError::SameDevice
        | edit::EditError::SameRoom
        | edit::EditError::IncompatibleDevices
        | edit::EditError::BadHeight => StatusCode::UNPROCESSABLE_ENTITY,
        edit::EditError::Db(ref err) => return internal(err),
    };
    error(status, e.code())
}

/// The entity an action is for: the named one, else the one matching the
/// device's kind that accepts it, else any that accepts it. Entities come
/// preferred route first; a route reporting `unavailable` is passed over
/// while another one works.
fn entity_for<'a>(d: &'a Device, req: &ActionRequest) -> Option<&'a arbitrator_api::Entity> {
    let accepts = |e: &&arbitrator_api::Entity| e.actions.contains(&req.action);
    let up = |e: &&arbitrator_api::Entity| e.state.as_ref().is_none_or(|s| s.value != "unavailable");
    match &req.entity_id {
        Some(id) => d.entities.iter().find(|e| &e.id == id).filter(accepts),
        None => {
            let of_kind = |e: &&arbitrator_api::Entity| e.domain == d.kind;
            let all = || d.entities.iter().filter(accepts);
            all()
                .filter(of_kind)
                .find(up)
                .or_else(|| all().find(of_kind))
                .or_else(|| all().find(up))
                .or_else(|| all().next())
        }
    }
}

/// A light left ramping (the app lost its connection mid-hold, or the
/// stop failed) is stopped after this long.
const DIM_SAFETY_STOP: std::time::Duration = std::time::Duration::from_secs(30);

/// After `start_dimming` on a device, stop it after [`DIM_SAFETY_STOP`]
/// unless a stop or a newer start came first.
fn watch_dimming(app: &Arc<App>, device: &Device, started: &str) {
    let Some(stop) = device.entities.iter().find(|e| e.actions.iter().any(|a| a == "stop_dimming")) else { return };
    let Some(connector) = app.connectors.iter().find(|c| c.id() == stop.source).cloned() else { return };
    let ticket = {
        let mut g = app.dimming.lock().unwrap_or_else(|p| p.into_inner());
        let t = g.entry(device.id).or_insert(0);
        *t += 1;
        *t
    };
    let (app, id, action, started) = (app.clone(), device.id, arbitrator_core::Action {
        external_id: stop.id.clone(),
        action: "stop_dimming".into(),
        ..Default::default()
    }, started.to_string());
    tokio::spawn(async move {
        tokio::time::sleep(DIM_SAFETY_STOP).await;
        let still = app.dimming.lock().unwrap_or_else(|p| p.into_inner()).get(&id) == Some(&ticket);
        if still {
            tracing::warn!(device = id, entity = %started, "dimming never stopped; stopping it");
            let _ = connector.execute(&action).await;
        }
    });
}

/// How long an action waits for the source to report the new state.
const ACTION_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

/// How long after a first change the rest may follow, when that change isn't
/// (or may not be) what was asked for: a dimmer on its way to its level.
const ACTION_REST: std::time::Duration = std::time::Duration::from_millis(250);

/// Whether `state` shows what was asked for. False when it can't be told.
fn shows(state: &arbitrator_api::State, req: &ActionRequest) -> bool {
    match req.action.as_str() {
        "turn_on" => state.value == "on",
        "turn_off" => state.value == "off",
        "set_brightness" => {
            let level = state.attributes.get("brightness").and_then(serde_json::Value::as_f64).map(|b| b / 255.0 * 100.0);
            // A light at 0 percent is off, and reports no level.
            (req.value == Some(0.0) && state.value == "off")
                || level.zip(req.value).is_some_and(|(is, asked)| (is - asked).abs() < 1.0)
        }
        _ => false,
    }
}

/// `POST /v1/devices/{id}/action`. Runs the action through the entity's
/// connector, then answers with the device as soon as its saved state shows
/// what was asked for. When the state can't tell, that is [`ACTION_REST`]
/// after its first change, and without any change after [`ACTION_SETTLE`].
async fn post_action(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    body: Result<Json<ActionRequest>, JsonRejection>,
) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let device = match app.db(move |c| home::load_device(c, id)).await {
        Ok(Some(d)) => d,
        Ok(None) => return error(StatusCode::NOT_FOUND, codes::NOT_FOUND),
        Err(e) => return internal(e),
    };
    let Some(entity) = entity_for(&device, &req) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, codes::UNSUPPORTED_ACTION);
    };
    // A choice must be one the entity listed, when it listed any.
    let choices = entity.controls.options_for(&req.action);
    if !choices.is_empty() && !req.option.as_ref().is_some_and(|o| choices.contains(o)) {
        return error(StatusCode::UNPROCESSABLE_ENTITY, codes::INVALID_REQUEST);
    }
    let Some(connector) = app.connectors.iter().find(|c| c.id() == entity.source) else {
        return error(StatusCode::BAD_GATEWAY, codes::SOURCE_UNREACHABLE);
    };
    let action = arbitrator_core::Action { external_id: entity.id.clone(), action: req.action.clone(), value: req.value, saturation: req.saturation, option: req.option.clone() };
    if let Err(e) = connector.execute(&action).await {
        tracing::warn!(device = id, entity = %entity.id, action = %req.action, "action failed: {e}");
        return action_error(&e);
    }
    tracing::info!(device = id, entity = %entity.id, action = %req.action, value = ?req.value, "action");
    match req.action.as_str() {
        "start_dimming" => watch_dimming(&app, &device, &entity.id),
        "stop_dimming" => {
            app.dimming.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
        }
        _ => {}
    }
    // A button has no state worth waiting for, and a hold-to-dim stop must
    // not queue behind its start.
    // Nor does a request or a message show in any state.
    if entity.domain == "button" || matches!(req.action.as_str(), "ask_assistant" | "show_message") {
        return Json(device).into_response();
    }
    let asked = vec![Asked { settles: true, ..Asked::of(id, entity) }];
    match settle(&app, &req, asked, vec![id]).await {
        Ok(mut found) => match found.pop() {
            Some(d) => Json(d).into_response(),
            None => error(StatusCode::NOT_FOUND, codes::NOT_FOUND),
        },
        Err(e) => internal(e),
    }
}

/// The answer for an action its source refused or never got.
fn action_error(e: &ConnectorError) -> Response {
    let status = match e {
        ConnectorError::Unsupported => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::BAD_GATEWAY,
    };
    error(status, e.code())
}

/// An entity that was sent an action, and its state at that moment.
struct Asked {
    device: i64,
    entity: String,
    before: Option<arbitrator_api::State>,
    /// Whether to wait for it at all.
    settles: bool,
    /// When it has had its [`ACTION_REST`].
    rested: Option<tokio::time::Instant>,
}

impl Asked {
    /// One that doesn't answer has nothing to wait for: sources drop the
    /// command, and everything else would be held up by it.
    fn of(device: i64, e: &arbitrator_api::Entity) -> Self {
        let settles = e.state.as_ref().is_none_or(|s| s.value != "unavailable");
        Asked { device, entity: e.id.clone(), before: e.state.clone(), settles, rested: None }
    }
}

/// Wait until the saved state of everything in `asked` shows what was asked
/// for, and answer with `devices` as they are then. When a state can't tell,
/// that is [`ACTION_REST`] after its first change, and without any change
/// after [`ACTION_SETTLE`].
async fn settle(app: &App, req: &ActionRequest, mut asked: Vec<Asked>, devices: Vec<i64>) -> anyhow::Result<Vec<Device>> {
    let deadline = tokio::time::Instant::now() + ACTION_SETTLE;
    let devices = Arc::new(devices);
    loop {
        // Listens from here on, so a change saved during the read counts.
        let saved = app.state_saved.notified();
        tokio::pin!(saved);
        saved.as_mut().enable();
        let ids = devices.clone();
        let found = app
            .db(move |c| ids.iter().filter_map(|id| home::load_device(c, *id).transpose()).collect::<rusqlite::Result<Vec<_>>>())
            .await?;
        let now = tokio::time::Instant::now();
        asked.retain_mut(|a| {
            let device = found.iter().find(|d| d.id == a.device);
            let state = device.and_then(|d| d.entities.iter().find(|e| e.id == a.entity)).and_then(|e| e.state.as_ref());
            if a.rested.is_none() && state != a.before.as_ref() {
                a.rested = Some(now + ACTION_REST);
            }
            a.settles && device.is_some() && !state.is_some_and(|s| shows(s, req)) && a.rested.is_none_or(|t| now < t)
        });
        if asked.is_empty() || now >= deadline {
            return Ok(found);
        }
        let until = asked.iter().filter_map(|a| a.rested).min().map_or(deadline, |t| t.min(deadline));
        let _ = tokio::time::timeout_at(until, saved).await;
    }
}

/// `GET /v1/devices/{id}`, hidden devices included.
async fn get_device(State(app): State<Arc<App>>, Path(id): Path<i64>) -> Response {
    match app.db(move |c| home::load_device(c, id)).await {
        Ok(Some(d)) => Json(d).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, codes::NOT_FOUND),
        Err(e) => internal(e),
    }
}

/// `PATCH /v1/devices/{id}`: name, aliases, room, hidden. Returns the device.
/// A room change goes back to the device's sources when they take layout
/// changes.
async fn patch_device(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    body: Result<Json<DevicePatch>, JsonRejection>,
) -> Response {
    let Json(p) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let sent = p.clone();
    match app.db(move |c| Ok(edit::patch_device(c, id, &p))).await {
        Ok(Ok(d)) => {
            layout::device_moved(&app, id, &sent).await;
            automations::room_rules::resync_soon(&app);
            Json(d).into_response()
        }
        Ok(Err(e)) => edit_error(e),
        Err(e) => internal(e),
    }
}

/// `POST /v1/devices/{id}/merge`: fold another device into this one.
async fn post_merge(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    body: Result<Json<MergeRequest>, JsonRejection>,
) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    match app.db(move |c| Ok(edit::merge_devices(c, id, req.from))).await {
        Ok(Ok(d)) => {
            tracing::info!(device = id, from = req.from, "merged devices");
            automations::room_rules::resync_soon(&app);
            Json(d).into_response()
        }
        Ok(Err(e)) => edit_error(e),
        Err(e) => internal(e),
    }
}

/// `GET /v1/duplicates`: device pairs that look like one thing.
async fn get_duplicates(State(app): State<Arc<App>>) -> Response {
    match app.db(|c| edit::find_duplicates(c)).await {
        Ok(d) => Json(d).into_response(),
        Err(e) => internal(e),
    }
}

/// `POST /v1/duplicates/dismiss`: these two are not the same thing.
async fn post_dismiss(State(app): State<Arc<App>>, body: Result<Json<DevicePair>, JsonRejection>) -> Response {
    let Json(p) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    match app.db(move |c| Ok(edit::dismiss_duplicate(c, p.a, p.b))).await {
        Ok(Ok(())) => {
            app.live.note_duplicates();
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(e)) => edit_error(e),
        Err(e) => internal(e),
    }
}

/// `DELETE /v1/duplicates/dismissed`: forget every "not the same" answer.
/// Answers with the pairs to ask about again.
async fn delete_dismissed(State(app): State<Arc<App>>) -> Response {
    let found = app
        .db(|c| {
            edit::forget_dismissed(c)?;
            edit::find_duplicates(c)
        })
        .await;
    match found {
        Ok(d) => {
            app.live.note_duplicates();
            Json(d).into_response()
        }
        Err(e) => internal(e),
    }
}

/// `PATCH /v1/rooms/{id}`: name, aliases, floor, lights at sunset, TV welcome. Returns the room.
async fn patch_room(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    body: Result<Json<RoomPatch>, JsonRejection>,
) -> Response {
    let Json(p) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let sent = p.clone();
    match app.db(move |c| Ok(edit::patch_room(c, id, &p))).await {
        Ok(Ok(r)) => {
            layout::room_changed(&app, id, &sent).await;
            if sent.name.is_some() || sent.aliases.is_some() {
                automations::room_changed(&app, id).await;
            }
            if sent.name.is_some() || sent.aliases.is_some() || sent.lights_at_sunset.is_some() || sent.tv_welcome.is_some() {
                automations::room_rules::resync_soon(&app);
            }
            Json(r).into_response()
        }
        Ok(Err(e)) => edit_error(e),
        Err(e) => internal(e),
    }
}

/// `POST /v1/rooms/{id}/merge {from}`: fold room `from` into room `id` (one
/// room known by two names). Returns room `id`. The source hears about it
/// when layout write-back is on.
async fn post_room_merge(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    body: Result<Json<MergeRequest>, JsonRejection>,
) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let from = req.from;
    let merged = app
        .db(move |c| {
            let before = (edit::room_origin(c, id)?, edit::room_origin(c, from)?);
            let names = edit::load_room(c, from)?.map(|r| [vec![r.name], r.aliases].concat()).unwrap_or_default();
            Ok(edit::merge_rooms(c, id, from, arbitrator_core::now()).map(|r| (r, before, names)))
        })
        .await;
    match merged {
        Ok(Ok((r, (Some(into), Some(old)), names))) => {
            tracing::info!(room = id, from, "merged rooms");
            layout::rooms_merged(&app, id, &into, &old, names).await;
            automations::room_changed(&app, id).await;
            automations::room_rules::room_merged(&app, from, id).await;
            Json(r).into_response()
        }
        Ok(Ok((r, ..))) => {
            automations::room_changed(&app, id).await;
            automations::room_rules::room_merged(&app, from, id).await;
            Json(r).into_response()
        }
        Ok(Err(e)) => edit_error(e),
        Err(e) => internal(e),
    }
}

/// `POST /v1/floors`: `name`, optional `level` and `house_id`. Returns the floor.
async fn post_floor(State(app): State<Arc<App>>, body: Result<Json<FloorPatch>, JsonRejection>) -> Response {
    let Json(p) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    match app.db(move |c| Ok(edit::add_floor(c, &p))).await {
        Ok(Ok(f)) => (StatusCode::CREATED, Json(f)).into_response(),
        Ok(Err(e)) => edit_error(e),
        Err(e) => internal(e),
    }
}

/// `PATCH /v1/floors/{id}`: name, level, height_m. Returns the floor.
async fn patch_floor(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    body: Result<Json<FloorPatch>, JsonRejection>,
) -> Response {
    let Json(p) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let sent = p.clone();
    match app.db(move |c| Ok(edit::patch_floor(c, id, &p))).await {
        Ok(Ok(f)) => {
            if sent.height_m.is_some() {
                presence::load_floors(&app).await;
            }
            layout::floor_changed(&app, id, &sent).await;
            Json(f).into_response()
        }
        Ok(Err(e)) => edit_error(e),
        Err(e) => internal(e),
    }
}

/// `PATCH /v1/houses/{id}`: name. Returns the house.
async fn patch_house(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    body: Result<Json<HousePatch>, JsonRejection>,
) -> Response {
    let Json(p) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    match app.db(move |c| Ok(edit::patch_house(c, id, &p))).await {
        Ok(Ok(h)) => Json(h).into_response(),
        Ok(Err(e)) => edit_error(e),
        Err(e) => internal(e),
    }
}

/// `GET /v1/facts`.
async fn get_facts(State(app): State<Arc<App>>) -> Response {
    match app.db(|c| house::get_facts(c)).await {
        Ok(facts) => Json(Facts { facts, max_chars: house::MAX_FACTS_CHARS }).into_response(),
        Err(e) => internal(e),
    }
}

/// `PUT /v1/facts`: replace them all. `413 facts_too_long` past the limit.
async fn put_facts(State(app): State<Arc<App>>, body: Result<Json<Facts>, JsonRejection>) -> Response {
    let Json(f) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    let now = arbitrator_core::now();
    match app.db(move |c| house::set_facts(c, &f.facts, now)).await {
        Ok(true) => get_facts(State(app)).await,
        Ok(false) => error(StatusCode::PAYLOAD_TOO_LARGE, codes::FACTS_TOO_LONG),
        Err(e) => internal(e),
    }
}
