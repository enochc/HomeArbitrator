//! The Arbitrator HTTP service. `main.rs` wires configuration to [`App`] and
//! [`router`]; everything here is testable without a socket.
//!
//! Live state: connectors that support push keep a subscription open and
//! their changes are written as they arrive (push.rs). Discovery runs at start
//! and on `POST /v1/refresh`, which is also how new devices arrive. Nothing
//! polls. Clients still pull; nothing is pushed to the phone.

pub mod config;
pub mod push;
pub mod voice;

use std::sync::{Arc, Mutex};

use arbitrator_api::{codes, ApiError, DevicePatch, Facts, RefreshReport, RoomPatch, SourceReport};
use arbitrator_connectors::Connector;
use arbitrator_core::{clients, edit, home, house, sync};
use axum::{
    extract::{rejection::JsonRejection, Path, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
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
        Ok(Arc::new(App {
            db: Arc::new(Mutex::new(conn)),
            connectors,
            refreshing: tokio::sync::Mutex::new(()),
            event_days,
            voice: voice::Voice::new(voice),
        }))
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

    /// Re-run discovery on every source. `None` if a refresh is already running.
    pub async fn refresh(&self) -> Option<RefreshReport> {
        let _guard = self.refreshing.try_lock().ok()?;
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
        .route("/v1/refresh", post(post_refresh))
        .route("/v1/devices/{id}", get(get_device).patch(patch_device))
        .route("/v1/rooms/{id}", patch(patch_room))
        .route("/v1/facts", get(get_facts).put(put_facts))
        .route("/v1/push/traffic", get(push::get_traffic))
        .merge(voice::routes())
        .route_layer(middleware::from_fn_with_state(app.clone(), require_token));
    Router::new().route("/v1/health", get(|| async { "ok" })).merge(authed).with_state(app)
}

/// Every `/v1` route except health needs `Authorization: Bearer <token>` for a
/// client made with `arbitrator client add`.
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
    let home = match app.db(move |c| home::load_home(c, include_hidden)).await {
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
    let digest = Sha256::digest(&body);
    let etag = format!("\"{}\"", digest[..12].iter().map(|b| format!("{b:02x}")).collect::<String>());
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

/// `POST /v1/refresh`. `409` with `refresh_busy` if one is already running.
async fn post_refresh(State(app): State<Arc<App>>) -> Response {
    match app.refresh().await {
        Some(report) => Json(report).into_response(),
        None => error(StatusCode::CONFLICT, codes::REFRESH_BUSY),
    }
}

fn internal(e: impl std::fmt::Display) -> Response {
    tracing::error!("{e}");
    error(StatusCode::INTERNAL_SERVER_ERROR, codes::INTERNAL)
}

fn bad_body(e: JsonRejection) -> Response {
    tracing::debug!("bad request body: {e}");
    error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST)
}

fn edit_error(e: edit::EditError) -> Response {
    let status = match e {
        edit::EditError::NotFound => StatusCode::NOT_FOUND,
        edit::EditError::UnknownRoom | edit::EditError::EmptyName => StatusCode::UNPROCESSABLE_ENTITY,
        edit::EditError::Db(ref err) => return internal(err),
    };
    error(status, e.code())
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
async fn patch_device(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    body: Result<Json<DevicePatch>, JsonRejection>,
) -> Response {
    let Json(p) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    match app.db(move |c| Ok(edit::patch_device(c, id, &p))).await {
        Ok(Ok(d)) => Json(d).into_response(),
        Ok(Err(e)) => edit_error(e),
        Err(e) => internal(e),
    }
}

/// `PATCH /v1/rooms/{id}`: name, aliases, floor. Returns the room.
async fn patch_room(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    body: Result<Json<RoomPatch>, JsonRejection>,
) -> Response {
    let Json(p) = match body {
        Ok(b) => b,
        Err(e) => return bad_body(e),
    };
    match app.db(move |c| Ok(edit::patch_room(c, id, &p))).await {
        Ok(Ok(r)) => Json(r).into_response(),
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
