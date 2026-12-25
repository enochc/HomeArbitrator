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

impl Fake {
    /// Report back for an action on `id`, as `reports` says.
    fn report(&self, id: &str) {
        let tx = self.push.lock().unwrap().clone().expect("subscribed");
        let (id, reports) = (id.to_string(), self.reports.lock().unwrap().clone());
        tokio::spawn(async move {
            for (ms, value, percent) in reports {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                let change = StateChange { source: "fake".into(), external_id: id.clone(), state: state(value, percent) };
                let _ = tx.send(Push::Change(change)).await;
            }
        });
    }

    /// The entities each `execute_all` since the last call was for, sorted.
    fn sent(&self) -> Vec<Vec<String>> {
        let mut sent = std::mem::take(&mut *self.done.lock().unwrap());
        sent.iter_mut().for_each(|s| s.sort());
        sent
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
        self.report(&a.external_id);
        Ok(Outcome { ok: true })
    }
    async fn execute_all(&self, actions: &[Action]) -> Vec<Result<Outcome, ConnectorError>> {
        self.done.lock().unwrap().push(actions.iter().map(|a| a.external_id.clone()).collect());
        let broken = |a: &Action| a.external_id == "light.stove" && a.action == "turn_on";
        let answer = |a: &Action| {
            if broken(a) {
                return Err(ConnectorError::Unreachable("test".into()));
            }
            self.report(&a.external_id);
            Ok(Outcome { ok: true })
        };
        actions.iter().map(answer).collect()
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
    let (status, out) = send(r, token, method, uri, body).await;
    assert_eq!(status, StatusCode::OK, "{method} {uri}: {out}");
    out
}

async fn send(r: &Router, token: &str, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = r.clone().oneshot(req).await.unwrap();
    let status = res.status();
    (status, serde_json::from_slice(&to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap())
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

/// A light's state changes on its own, and is saved.
async fn becomes(s: &(Router, Arc<Fake>, String), id: &str, value: &'static str) {
    let (r, fake, token) = s;
    let before = std::mem::replace(&mut *fake.reports.lock().unwrap(), vec![(0, value, 50.0)]);
    fake.report(id);
    *fake.reports.lock().unwrap() = before;
    let started = Instant::now();
    loop {
        let home = call(r, token, "GET", "/v1/home", Value::Null).await;
        let mut entities = home["devices"].as_array().unwrap().iter().flat_map(|d| d["entities"].as_array().unwrap());
        if entities.any(|e| e["id"] == id && e["state"]["value"] == value) {
            return;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "{id} never became {value}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The devices by name, and the room's id with its lights' ids.
async fn kitchen(s: &(Router, Arc<Fake>, String)) -> (i64, Vec<String>, impl Fn(&str) -> i64) {
    let home = call(&s.0, &s.2, "GET", "/v1/home", Value::Null).await;
    let room = &home["rooms"][0];
    let lights = room["lights"].as_array().into_iter().flatten().map(|l| l["entity_id"].as_str().unwrap().to_string());
    let devices = home["devices"].clone();
    let id = move |name: &str| devices.as_array().unwrap().iter().find(|d| d["name"] == name).unwrap()["id"].as_i64().unwrap();
    (room["id"].as_i64().unwrap(), lights.collect(), id)
}

async fn status(s: &(Router, Arc<Fake>, String), uri: &str, body: Value) -> (StatusCode, Value) {
    send(&s.0, &s.2, "POST", uri, body).await
}

/// Put a light in the room's lights, or take it out.
async fn pick(s: &(Router, Arc<Fake>, String), device: i64, on: bool) {
    call(&s.0, &s.2, "PATCH", &format!("/v1/devices/{device}"), json!({ "lights_follow": on })).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rooms_lights_switch_together_and_only_when_they_need_to() {
    let s = setup().await;
    let (room, lights, id) = kitchen(&s).await;
    assert_eq!(lights, ["light.sink", "light.stove", "light.table"]);
    pick(&s, id("Stove"), false).await;
    assert_eq!(kitchen(&s).await.1, ["light.sink", "light.table"]);

    let uri = format!("/v1/rooms/{room}/lights");
    *s.1.reports.lock().unwrap() = vec![(30, "on", 50.0)];
    let started = Instant::now();
    let out = call(&s.0, &s.2, "POST", &uri, json!({ "action": "turn_on" })).await;
    assert!(started.elapsed() < Duration::from_millis(300), "{:?}", started.elapsed());
    assert_eq!(s.1.sent(), [["light.sink", "light.table"]]);
    let shown: Vec<_> = out["devices"].as_array().unwrap().iter().map(|d| (d["id"].as_i64().unwrap(), &d["entities"][0]["state"]["value"])).collect();
    assert_eq!(shown, [(id("Sink"), &json!("on")), (id("Table"), &json!("on"))]);
    assert_eq!(out["failed"], json!([]));

    // Already so: nothing is sent, and there is nothing to wait for.
    let started = Instant::now();
    let out = call(&s.0, &s.2, "POST", &uri, json!({ "action": "turn_on" })).await;
    assert_eq!(out["devices"].as_array().unwrap().len(), 2);
    assert!(started.elapsed() < Duration::from_millis(200), "{:?}", started.elapsed());
    assert_eq!(s.1.sent(), Vec::<Vec<String>>::new());

    becomes(&s, "light.sink", "off").await;
    *s.1.reports.lock().unwrap() = vec![(10, "off", 0.0)];
    call(&s.0, &s.2, "POST", &uri, json!({ "action": "turn_off" })).await;
    assert_eq!(s.1.sent(), [["light.table"]]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_level_goes_to_the_lights_that_are_on() {
    let s = setup().await;
    let (room, ..) = kitchen(&s).await;
    let uri = format!("/v1/rooms/{room}/lights");
    let dim = json!({ "action": "set_brightness", "value": 20 });
    becomes(&s, "light.table", "on").await;
    *s.1.reports.lock().unwrap() = vec![(10, "on", 20.0)];
    call(&s.0, &s.2, "POST", &uri, dim.clone()).await;
    assert_eq!(s.1.sent(), [["light.table"]]);
    // None is on: all of them.
    becomes(&s, "light.table", "off").await;
    call(&s.0, &s.2, "POST", &uri, dim).await;
    assert_eq!(s.1.sent(), [["light.sink", "light.stove", "light.table"]]);
    // Off by the slider: a light at 0 reports no level.
    *s.1.reports.lock().unwrap() = vec![(10, "off", 0.0)];
    let started = Instant::now();
    call(&s.0, &s.2, "POST", &uri, json!({ "action": "set_brightness", "value": 0 })).await;
    assert!(started.elapsed() < Duration::from_millis(200), "{:?}", started.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn lights_that_fail_or_dont_answer_dont_hold_up_the_rest() {
    let s = setup().await;
    let (room, _, id) = kitchen(&s).await;
    let uri = format!("/v1/rooms/{room}/lights");
    becomes(&s, "light.sink", "unavailable").await;
    *s.1.reports.lock().unwrap() = vec![];
    let table = tokio::spawn({
        let fake = s.1.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            *fake.reports.lock().unwrap() = vec![(0, "on", 50.0)];
            fake.report("light.table");
        }
    });
    let started = Instant::now();
    let out = call(&s.0, &s.2, "POST", &uri, json!({ "action": "turn_on" })).await;
    assert!(started.elapsed() < Duration::from_millis(400), "{:?}", started.elapsed());
    table.await.unwrap();
    assert_eq!(out["failed"], json!([id("Stove")]));
    assert_eq!(out["devices"].as_array().unwrap().len(), 3);

    // An error only when none of them did it.
    pick(&s, id("Sink"), false).await;
    pick(&s, id("Table"), false).await;
    let (code, out) = status(&s, &uri, json!({ "action": "turn_on" })).await;
    assert_eq!((code, &out["code"]), (StatusCode::BAD_GATEWAY, &json!("source_unreachable")));
    pick(&s, id("Stove"), false).await;
    let (code, out) = status(&s, &uri, json!({ "action": "turn_on" })).await;
    assert_eq!((code, &out["code"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!("no_lights")));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_rooms_lights_dont_take() {
    let s = setup().await;
    let (room, ..) = kitchen(&s).await;
    let uri = format!("/v1/rooms/{room}/lights");
    for (body, code) in [
        (json!({ "action": "toggle" }), "unsupported_action"),
        (json!({ "action": "set_brightness" }), "invalid_request"),
        (json!({ "action": "set_brightness", "value": 101 }), "invalid_request"),
    ] {
        let (status, out) = status(&s, &uri, body.clone()).await;
        assert_eq!((status, &out["code"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!(code)), "{body}");
    }
    assert_eq!(status(&s, "/v1/rooms/99/lights", json!({ "action": "turn_on" })).await.0, StatusCode::NOT_FOUND);
    assert_eq!(s.1.sent(), Vec::<Vec<String>>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_room_command_reaches_its_source_in_one_go() {
    let s = setup().await;
    let (r, fake, token) = &s;
    for id in ["light.sink", "light.table", "light.stove"] {
        becomes(&s, id, "on").await;
    }
    *fake.reports.lock().unwrap() = vec![(0, "off", 0.0)];
    let said = call(r, token, "POST", "/v1/voice", json!({ "text": "turn off the lights", "room": "Kitchen" })).await;
    assert_eq!((&said["ok"], &said["source"]), (&json!(true), &json!("room")), "{said}");
    assert_eq!(fake.sent(), [["light.sink", "light.stove", "light.table"]]);
    for id in ["light.sink", "light.table", "light.stove"] {
        becomes(&s, id, "off").await;
    }

    // One light that fails is named; the others still count.
    *fake.reports.lock().unwrap() = vec![(0, "on", 50.0)];
    let said = call(r, token, "POST", "/v1/voice", json!({ "text": "turn on the lights", "room": "Kitchen" })).await;
    assert_eq!(said["ok"], false);
    let say = said["say"].as_str().unwrap();
    assert!(say.contains("Stove") && say.contains("source unreachable"), "{say}");
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_switches_the_lights_picked_for_the_room() {
    let s = setup().await;
    let (_, _, id) = kitchen(&s).await;
    let say = |text: &'static str| call(&s.0, &s.2, "POST", "/v1/voice", json!({ "text": text, "room": "Kitchen" }));
    pick(&s, id("Stove"), false).await;
    becomes(&s, "light.sink", "on").await;
    *s.1.reports.lock().unwrap() = vec![(0, "on", 50.0)];
    // One is on already, and some remotes only toggle.
    assert_eq!(say("turn on the lights").await["say"], "Turning on Table.");
    assert_eq!(s.1.sent(), [["light.table"]]);
    becomes(&s, "light.table", "on").await;
    let out = say("turn on the lights").await;
    assert_eq!((&out["ok"], &out["say"]), (&json!(true), &json!("The 2 lights in the Kitchen are already on.")));
    assert_eq!(s.1.sent(), Vec::<Vec<String>>::new());
    assert_eq!(say("are the lights on").await["say"], "Yes, the 2 lights in the Kitchen are on.");

    // With none picked, "the lights" still means what is there.
    pick(&s, id("Sink"), false).await;
    pick(&s, id("Table"), false).await;
    say("turn off the lights").await;
    assert_eq!(s.1.sent(), [["light.sink", "light.table"]]);
}

type Setup = (Router, Arc<Fake>, String);

/// `GET /v1/changes`, and how long it was held.
async fn changes(s: &Setup, query: &str) -> (Value, Duration) {
    let started = Instant::now();
    (call(&s.0, &s.2, "GET", &format!("/v1/changes?{query}"), Value::Null).await, started.elapsed())
}

/// A cursor for now, and the ETag of the home it goes with.
async fn in_sync(s: &Setup) -> (String, String) {
    let etag = etag(s).await;
    let (c, _) = changes(s, &format!("home={etag}&wait_s=0")).await;
    assert_eq!(c["reload"], Value::Null, "{c}");
    (c["cursor"].as_str().unwrap().to_string(), etag)
}

async fn etag(s: &Setup) -> String {
    let req = Request::get("/v1/home?include_hidden=true").header(header::AUTHORIZATION, format!("Bearer {}", s.2));
    let res = s.0.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    res.headers()[header::ETAG].to_str().unwrap().trim_matches('"').to_string()
}

fn reported(s: &Setup, id: &str, value: &'static str) {
    let before = std::mem::replace(&mut *s.1.reports.lock().unwrap(), vec![(0, value, 50.0)]);
    s.1.report(id);
    *s.1.reports.lock().unwrap() = before;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_app_hears_of_a_wall_switch_at_once() {
    let s = setup().await;
    let (cursor, _) = in_sync(&s).await;
    let ask = format!("cursor={cursor}&wait_s=20");
    let (held, ()) = tokio::join!(changes(&s, &ask), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        reported(&s, "light.table", "on");
        reported(&s, "light.sink", "on");
    });
    let (c, took) = held;
    assert!(took >= Duration::from_millis(200) && took < Duration::from_secs(2), "{took:?}");
    let devices = c["devices"].as_array().unwrap();
    let names: Vec<_> = devices.iter().map(|d| d["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Sink", "Table"], "both together, and not the third");
    assert_eq!(devices[1]["entities"][0]["state"]["value"], "on");
    // From there on, nothing happens.
    let next = c["cursor"].as_str().unwrap();
    let (c, took) = changes(&s, &format!("cursor={next}&wait_s=1")).await;
    assert!(took >= Duration::from_secs(1), "{took:?}");
    assert_eq!(c.as_object().unwrap().keys().collect::<Vec<_>>(), ["cursor"]);
    // An app that was away gets each device once, as it is now.
    reported(&s, "light.table", "off");
    becomes(&s, "light.sink", "off").await;
    becomes(&s, "light.table", "on").await;
    let (c, _) = changes(&s, &format!("cursor={next}&wait_s=0")).await;
    let on: Vec<_> = c["devices"].as_array().unwrap().iter().map(|d| d["entities"][0]["state"]["value"].clone()).collect();
    assert_eq!(on, ["off", "on"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_about_look_alikes_reaches_every_open_app() {
    let s = setup().await;
    let (_, _, id) = kitchen(&s).await;
    // Two devices of one name look alike.
    let stove = format!("/v1/devices/{}", id("Stove"));
    call(&s.0, &s.2, "PATCH", &stove, json!({ "name": "Sink" })).await;
    let found = call(&s.0, &s.2, "GET", "/v1/duplicates", Value::Null).await;
    let pair = &found.as_array().unwrap()[0];
    // Let the rename be noted before the other app starts to listen.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (cursor, etag) = in_sync(&s).await;
    let body = json!({ "a": pair["a"], "b": pair["b"] }).to_string();
    let dismiss = Request::post("/v1/duplicates/dismiss")
        .header(header::AUTHORIZATION, format!("Bearer {}", s.2))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let ask = format!("cursor={cursor}&home={etag}&wait_s=20");
    let ((c, took), done) = tokio::join!(changes(&s, &ask), s.0.clone().oneshot(dismiss));
    assert_eq!(done.unwrap().status(), StatusCode::NO_CONTENT);
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert_eq!((&c["duplicates"], &c["reload"]), (&json!([]), &Value::Null), "{c}");

    // Forgotten, for everyone: asked again.
    let next = c["cursor"].as_str().unwrap();
    assert_eq!(call(&s.0, &s.2, "DELETE", "/v1/duplicates/dismissed", Value::Null).await, found);
    let (c, _) = changes(&s, &format!("cursor={next}&home={etag}&wait_s=0")).await;
    assert_eq!(c["duplicates"], found);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_app_reloads_after_an_edit_it_did_not_make() {
    let s = setup().await;
    let (cursor, old) = in_sync(&s).await;
    let (_, _, id) = kitchen(&s).await;
    let uri = format!("/v1/devices/{}", id("Sink"));
    let ask = format!("cursor={cursor}&home={old}&wait_s=20");
    let (held, _) = tokio::join!(
        changes(&s, &ask),
        call(&s.0, &s.2, "PATCH", &uri, json!({ "name": "Basin" }))
    );
    assert_eq!(held.0["reload"], true);
    assert!(held.1 < Duration::from_secs(2), "{:?}", held.1);
    // The app that made the edit has the new home already: nothing to say.
    let new = etag(&s).await;
    let (c, _) = changes(&s, &format!("cursor={cursor}&home={new}&wait_s=0")).await;
    assert_eq!(c["reload"], Value::Null);
    // The same edit again changes nothing.
    let at = c["cursor"].as_str().unwrap();
    call(&s.0, &s.2, "PATCH", &uri, json!({ "name": "Basin" })).await;
    let (c, _) = changes(&s, &format!("cursor={at}&wait_s=1")).await;
    assert_eq!(c["reload"], Value::Null);
    // A hidden light is nobody's business.
    call(&s.0, &s.2, "PATCH", &uri, json!({ "hidden": true })).await;
    let (c, _) = changes(&s, &format!("cursor={at}&wait_s=5")).await;
    assert_eq!(c["reload"], true);
    let at = c["cursor"].as_str().unwrap();
    reported(&s, "light.sink", "on");
    let (c, _) = changes(&s, &format!("cursor={at}&wait_s=1")).await;
    assert_eq!(c["devices"], Value::Null);
    // A cursor from before a restart says nothing about what was missed.
    let (c, _) = changes(&s, "cursor=0123-4&wait_s=5").await;
    assert_eq!(c["reload"], true);
}
