//! Push from sources that support it (Home Assistant today).
//!
//! Each such connector gets a task that keeps its subscription open,
//! reconnecting with backoff when it drops. Changes from every source go
//! through one channel to a writer that saves them to the database: a light or
//! a lock at once, since a tap may be waiting for it, and sensors in batches.
//! After a reconnect the writer refreshes, since changes made while the
//! connection was down were missed.
//!
//! Each connector also counts what its subscription receives per entity
//! (`GET /v1/push/traffic`), and once an hour the busiest entities of that
//! hour are logged, so a chatty sensor is easy to spot.
//!
//! Any future connector (Bond, Z-Wave, the BLE scanners) joins by
//! implementing `PushSource` and returning it from `Connector::push`;
//! nothing here changes.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use arbitrator_connectors::{Connector, Push};
use arbitrator_core::{only_reports, sync, EntityState, SourceTraffic};
use axum::{extract::State, response::IntoResponse, Json};
use tokio::sync::mpsc;

use crate::App;

/// How often the busiest entities are logged.
const TRAFFIC_LOG_EVERY: Duration = Duration::from_secs(3600);
/// How many entities each hourly line names.
const TRAFFIC_LOG_TOP: usize = 8;

const FIRST_RETRY: Duration = Duration::from_secs(2);
const MAX_RETRY: Duration = Duration::from_secs(300);
/// A connection that lasted this long was healthy: retry quickly next time.
const HEALTHY: Duration = Duration::from_secs(120);
/// How long sensor changes wait for others to be written with.
const BATCH: Duration = Duration::from_millis(250);

/// Start a subscription per push-capable connector, plus the writer.
pub fn spawn(app: Arc<App>) {
    let pushing: Vec<Arc<dyn Connector>> = app.connectors.iter().filter(|c| c.push().is_some()).cloned().collect();
    if pushing.is_empty() {
        return;
    }
    let (tx, rx) = mpsc::channel(1024);
    for c in pushing {
        tokio::spawn(keep_subscribed(c, tx.clone()));
    }
    tokio::spawn(write(app.clone(), rx));
    tokio::spawn(log_traffic(app));
}

/// `GET /v1/push/traffic`: per source, every entity the subscription has
/// heard about since the service started, busiest first.
pub async fn get_traffic(State(app): State<Arc<App>>) -> impl IntoResponse {
    let sources: Vec<SourceTraffic> = app.connectors.iter().filter_map(|c| c.push().map(|p| p.traffic())).collect();
    Json(serde_json::json!({ "sources": sources }))
}

/// Events per entity in `now` that were not yet in `before`.
fn hour_of(before: Option<&SourceTraffic>, now: &SourceTraffic) -> (u64, u64, Vec<(String, u64, u64)>) {
    let prev: HashMap<&str, (u64, u64)> = before
        .map(|b| b.entities.iter().map(|e| (e.entity_id.as_str(), (e.received, e.kept))).collect())
        .unwrap_or_default();
    let mut rows: Vec<(String, u64, u64)> = now
        .entities
        .iter()
        .map(|e| {
            let (r, k) = prev.get(e.entity_id.as_str()).copied().unwrap_or((0, 0));
            (e.entity_id.clone(), e.received - r, e.kept - k)
        })
        .filter(|(_, r, _)| *r > 0)
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let events = now.events - before.map_or(0, |b| b.events);
    let bytes = now.bytes - before.map_or(0, |b| b.bytes);
    (events, bytes, rows)
}

async fn log_traffic(app: Arc<App>) {
    let mut last: HashMap<String, SourceTraffic> = HashMap::new();
    let mut tick = tokio::time::interval(TRAFFIC_LOG_EVERY);
    tick.tick().await; // the first tick is immediate
    loop {
        tick.tick().await;
        // With push, events arrive between refreshes, so trim here too.
        let days = app.event_days;
        let trimmed = app
            .db(move |c| {
                let now = arbitrator_core::now();
                Ok((sync::trim_events(c, now, days)?, sync::trim_commands(c, now)?))
            })
            .await;
        if let Err(e) = trimmed {
            tracing::warn!("hourly trim failed: {e:#}");
        }
        for now in app.connectors.iter().filter_map(|c| c.push().map(|p| p.traffic())) {
            let (events, bytes, rows) = hour_of(last.get(&now.source), &now);
            let top: Vec<String> =
                rows.iter().take(TRAFFIC_LOG_TOP).map(|(id, r, k)| format!("{id} {r} ({k} kept)")).collect();
            tracing::info!(source = %now.source, events, kb = bytes / 1024, entities = rows.len(), top = %top.join(", "), "push traffic, last hour");
            last.insert(now.source.clone(), now);
        }
    }
}

async fn keep_subscribed(c: Arc<dyn Connector>, tx: mpsc::Sender<Push>) {
    let mut delay = FIRST_RETRY;
    loop {
        let started = Instant::now();
        let Some(push) = c.push() else { return };
        match push.subscribe(tx.clone()).await {
            Ok(()) if tx.is_closed() => return,
            Ok(()) => tracing::warn!(source = c.id(), "push subscription ended"),
            Err(e) => tracing::warn!(source = c.id(), "push subscription dropped: {e}"),
        }
        if started.elapsed() >= HEALTHY {
            delay = FIRST_RETRY;
        }
        tracing::info!(source = c.id(), secs = delay.as_secs(), "push: reconnecting");
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(MAX_RETRY);
    }
}

/// A change nobody waits for, so it can be written with the next few.
fn can_wait(p: &Push) -> bool {
    matches!(p, Push::Change(c) if c.external_id.split_once('.').is_some_and(|(domain, _)| only_reports(domain)))
}

/// The device an open app should hear about for this change, and whether at
/// once. A sensor's number can wait, a door or motion can't. What only
/// reports has nothing but its value on screen.
fn shown(c: &sync::Changed) -> Option<(i64, bool)> {
    let reports = only_reports(&c.domain);
    (c.value || !reports).then_some((c.device, !reports || c.domain == "binary_sensor"))
}

async fn write(app: Arc<App>, mut rx: mpsc::Receiver<Push>) {
    let mut seen: HashSet<String> = HashSet::new();
    while let Some(first) = rx.recv().await {
        let until = tokio::time::Instant::now() + BATCH;
        let mut batch = vec![first];
        while batch.last().is_some_and(can_wait) {
            match tokio::time::timeout_at(until, rx.recv()).await {
                Ok(Some(p)) => batch.push(p),
                _ => break,
            }
        }
        // Whatever else is here by now goes along (a scene, a room command).
        while let Ok(p) = rx.try_recv() {
            batch.push(p);
        }
        let mut by_source: HashMap<String, Vec<(String, EntityState)>> = HashMap::new();
        for p in batch {
            match p {
                Push::Subscribed(source) => {
                    tracing::info!(%source, "push subscription live");
                    let (a, s) = (app.clone(), source.clone());
                    tokio::spawn(async move { crate::presence::household::catch_up(&a, &s).await });
                    if !seen.insert(source.clone()) || !app.has_synced(&source) {
                        let app = app.clone();
                        tokio::spawn(async move {
                            if app.refresh().await.is_none() {
                                tracing::debug!("push: a refresh was already running");
                                return;
                            }
                            crate::automations::room_rules::resync(&app).await;
                        });
                    }
                }
                Push::Change(c) => {
                    if c.external_id.starts_with("light.") || c.external_id.starts_with("switch.") {
                        app.presence.trace.add(serde_json::json!({ "e": "light", "entity": c.external_id, "state": c.state.value }));
                    }
                    by_source.entry(c.source).or_default().push((c.external_id, c.state));
                }
                Push::Person(p) => crate::presence::household::moved(&app, p),
            }
        }
        for (source, changes) in by_source {
            let n = changes.len();
            let now = arbitrator_core::now();
            let src = source.clone();
            match app.db(move |c| sync::apply_state_changes(c, &src, &changes, now)).await {
                Ok(changed) => {
                    tracing::debug!(%source, received = n, changed = changed.len(), "push applied");
                    app.state_saved.notify_waiters();
                    app.live.note(changed.iter().filter_map(shown));
                }
                Err(e) => tracing::error!(%source, "push could not be saved: {e:#}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrator_core::EntityTraffic;

    fn t(events: u64, list: &[(&str, u64, u64)]) -> SourceTraffic {
        SourceTraffic {
            source: "ha".into(),
            since: 0,
            events,
            bytes: events * 100,
            entities: list
                .iter()
                .map(|(id, r, k)| EntityTraffic { entity_id: id.to_string(), received: *r, kept: *k, ..Default::default() })
                .collect(),
        }
    }

    #[test]
    fn the_hour_counts_only_new_events() {
        let before = t(10, &[("sensor.distance", 8, 2), ("light.a", 2, 2)]);
        let now = t(25, &[("sensor.distance", 20, 3), ("light.a", 2, 2), ("sensor.new", 3, 3)]);
        let (events, bytes, rows) = hour_of(Some(&before), &now);
        assert_eq!((events, bytes), (15, 1500));
        assert_eq!(rows, [("sensor.distance".to_string(), 12, 1), ("sensor.new".to_string(), 3, 3)]);
        assert_eq!(hour_of(None, &now).2.len(), 3);
    }
}
