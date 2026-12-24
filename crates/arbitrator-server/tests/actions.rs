//! When a tap is answered, and how a room command reaches its source,
//! against a fake source that reports back like a real one.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use arbitrator_connectors::{Connector, ConnectorError, Push, PushSource};
use arbitrator_core::{
    clients, db, Action, DiscoveredArea, DiscoveredDevice, DiscoveredEntity, Discovery, EntityState, Outcome,
    StateChange,
};
use arbitrator_server::{push, router, App};
use async_trait::async_trait;
use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower::ServiceExt;

/// What the source reports after an action: (ms after the previous one,
/// state, brightness percent).
type Reports = Vec<(u64, &'static str, f64)>;

#[derive(Default)]
struct Fake {
    reports: Mutex<Reports>,
    /// Actions as they came in, those of one `execute_all` together.
    done: Mutex<Vec<Vec<String>>>,
    push: Mutex<Option<mpsc::Sender<Push>>>,
}

fn state(value: &str, percent: f64) -> EntityState {
    let attributes = if value == "on" { json!({ "brightness": (percent * 2.55).round() }) } else { json!({}) };
    EntityState { value: value.into(), attributes: attributes.as_object().unwrap().clone(), changed: None }
}

fn light(id: &str, name: &str) -> DiscoveredEntity {
    DiscoveredEntity {
        external_id: id.into(),
        name: name.into(),
        domain: "light".into(),
        device: Some(DiscoveredDevice { external_id: id.into(), name: name.into(), area: Some("k".into()) }),
        area: None,
        actions: ["turn_on", "turn_off", "set_brightness"].map(String::from).to_vec(),
        via: vec![],
        hidden: false,
        controls: None,
        state: Some(state("off", 0.0)),
    }
}

#[async_trait]
impl Connector for Fake {
    fn id(&self) -> &str {
        "fake"
    }
    fn kind(&self) -> &'static str {
        "fake"
    }
    async fn discover(&self) -> Result<Discovery, ConnectorError> {
        Ok(Discovery {
            floors: vec![],
            areas: vec![DiscoveredArea { external_id: "k".into(), name: "Kitchen".into(), floor: None, aliases: vec![] }],
            entities: vec![light("light.sink", "Sink"), light("light.table", "Table"), light("light.stove", "Stove")],
        })
    }
    async fn execute(&self, a: &Action) -> Result<Outcome, ConnectorError> {
        self.done.lock().unwrap().push(vec![a.external_id.clone()]);
        let tx = self.push.lock().unwrap().clone().expect("subscribed");
        let (id, reports) = (a.external_id.clone(), self.reports.lock().unwrap().clone());
        tokio::spawn(async move {
            for (ms, value, percent) in reports {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                let change = StateChange { source: "fake".into(), external_id: id.clone(), state: state(value, percent) };
                let _ = tx.send(Push::Change(change)).await;
            }
        });
        Ok(Outcome { ok: true })
    }
    async fn execute_all(&self, actions: &[Action]) -> Vec<Result<Outcome, ConnectorError>> {
        self.done.lock().unwrap().push(actions.iter().map(|a| a.external_id.clone()).collect());
        let broken = |a: &Action| a.external_id == "light.stove" && a.action == "turn_on";
        actions
            .iter()
            .map(|a| if broken(a) { Err(ConnectorError::Unreachable("test".into())) } else { Ok(Outcome { ok: true }) })
            .collect()
    }
    fn push(&self) -> Option<&dyn PushSource> {
        Some(self)
    }
}

#[async_trait]
impl PushSource for Fake {
    async fn subscribe(&self, tx: mpsc::Sender<Push>) -> Result<(), ConnectorError> {
        *self.push.lock().unwrap() = Some(tx.clone());
        let _ = tx.send(Push::Subscribed("fake".into())).await;
        std::future::pending().await
    }
    fn traffic(&self) -> arbitrator_core::SourceTraffic {
        arbitrator_core::TrafficCounter::new("fake").snapshot()
    }
}

async fn setup() -> (Router, Arc<Fake>, String) {
    let conn = db::open_in_memory().unwrap();
    let token = clients::add_client(&conn, "test", 0).unwrap();
    let fake = Arc::new(Fake::default());
    let app = App::new(conn, vec![fake.clone() as Arc<dyn Connector>], 30, Default::default()).unwrap();
    app.refresh().await.unwrap();
    push::spawn(app.clone());
    while fake.push.lock().unwrap().is_none() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    (router(app), fake, token)
}

async fn call(r: &Router, token: &str, method: &str, uri: &str, body: Value) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = r.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    serde_json::from_slice(&to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap()
}

/// Do `action` on the first light while the source reports `reports`.
/// Answers the state that came back and how long that took.
async fn tap(s: &(Router, Arc<Fake>, String), action: Value, reports: Reports) -> (Value, Duration) {
    let (r, fake, token) = s;
    *fake.reports.lock().unwrap() = reports;
    let home = call(r, token, "GET", "/v1/home", Value::Null).await;
    let sink = home["devices"].as_array().unwrap().iter().find(|d| d["name"] == "Sink").unwrap()["id"].clone();
    let started = Instant::now();
    let device = call(r, token, "POST", &format!("/v1/devices/{sink}/action"), action).await;
    (device["entities"][0]["state"].clone(), started.elapsed())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tap_is_answered_as_soon_as_the_light_reports_back() {
    let s = setup().await;
    let (st, took) = tap(&s, json!({ "action": "turn_on" }), vec![(30, "on", 50.0)]).await;
    assert_eq!(st["value"], "on");
    assert!(took < Duration::from_millis(200), "{took:?}");
    // Already on: the source reports nothing, and there is nothing to wait for.
    let (st, took) = tap(&s, json!({ "action": "turn_on" }), vec![]).await;
    assert_eq!(st["value"], "on");
    assert!(took < Duration::from_millis(200), "{took:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dimmer_is_answered_at_its_level_not_on_the_way_there() {
    let s = setup().await;
    let dim = json!({ "action": "set_brightness", "value": 80 });
    let (st, took) = tap(&s, dim, vec![(20, "on", 10.0), (100, "on", 80.0)]).await;
    assert_eq!(st["attributes"]["brightness"], json!(204.0));
    assert!(took < Duration::from_millis(300), "{took:?}");
    // It stops elsewhere: that is the answer, a moment after its report.
    let dim = json!({ "action": "set_brightness", "value": 5 });
    let (st, took) = tap(&s, dim, vec![(20, "on", 10.0)]).await;
    assert_eq!(st["attributes"]["brightness"], json!(26.0));
    assert!(took < Duration::from_millis(1000), "{took:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tap_with_no_report_is_answered_after_a_while() {
    let s = setup().await;
    let (st, took) = tap(&s, json!({ "action": "turn_on" }), vec![]).await;
    assert_eq!(st["value"], "off");
    assert!(took >= Duration::from_secs(2), "{took:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_room_command_reaches_its_source_in_one_go() {
    let (r, fake, token) = setup().await;
    let said = call(&r, &token, "POST", "/v1/voice", json!({ "text": "turn off the lights", "room": "Kitchen" })).await;
    assert_eq!((&said["ok"], &said["source"]), (&json!(true), &json!("room")), "{said}");
    let mut done = std::mem::take(&mut *fake.done.lock().unwrap());
    assert_eq!(done.len(), 1, "{done:?}");
    done[0].sort();
    assert_eq!(done[0], ["light.sink", "light.stove", "light.table"]);

    // One light that fails is named; the others still count.
    let said = call(&r, &token, "POST", "/v1/voice", json!({ "text": "turn on the lights", "room": "Kitchen" })).await;
    assert_eq!(said["ok"], false);
    let say = said["say"].as_str().unwrap();
    assert!(say.contains("Stove") && say.contains("source unreachable"), "{say}");
}
