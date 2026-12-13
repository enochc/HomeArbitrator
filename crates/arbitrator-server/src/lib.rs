//! The Arbitrator HTTP service. `main.rs` wires configuration to [`App`] and
//! [`router`]; everything here is testable without a socket.
//!
//! Live state is refreshed on demand: once at start and on `POST /v1/refresh`.
//! Nothing polls. Push from Home Assistant can be added later through
//! `Connector::subscribe` without changing the routes.

pub mod config;

use std::sync::{Arc, Mutex};

use arbitrator_api::{codes, ApiError, RefreshReport, SourceReport};
use arbitrator_connectors::Connector;
use arbitrator_core::{clients, home, sync};
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use rusqlite::Connection;
use sha2::{Digest, Sha256};

pub struct App {
    db: Arc<Mutex<Connection>>,
    connectors: Vec<Arc<dyn Connector>>,
    refreshing: tokio::sync::Mutex<()>,
    event_days: i64,
}

impl App {
    /// Takes an opened, migrated connection and registers every connector as a source.
    pub fn new(conn: Connection, connectors: Vec<Arc<dyn Connector>>, event_days: i64) -> anyhow::Result<Arc<Self>> {
        for c in &connectors {
            sync::ensure_source(&conn, c.id(), c.kind())?;
        }
        Ok(Arc::new(App {
            db: Arc::new(Mutex::new(conn)),
            connectors,
            refreshing: tokio::sync::Mutex::new(()),
            event_days,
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
async fn get_home(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let home = match app.db(|c| home::load_home(c)).await {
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
