//! Push from sources that support it (Home Assistant today).
//!
//! Each such connector gets a task that keeps its subscription open,
//! reconnecting with backoff when it drops. Changes from every source go
//! through one channel to a writer that batches them into the database. After
//! a reconnect the writer refreshes, since changes made while the connection
//! was down were missed.
//!
//! Any future connector (Bond, Z-Wave, the BLE scanners) joins by returning
//! true from `supports_push` and implementing `subscribe`; nothing here
//! changes.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use arbitrator_connectors::{Connector, Push};
use arbitrator_core::{sync, EntityState};
use tokio::sync::mpsc;

use crate::App;

const FIRST_RETRY: Duration = Duration::from_secs(2);
const MAX_RETRY: Duration = Duration::from_secs(300);
/// A connection that lasted this long was healthy: retry quickly next time.
const HEALTHY: Duration = Duration::from_secs(120);
/// Changes that arrive together (a scene, a group) are written together.
const BATCH: Duration = Duration::from_millis(250);

/// Start a subscription per push-capable connector, plus the writer.
pub fn spawn(app: Arc<App>) {
    let pushing: Vec<Arc<dyn Connector>> = app.connectors.iter().filter(|c| c.supports_push()).cloned().collect();
    if pushing.is_empty() {
        return;
    }
    let (tx, rx) = mpsc::channel(1024);
    for c in pushing {
        tokio::spawn(keep_subscribed(c, tx.clone()));
    }
    tokio::spawn(write(app, rx));
}

async fn keep_subscribed(c: Arc<dyn Connector>, tx: mpsc::Sender<Push>) {
    let mut delay = FIRST_RETRY;
    loop {
        let started = Instant::now();
        match c.subscribe(tx.clone()).await {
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

async fn write(app: Arc<App>, mut rx: mpsc::Receiver<Push>) {
    let mut seen: HashSet<String> = HashSet::new();
    while let Some(first) = rx.recv().await {
        tokio::time::sleep(BATCH).await;
        let mut batch = vec![first];
        while let Ok(p) = rx.try_recv() {
            batch.push(p);
        }
        let mut by_source: HashMap<String, Vec<(String, EntityState)>> = HashMap::new();
        for p in batch {
            match p {
                Push::Subscribed(source) => {
                    tracing::info!(%source, "push subscription live");
                    if !seen.insert(source) {
                        let app = app.clone();
                        tokio::spawn(async move {
                            if app.refresh().await.is_none() {
                                tracing::debug!("push: a refresh was already running");
                            }
                        });
                    }
                }
                Push::Change(c) => by_source.entry(c.source).or_default().push((c.external_id, c.state)),
            }
        }
        for (source, changes) in by_source {
            let n = changes.len();
            let now = arbitrator_core::now();
            let src = source.clone();
            match app.db(move |c| sync::apply_state_changes(c, &src, &changes, now)).await {
                Ok(changed) => tracing::debug!(%source, received = n, changed, "push applied"),
                Err(e) => tracing::error!(%source, "push could not be saved: {e:#}"),
            }
        }
    }
}
