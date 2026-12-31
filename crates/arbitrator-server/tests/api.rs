//! The HTTP API against a fake source, with no network.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use arbitrator_api::{EdgeTried, EdgeTry, Home, JoinCode, Joined, RefreshReport, RoomEdge};
use arbitrator_connectors::{Connector, ConnectorError, Household, LayoutSync};
use arbitrator_core::{
    clients, db, Action, DiscoveredArea, DiscoveredDevice, DiscoveredEntity, Discovery, EntityState, LayoutChange,
    MovedEntity, Outcome, HomePlace, OwnPhone, PhoneMove, SourcePeople, Travel, SourcePerson, SourcePhone,
};
use arbitrator_server::{
    presence::{edges::Edges, load_floors},
    router, App,
};
use async_trait::async_trait;
use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    Router,
};
use tower::ServiceExt;

struct Fake {
    down: AtomicBool,
    /// Room and floor changes written back, in order.
    layout: Mutex<Vec<LayoutChange>>,
    /// The phone each person is followed by.
    phones: Mutex<Vec<(String, String)>>,
    /// Phones that report themselves, and what they said last.
    own: Mutex<Vec<(String, Option<PhoneMove>)>>,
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
        if self.down.load(Ordering::SeqCst) {
            return Err(ConnectorError::Unreachable("test".into()));
        }
        Ok(Discovery {
            floors: vec![],
            areas: vec![DiscoveredArea { external_id: "k".into(), name: "Kitchen".into(), floor: None, aliases: vec![] }],
            entities: vec![DiscoveredEntity {
                external_id: "light.k".into(),
                name: "Kitchen light".into(),
                domain: "light".into(),
                device: Some(DiscoveredDevice { external_id: "d".into(), name: "Kitchen light".into(), area: Some("k".into()) }),
                area: None,
                actions: vec!["turn_on".into(), "turn_off".into()],
                via: vec![],
                hidden: false,
                controls: None,
                state: Some(EntityState { value: "on".into(), attributes: Default::default(), changed: None }),
            }],
        })
    }
    async fn execute(&self, _: &Action) -> Result<Outcome, ConnectorError> {
        Err(ConnectorError::Unsupported)
    }
    fn layout(&self) -> Option<&dyn LayoutSync> {
        Some(self)
    }
    fn household(&self) -> Option<&dyn Household> {
        Some(self)
    }
}

#[async_trait]
impl Household for Fake {
    async fn people(&self) -> Result<SourcePeople, ConnectorError> {
        let linked = self.phones.lock().unwrap().clone();
        let people = linked
            .into_iter()
            .map(|(name, phone)| SourcePerson { external_id: format!("person.{}", name.to_lowercase()), name, home: Some(false), phones: vec![phone] })
            .collect();
        let phones = vec![SourcePhone { external_id: "device_tracker.pixel".into(), name: "Pixel".into(), home: Some(false) }];
        Ok(SourcePeople { people, phones })
    }
    async fn link_phone(&self, _: Option<&str>, name: &str, phone: Option<&str>) -> Result<(), ConnectorError> {
        let mut phones = self.phones.lock().unwrap();
        phones.retain(|(n, _)| n != name);
        phones.extend(phone.map(|p| (name.to_string(), p.to_string())));
        Ok(())
    }
    async fn home_place(&self) -> Result<HomePlace, ConnectorError> {
        Ok(HomePlace { lat: 1.0, lon: 2.0, radius_m: 100.0 })
    }
    async fn add_phone(&self, phone: &OwnPhone, _: Option<&str>) -> Result<(), ConnectorError> {
        self.own.lock().unwrap().push((phone.name.clone(), None));
        Ok(())
    }
    async fn phone_moved(&self, phone: &OwnPhone, to: PhoneMove) -> Result<bool, ConnectorError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(ConnectorError::Unreachable("test".into()));
        }
        let mut own = self.own.lock().unwrap();
        let known = own.iter_mut().find(|(n, _)| *n == phone.name);
        Ok(known.map(|p| p.1 = Some(to)).is_some())
    }
    async fn remove_phone(&self, phone: &OwnPhone) -> Result<(), ConnectorError> {
        self.own.lock().unwrap().retain(|(n, _)| *n != phone.name);
        Ok(())
    }
}

#[async_trait]
impl LayoutSync for Fake {
    async fn apply_layout(&self, change: &LayoutChange) -> Result<Option<String>, ConnectorError> {
        self.layout.lock().unwrap().push(change.clone());
        Ok(match change {
            LayoutChange::CreateFloor { .. } => Some("top".to_string()),
            LayoutChange::CreateRoom { .. } => Some("new_room".to_string()),
            _ => None,
        })
    }
}

fn setup() -> (Router, Arc<App>, Arc<Fake>, String) {
    let conn = db::open_in_memory().unwrap();
    let token = clients::add_client(&conn, "test", 0).unwrap();
    let fake = Arc::new(Fake { down: AtomicBool::new(false), layout: Mutex::new(Vec::new()), phones: Mutex::default(), own: Mutex::default() });
    let app = App::new(conn, vec![fake.clone() as Arc<dyn Connector>], 30, Default::default()).unwrap();
    (router(app.clone()), app, fake, token)
}

fn req(method: &str, uri: &str, token: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    b.body(Body::empty()).unwrap()
}

async fn body<T: serde::de::DeserializeOwned>(r: axum::response::Response) -> T {
    serde_json::from_slice(&to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap()
}

#[tokio::test]
async fn routes_need_a_valid_token_except_health() {
    let (r, _, _, _) = setup();
    assert_eq!(r.clone().oneshot(req("GET", "/v1/health", None)).await.unwrap().status(), StatusCode::OK);
    let res = r.clone().oneshot(req("GET", "/v1/home", None)).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body::<serde_json::Value>(res).await["code"], "unauthorized");
    let res = r.oneshot(req("POST", "/v1/refresh", Some("arb_nope"))).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn refresh_fills_home_and_etag_saves_the_second_pull() {
    let (r, _, _, token) = setup();
    let empty: Home = body(r.clone().oneshot(req("GET", "/v1/home", Some(&token))).await.unwrap()).await;
    assert!(empty.devices.is_empty());

    let res = r.clone().oneshot(req("POST", "/v1/refresh", Some(&token))).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let report: RefreshReport = body(res).await;
    assert!(report.sources[0].ok);
    assert_eq!(report.sources[0].devices_added, 1);

    let res = r.clone().oneshot(req("GET", "/v1/home", Some(&token))).await.unwrap();
    let etag = res.headers()[header::ETAG].to_str().unwrap().to_string();
    let home: Home = body(res).await;
    assert_eq!(home.rooms[0].name, "Kitchen");
    assert_eq!(home.devices[0].name, "Kitchen light");
    assert_eq!(home.devices[0].room_id, Some(home.rooms[0].id));
    assert_eq!(home.devices[0].entities[0].state.as_ref().unwrap().value, "on");

    let mut again = req("GET", "/v1/home", Some(&token));
    again.headers_mut().insert(header::IF_NONE_MATCH, etag.parse().unwrap());
    let res = r.oneshot(again).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_MODIFIED);
    assert!(to_bytes(res.into_body(), 1024).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_source_keeps_the_last_good_data() {
    let (r, app, fake, token) = setup();
    app.refresh().await.unwrap();
    fake.down.store(true, Ordering::SeqCst);
    let report: RefreshReport = body(r.clone().oneshot(req("POST", "/v1/refresh", Some(&token))).await.unwrap()).await;
    assert!(!report.sources[0].ok);
    assert_eq!(report.sources[0].error.as_deref(), Some("source_unreachable"));
    let home: Home = body(r.oneshot(req("GET", "/v1/home", Some(&token))).await.unwrap()).await;
    assert_eq!(home.devices.len(), 1);
    let status: String = app.db(|c| c.query_row("SELECT status FROM sources", [], |r| r.get(0))).await.unwrap();
    assert_eq!(status, "error");
}

fn json_req(method: &str, uri: &str, token: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn devices_can_be_renamed_hidden_and_read_back() {
    let (r, app, _, token) = setup();
    app.refresh().await.unwrap();
    let home: Home = body(r.clone().oneshot(req("GET", "/v1/home", Some(&token))).await.unwrap()).await;
    let id = home.devices[0].id;

    let patch = serde_json::json!({ "name": "Island", "aliases": ["island light"], "hidden": true });
    let res = r.clone().oneshot(json_req("PATCH", &format!("/v1/devices/{id}"), &token, patch)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let d: arbitrator_api::Device = body(res).await;
    assert_eq!((d.name.as_str(), d.hidden), ("Island", true));
    assert_eq!(d.aliases, ["island light"]);

    let home: Home = body(r.clone().oneshot(req("GET", "/v1/home", Some(&token))).await.unwrap()).await;
    assert!(home.devices.is_empty());
    let home: Home =
        body(r.clone().oneshot(req("GET", "/v1/home?include_hidden=true", Some(&token))).await.unwrap()).await;
    assert_eq!(home.devices[0].name, "Island");
    let res = r.clone().oneshot(req("GET", &format!("/v1/devices/{id}"), Some(&token))).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let res = r.clone().oneshot(req("GET", "/v1/devices/999", Some(&token))).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let bad = serde_json::json!({ "room_id": 999 });
    let res = r.clone().oneshot(json_req("PATCH", &format!("/v1/devices/{id}"), &token, bad)).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body::<serde_json::Value>(res).await["code"], "unknown_room");
    let res = r
        .clone()
        .oneshot(json_req("PATCH", &format!("/v1/devices/{id}"), &token, serde_json::json!({ "hidden": "yes" })))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    // Unauthenticated edits are refused like everything else.
    let mut anon = json_req("PATCH", &format!("/v1/devices/{id}"), &token, serde_json::json!({ "name": "x" }));
    anon.headers_mut().remove(header::AUTHORIZATION);
    assert_eq!(r.oneshot(anon).await.unwrap().status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn rooms_can_be_renamed() {
    let (r, app, _, token) = setup();
    app.refresh().await.unwrap();
    let home: Home = body(r.clone().oneshot(req("GET", "/v1/home", Some(&token))).await.unwrap()).await;
    let id = home.rooms[0].id;
    let res = r
        .oneshot(json_req("PATCH", &format!("/v1/rooms/{id}"), &token, serde_json::json!({ "aliases": ["cookhouse"] })))
        .await
        .unwrap();
    let room: arbitrator_api::Room = body(res).await;
    assert_eq!((room.name.as_str(), room.aliases.clone()), ("Kitchen", vec!["cookhouse".to_string()]));
}

#[tokio::test]
async fn facts_round_trip_and_have_a_limit() {
    let (r, _, _, token) = setup();
    let empty: arbitrator_api::Facts = body(r.clone().oneshot(req("GET", "/v1/facts", Some(&token))).await.unwrap()).await;
    assert!(empty.facts.is_empty());
    assert_eq!(empty.max_chars, 4000);

    let res = r
        .clone()
        .oneshot(json_req("PUT", "/v1/facts", &token, serde_json::json!({ "facts": ["Trash day is Tuesday", " "] })))
        .await
        .unwrap();
    let saved: arbitrator_api::Facts = body(res).await;
    assert_eq!(saved.facts, ["Trash day is Tuesday"]);

    let long = serde_json::json!({ "facts": ["x".repeat(4001)] });
    let res = r.oneshot(json_req("PUT", "/v1/facts", &token, long)).await.unwrap();
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body::<serde_json::Value>(res).await["code"], "facts_too_long");
}

#[tokio::test]
async fn only_a_scanner_with_a_problem_can_be_dismissed() {
    let (r, _, _, token) = setup();
    let post = |path: &str, v: serde_json::Value| r.clone().oneshot(json_req("POST", path, &token, v));
    post("/v1/presence/report", serde_json::json!({ "room": "Office", "beacon": "1111-2222", "rssi": -55.0 })).await.unwrap();
    let p: serde_json::Value = body(r.clone().oneshot(req("GET", "/v1/presence", Some(&token))).await.unwrap()).await;
    assert!(p.get("troubles").is_none(), "costs nothing while all is well");
    let res = post("/v1/presence/scanner/dismiss", serde_json::json!({ "room": "Office" })).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_scanners_light_is_switched_in_the_answer_to_its_report() {
    let (r, _, _, token) = setup();
    let post = |path: &str, v: serde_json::Value| r.clone().oneshot(json_req("POST", path, &token, v));
    let report = |room: &str, led: Option<bool>| {
        let mut v = serde_json::json!({ "room": room, "beacon": "1111-2222", "rssi": -55.0 });
        if let Some(on) = led {
            v["led"] = on.into();
        }
        post("/v1/presence/report", v)
    };
    let off = serde_json::json!({ "room": "Bedroom", "led": false });

    // One that says nothing about a light has none to switch.
    let rep: serde_json::Value = body(report("Bedroom", None).await.unwrap()).await;
    assert!(rep.get("led").is_none());
    assert_eq!(post("/v1/presence/scanner", off.clone()).await.unwrap().status(), StatusCode::NOT_FOUND);

    let rep: serde_json::Value = body(report("Bedroom", Some(true)).await.unwrap()).await;
    assert!(rep.get("led").is_none(), "nothing picked yet");
    assert_eq!(post("/v1/presence/scanner", off).await.unwrap().status(), StatusCode::NO_CONTENT);
    let p: arbitrator_api::Presence = body(r.clone().oneshot(req("GET", "/v1/presence", Some(&token))).await.unwrap()).await;
    assert_eq!(p.scanners[0].led, Some(false));

    // The scanner reads only the start of the answer.
    let res = report("Bedroom", Some(true)).await.unwrap();
    let text = String::from_utf8(axum::body::to_bytes(res.into_body(), 1 << 16).await.unwrap().to_vec()).unwrap();
    assert!(text.find("\"led\":false").is_some_and(|at| at < 128), "{text}");
}

#[tokio::test]
async fn scanners_place_phones_and_only_names_are_saved() {
    let (r, app, _, token) = setup();
    let post = |path: &str, v: serde_json::Value| r.clone().oneshot(json_req("POST", path, &token, v));

    let res = post("/v1/presence/register", serde_json::json!({ "beacon": "1111-2222", "person": "Enoch" })).await.unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let res = post("/v1/presence/report", serde_json::json!({ "room": "Office", "beacon": "1111-2222", "rssi": -55.0 }))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let rep: serde_json::Value = body(res).await;
    assert_eq!(rep["room"], "Office");
    assert_eq!(rep["changed"], true);
    assert_eq!(rep["person"], "Enoch");

    let p: arbitrator_api::Presence = body(r.clone().oneshot(req("GET", "/v1/presence", Some(&token))).await.unwrap()).await;
    assert_eq!(p.people.len(), 1);
    assert_eq!(p.people[0].name.as_deref(), Some("Enoch"));
    assert_eq!(p.people[0].room.as_deref(), Some("Office"));
    assert_eq!(p.people[0].scanners[0].rssi, -55.0);
    assert_eq!(p.scanners[0].room, "Office");
    assert_eq!(p.changes[0].to.as_deref(), Some("Office"));

    // The older phone app's one-phone view.
    let one: serde_json::Value =
        body(r.clone().oneshot(req("GET", "/v1/presence/phone?beacon=1111-2222", Some(&token))).await.unwrap()).await;
    assert_eq!(one["room"], "Office");
    assert_eq!(one["occupants"]["Enoch"], "Office");

    // Sitting still, then "I'm here" and a hand-set name.
    let res = post("/v1/presence/motion", serde_json::json!({ "beacon": "1111-2222", "moving": false, "climb_m": 0.5 }))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let res = post("/v1/presence/mark", serde_json::json!({ "room": "Office" })).await.unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let res = post("/v1/presence/room", serde_json::json!({ "beacon": "1111-2222", "room": "Loft" })).await.unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let res = post("/v1/presence/name", serde_json::json!({ "beacon": "1111-2222", "name": "Dad" })).await.unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let p: arbitrator_api::Presence = body(r.clone().oneshot(req("GET", "/v1/presence", Some(&token))).await.unwrap()).await;
    assert_eq!(p.people[0].name.as_deref(), Some("Dad"));
    assert_eq!(p.people[0].room.as_deref(), Some("Loft"));

    let saved = app.db(|c| arbitrator_core::phones::list(c)).await.unwrap();
    assert_eq!(saved, vec![arbitrator_core::phones::Phone { beacon: "1111-2222".into(), name: "Dad".into(), custom: true }]);

    let res = post("/v1/presence/forget", serde_json::json!({ "beacon": "1111-2222" })).await.unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert!(app.db(|c| arbitrator_core::phones::list(c)).await.unwrap().is_empty());
    let p: arbitrator_api::Presence = body(r.clone().oneshot(req("GET", "/v1/presence", Some(&token))).await.unwrap()).await;
    assert!(p.people.is_empty());
}

#[tokio::test]
async fn a_watch_answers_when_the_room_changes() {
    let (r, app, _, token) = setup();
    let report = |room: &str| {
        json_req("POST", "/v1/presence/report", &token, serde_json::json!({ "room": room, "beacon": "1111-2222", "rssi": -55.0 }))
    };
    let watch = |query: &str| {
        let (r, rq) = (r.clone(), req("GET", &format!("/v1/presence/watch?{query}"), Some(&token)));
        tokio::spawn(async move { body::<serde_json::Value>(r.oneshot(rq).await.unwrap()).await })
    };
    let soon = std::time::Duration::from_secs(5);

    // Held while the room is the one the caller knows, answered on the change.
    let held = watch("beacon=1111-2222&room=&wait_s=60");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!held.is_finished());
    r.clone().oneshot(report("Office")).await.unwrap();
    assert_eq!(tokio::time::timeout(soon, held).await.expect("answers at once").unwrap()["room"], "Office");

    // A caller that is behind, or doesn't say what it knows, hears at once.
    assert_eq!(tokio::time::timeout(soon, watch("beacon=1111-2222&room=Loft&wait_s=60")).await.unwrap().unwrap()["room"], "Office");
    assert_eq!(tokio::time::timeout(soon, watch("beacon=1111-2222&wait_s=60")).await.unwrap().unwrap()["room"], "Office");

    // No change: the same room again once the wait is over.
    assert_eq!(watch("beacon=1111-2222&room=Office&wait_s=0").await.unwrap()["room"], "Office");

    // A stopping server lets go of the held ones.
    let held = watch("beacon=1111-2222&room=Office&wait_s=60");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!held.is_finished());
    app.release_watchers();
    assert_eq!(tokio::time::timeout(soon, held).await.expect("released").unwrap()["room"], "Office");

    let res = r.oneshot(req("GET", "/v1/presence/watch?beacon=%20", Some(&token))).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_room_mark_is_saved_without_the_phone() {
    let (r, app, _, token) = setup();
    let post = |path: &str, v: serde_json::Value| r.clone().oneshot(json_req("POST", path, &token, v));
    let mark = || post("/v1/presence/mark", serde_json::json!({ "room": "Office", "beacon": "1111-2222" }));
    assert_eq!(mark().await.unwrap().status(), StatusCode::NOT_FOUND, "no scanner has heard it");
    let report = || post("/v1/presence/report", serde_json::json!({ "room": "Office", "beacon": "1111-2222", "rssi": -55.0 }));
    report().await.unwrap();
    assert_eq!(mark().await.unwrap().status(), StatusCode::NO_CONTENT);
    for _ in 0..4 {
        report().await.unwrap();
    }
    let p: arbitrator_api::Presence = body(r.clone().oneshot(req("GET", "/v1/presence", Some(&token))).await.unwrap()).await;
    assert_eq!(p.people[0].marking.as_deref(), Some("Office"));

    assert!(app.db(|c| arbitrator_core::room_marks::list(c)).await.unwrap().is_empty(), "still listening");

    // The engine runs on the real clock, so this waits it out.
    tokio::time::sleep(arbitrator_server::presence::marks::LISTEN_FOR + std::time::Duration::from_millis(500)).await;
    let want = arbitrator_core::room_marks::RoomMark { room: "Office".into(), levels: [("Office".to_string(), -55.0)].into() };
    assert_eq!(app.db(|c| arbitrator_core::room_marks::list(c)).await.unwrap(), [want]);
}

#[tokio::test]
async fn saved_marks_are_used_after_a_restart_and_can_be_forgotten() {
    let conn = db::open_in_memory().unwrap();
    let token = clients::add_client(&conn, "test", 0).unwrap();
    let mark = arbitrator_core::room_marks::RoomMark { room: "Loft".into(), levels: [("Loft".to_string(), -60.0)].into() };
    arbitrator_core::room_marks::replace(&conn, &[mark]).unwrap();
    let app = App::new(conn, vec![], 30, Default::default()).unwrap();
    let r = router(app.clone());
    let p: arbitrator_api::Presence = body(r.clone().oneshot(req("GET", "/v1/presence", Some(&token))).await.unwrap()).await;
    assert_eq!(p.marks, [arbitrator_api::MarkedRoom { room: "Loft".into(), saved: 1 }]);
    let res = r.oneshot(json_req("POST", "/v1/presence/unmark", &token, serde_json::json!({ "room": "loft" }))).await.unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert!(app.db(|c| arbitrator_core::room_marks::list(c)).await.unwrap().is_empty());
}

#[tokio::test]
async fn saved_names_come_back_after_a_restart() {
    let conn = db::open_in_memory().unwrap();
    let token = clients::add_client(&conn, "test", 0).unwrap();
    let phone = arbitrator_core::phones::Phone { beacon: "1111-2222".into(), name: "Enoch".into(), custom: false };
    arbitrator_core::phones::save(&conn, &phone, 0).unwrap();
    let r = router(App::new(conn, vec![], 30, Default::default()).unwrap());
    let p: arbitrator_api::Presence = body(r.oneshot(req("GET", "/v1/presence", Some(&token))).await.unwrap()).await;
    assert_eq!(p.people[0].name.as_deref(), Some("Enoch"));
    assert_eq!(p.people[0].room, None, "rooms are never saved");
    assert_eq!(p.people[0].last_heard_s, None);
}

#[tokio::test]
async fn presence_rejects_bad_reports() {
    let (r, _, _, token) = setup();
    let bad = [
        ("/v1/presence/report", serde_json::json!({ "room": " ", "beacon": "1-2", "rssi": -50.0 })),
        ("/v1/presence/report", serde_json::json!({ "room": "Office", "beacon": " ", "rssi": -55.0 })),
        ("/v1/presence/report", serde_json::json!({ "room": "Office", "beacon": "1-2", "rssi": 1e9 })),
        ("/v1/presence/register", serde_json::json!({ "beacon": " ", "person": "Enoch" })),
        ("/v1/presence/forget", serde_json::json!({ "beacon": "  " })),
        ("/v1/presence/mark", serde_json::json!({ "room": " " })),
        ("/v1/presence/unmark", serde_json::json!({ "room": " " })),
        ("/v1/presence/name", serde_json::json!({ "beacon": "1-2", "name": "x".repeat(41) })),
        ("/v1/presence/motion", serde_json::json!({ "beacon": "1-2", "moving": true, "climb_m": 500.0 })),
        ("/v1/presence/room", serde_json::json!({ "beacon": "1-2", "room": " " })),
    ];
    for (path, v) in bad {
        let res = r.clone().oneshot(json_req("POST", path, &token, v)).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{path}");
    }
    let res = r
        .oneshot(json_req("POST", "/v1/presence/name", &token, serde_json::json!({ "beacon": "9-9", "name": "Nobody" })))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn room_and_floor_edits_are_written_back_to_the_source() {
    let (r, app, fake, token) = setup();
    app.refresh().await.unwrap();
    let home: Home = body(r.clone().oneshot(req("GET", "/v1/home", Some(&token))).await.unwrap()).await;
    let room = home.rooms[0].id;

    // A floor made in Arbitrator is created in the source when a room goes on it.
    let res = r
        .clone()
        .oneshot(json_req("POST", "/v1/floors", &token, serde_json::json!({ "name": "Upstairs", "level": 1 })))
        .await
        .unwrap();
    let floor: arbitrator_api::Floor = body(res).await;
    let res = r
        .clone()
        .oneshot(json_req("PATCH", &format!("/v1/rooms/{room}"), &token, serde_json::json!({ "floor_id": floor.id, "name": "Loft" })))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    // Reordering then goes to the floor the source now knows.
    let res = r
        .clone()
        .oneshot(json_req("PATCH", &format!("/v1/floors/{}", floor.id), &token, serde_json::json!({ "level": 2 })))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let res = r
        .oneshot(json_req("PATCH", &format!("/v1/rooms/{room}"), &token, serde_json::json!({ "floor_id": null })))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let sent = fake.layout.lock().unwrap().clone();
    assert_eq!(
        sent,
        vec![
            LayoutChange::RenameRoom { room: "k".into(), name: "Loft".into() },
            LayoutChange::CreateFloor { name: "Upstairs".into(), level: Some(1) },
            LayoutChange::RoomFloor { room: "k".into(), floor: Some("top".into()) },
            LayoutChange::UpdateFloor { floor: "top".into(), name: None, level: Some(2) },
            LayoutChange::RoomFloor { room: "k".into(), floor: None },
        ]
    );
}

#[tokio::test]
async fn merging_rooms_moves_devices_and_merges_the_areas_in_the_source() {
    let (r, app, fake, token) = setup();
    app.refresh().await.unwrap();
    // A second area for the same room, as if the source knew it twice.
    let pantry = app
        .db(|c| {
            c.execute("INSERT INTO rooms (name, source_name, source_id, external_id) VALUES ('Pantry', 'Pantry', 'fake', 'p')", [])?;
            Ok(c.last_insert_rowid())
        })
        .await
        .unwrap();
    let home: Home = body(r.clone().oneshot(req("GET", "/v1/home", Some(&token))).await.unwrap()).await;
    let kitchen = home.rooms.iter().find(|x| x.name == "Kitchen").unwrap().id;

    let merge = |into: i64, from: i64| {
        json_req("POST", &format!("/v1/rooms/{into}/merge"), &token, serde_json::json!({ "from": from }))
    };
    let res = r.clone().oneshot(merge(pantry, pantry)).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body::<serde_json::Value>(res).await["code"], "same_room");

    // Pantry stays; the kitchen and its light fold into it.
    let res = r.clone().oneshot(merge(pantry, kitchen)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let room: arbitrator_api::Room = body(res).await;
    assert_eq!(room.aliases, ["Kitchen"]);
    assert_eq!(
        fake.layout.lock().unwrap().clone(),
        vec![LayoutChange::MergeRooms { from: "k".into(), into: "p".into(), names: vec!["Kitchen".into()] }]
    );

    // The fake source still reports the kitchen area: the light stays put.
    app.refresh().await.unwrap();
    let home: Home = body(r.oneshot(req("GET", "/v1/home", Some(&token))).await.unwrap()).await;
    assert_eq!(home.rooms.len(), 1);
    assert_eq!(home.devices[0].room_id, Some(pantry));
}

#[tokio::test]
async fn moving_a_device_is_written_back_to_its_source() {
    let (r, app, fake, token) = setup();
    app.refresh().await.unwrap();
    let (pantry, den) = app
        .db(|c| {
            c.execute("INSERT INTO rooms (name, source_name, source_id, external_id) VALUES ('Pantry', 'Pantry', 'fake', 'p')", [])?;
            let pantry = c.last_insert_rowid();
            // Made in Arbitrator: the source has never heard of it.
            c.execute("INSERT INTO rooms (name) VALUES ('Den')", [])?;
            Ok((pantry, c.last_insert_rowid()))
        })
        .await
        .unwrap();
    let home: Home = body(r.clone().oneshot(req("GET", "/v1/home", Some(&token))).await.unwrap()).await;
    let light = home.devices[0].id;
    let patch = |v: serde_json::Value| json_req("PATCH", &format!("/v1/devices/{light}"), &token, v);

    for v in [
        serde_json::json!({ "room_id": pantry }),
        serde_json::json!({ "aliases": ["lamp"] }),
        serde_json::json!({ "room_id": den }),
        serde_json::json!({ "room_id": null }),
    ] {
        assert_eq!(r.clone().oneshot(patch(v)).await.unwrap().status(), StatusCode::OK);
    }

    let moved = |room: Option<&str>| LayoutChange::MoveDevice {
        entities: vec![MovedEntity { external_id: "light.k".into(), group: Some("d".into()) }],
        room: room.map(str::to_string),
    };
    assert_eq!(
        fake.layout.lock().unwrap().clone(),
        vec![
            moved(Some("p")),
            LayoutChange::CreateRoom { name: "Den".into() },
            moved(Some("new_room")),
            moved(None),
        ]
    );
    // The new room is linked, so the next move doesn't create it again.
    let linked: (String, String) = app
        .db(move |c| Ok(c.query_row("SELECT source_id, external_id FROM rooms WHERE id = ?1", [den], |r| Ok((r.get(0)?, r.get(1)?)))?))
        .await
        .unwrap();
    assert_eq!(linked, ("fake".to_string(), "new_room".to_string()));
}

#[tokio::test]
async fn automations_fallback_and_guards() {
    let (r, _app, _fake, token) = setup();
    // Requires bearer auth.
    assert_eq!(r.clone().oneshot(req("GET", "/v1/automations", None)).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    // Returns empty list with ha_configured = false when HA REST isn't set.
    let resp = r.clone().oneshot(req("GET", "/v1/automations", Some(&token))).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let data: arbitrator_api::AutomationsResponse = body(resp).await;
    assert!(!data.ha_configured);
    assert!(data.automations.is_empty());

    // Refuses creating without HA REST configured.
    let spec = serde_json::json!({
        "name": "Evening porch",
        "trigger": { "kind": "sun", "event": "sunset" },
        "actions": [{ "kind": "device_action", "entity_id": "light.k", "action": "turn_on" }]
    });
    let resp = r.clone().oneshot(json_req("POST", "/v1/automations", &token, spec)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Refuses deleting arbitrary Home Assistant automations.
    let resp = r
        .clone()
        .oneshot(req("DELETE", "/v1/automations/my_handwritten_rule", Some(&token)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Legacy homevoice_* delete is allowed past ID validation (then hits automations_off).
    let resp = r
        .oneshot(req("DELETE", "/v1/automations/homevoice_arriving_home", Some(&token)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn a_room_edge_is_set_between_two_rooms_on_a_floor() {
    let (r, app, _, token) = setup();
    let post = |path: &str, v: serde_json::Value| r.clone().oneshot(json_req("POST", path, &token, v));
    let presence = |uri: &'static str| {
        let sent = r.clone().oneshot(req("GET", uri, Some(&token)));
        async { body::<arbitrator_api::Presence>(sent.await.unwrap()).await }
    };
    app.db(|c| {
        c.execute_batch(
            "INSERT INTO floors (id, house_id, name, level) VALUES (11, 1, 'Up', 1), (12, 1, 'Top', 2);
             INSERT INTO rooms (name, source_name, house_id, floor_id) VALUES ('Hall', 'Hall', 1, 11), ('Den', 'Den', 1, 11), ('Attic', 'Attic', 1, 12);",
        )
    })
    .await
    .unwrap();
    load_floors(&app).await;
    for (room, rssi) in [("Hall", -60.0), ("Den", -65.0), ("Attic", -80.0)] {
        post("/v1/presence/report", serde_json::json!({ "room": room, "beacon": "1111-2222", "rssi": rssi })).await.unwrap();
    }
    let edge = |room: &str, next_to: &str, db: f64| RoomEdge { room: room.into(), next_to: next_to.into(), db };
    let set = |e: RoomEdge| post("/v1/presence/edge", serde_json::to_value(e).unwrap());
    let p = presence("/v1/presence").await;
    assert_eq!(p.edges, [edge("Den", "Hall", 0.0)]);
    assert!(p.people[0].choice.is_none(), "only when asked for");

    assert_eq!(set(edge("Den", "Attic", 5.0)).await.unwrap().status(), StatusCode::NOT_FOUND, "another floor");
    assert_eq!(set(edge("Den", "Hall", 21.0)).await.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(set(edge("hall", "Den", -9.0)).await.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(app.db(|c| Edges::load(c)).await.unwrap().between("Den", "Hall"), 9.0, "saved");
    let p = presence("/v1/presence?why=1").await;
    assert_eq!(p.edges, [edge("Den", "Hall", 9.0)]);
    let choice = p.people[0].choice.as_ref().unwrap();
    assert_eq!((choice.rooms[0].room.as_str(), choice.rooms[0].lead_db), ("Den", 4.0));

    // What the reports above would have given: the hall as it was, or the den.
    let ask = EdgeTry { beacon: "1111-2222".into(), edge: edge("Den", "Hall", 0.0) };
    let res = post("/v1/presence/edge/try", serde_json::to_value(ask).unwrap()).await.unwrap();
    let tried: EdgeTried = body(res).await;
    let rooms = |l: &[arbitrator_api::RoomSince]| l.iter().map(|s| s.room.clone()).collect::<Vec<_>>();
    assert_eq!((rooms(&tried.saved), rooms(&tried.tried)), (vec!["Hall".to_string()], vec!["Hall".to_string()]));
    assert_eq!(presence("/v1/presence").await.edges[0].db, 9.0, "trying saves nothing");
}

#[tokio::test]
async fn a_phone_that_reports_itself_is_passed_on_unless_it_is_still_heard() {
    let (r, _, fake, token) = setup();
    let send = |method: &str, uri: &str, v: serde_json::Value| {
        let sent = r.clone().oneshot(json_req(method, uri, &token, v));
        async { sent.await.unwrap() }
    };
    let watch = |on: bool| send("PUT", "/v1/presence/home-watch", serde_json::json!({ "beacon": "1111-2222", "on": on }));
    let moved = |home: bool| send("POST", "/v1/presence/home", serde_json::json!({ "beacon": "1111-2222", "home": home, "by": if home { Some("driving") } else { None } }));
    let said = || fake.own.lock().unwrap().clone();
    let sam = |home| vec![("Sam".to_string(), home)];

    assert_eq!(watch(true).await.status(), StatusCode::NOT_FOUND, "nobody's phone yet");
    send("POST", "/v1/presence/register", serde_json::json!({ "beacon": "1111-2222", "person": "Sam" })).await;
    let circle: arbitrator_api::HomeCircle = body(watch(true).await).await;
    assert_eq!((circle.lat, circle.lon, circle.radius_m), (1.0, 2.0, 100.0));
    assert_eq!(said(), sam(None));
    assert_eq!(moved(true).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(said(), sam(Some(PhoneMove::Arrived { by: Some(Travel::Driving), own_car: None })));

    // GPS drifts while the phone is in the house.
    send("POST", "/v1/presence/report", serde_json::json!({ "room": "Office", "beacon": "1111-2222", "rssi": -50.0 })).await;
    assert_eq!(moved(false).await.status(), StatusCode::CONFLICT);
    assert_eq!(said(), sam(Some(PhoneMove::Arrived { by: Some(Travel::Driving), own_car: None })));

    // Not heard any more.
    send("POST", "/v1/presence/forget", serde_json::json!({ "beacon": "1111-2222" })).await;
    send("POST", "/v1/presence/register", serde_json::json!({ "beacon": "1111-2222", "person": "Sam" })).await;
    fake.down.store(true, Ordering::SeqCst);
    assert_eq!(moved(false).await.status(), StatusCode::BAD_GATEWAY, "the phone tries again");
    fake.down.store(false, Ordering::SeqCst);
    assert_eq!(moved(false).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(said(), sam(Some(PhoneMove::Left)));

    // Removed at the source meanwhile: added again.
    fake.own.lock().unwrap().clear();
    assert_eq!(moved(true).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(said(), sam(Some(PhoneMove::Arrived { by: Some(Travel::Driving), own_car: None })));
    assert_eq!(watch(false).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(said(), []);
}

#[tokio::test]
async fn a_phone_is_linked_to_someone_and_leaving_takes_them_out_of_their_room() {
    let (r, app, _, token) = setup();
    let send = |method: &str, uri: &str, v: serde_json::Value| r.clone().oneshot(json_req(method, uri, &token, v));
    send("POST", "/v1/presence/register", serde_json::json!({ "beacon": "1111-2222", "person": "Sam" })).await.unwrap();
    send("POST", "/v1/presence/room", serde_json::json!({ "beacon": "1111-2222", "room": "Office" })).await.unwrap();
    let room = || async {
        let p: arbitrator_api::Presence = body(r.clone().oneshot(req("GET", "/v1/presence", Some(&token))).await.unwrap()).await;
        p.people[0].room.clone()
    };
    assert_eq!(room().await.as_deref(), Some("Office"));

    let all: arbitrator_api::HomePeople = body(r.clone().oneshot(req("GET", "/v1/people", Some(&token))).await.unwrap()).await;
    assert_eq!((all.people[0].name.as_str(), all.people[0].home, all.people[0].phones.len()), ("Sam", None, 0));
    assert_eq!((all.phones[0].name.as_str(), all.phones[0].of.as_deref()), ("Pixel", None));

    let link = |name: &str| send("PUT", "/v1/people/phone", serde_json::json!({ "name": name, "phone": "device_tracker.pixel" }));
    assert_eq!(link("Nobody").await.unwrap().status(), StatusCode::NOT_FOUND);
    let all: arbitrator_api::HomePeople = body(link("Sam").await.unwrap()).await;
    assert_eq!((all.people[0].home, all.people[0].phones.as_slice()), (Some(false), &["device_tracker.pixel".to_string()][..]));
    assert_eq!(all.phones[0].of.as_deref(), Some("Sam"));

    // What the source says when its subscription starts counts too.
    arbitrator_server::presence::household::catch_up(&app, "fake").await;
    assert_eq!(room().await, None);
}

#[tokio::test]
async fn a_code_lets_one_device_in() {
    let (r, app, _, token) = setup();
    let join = |code: &str| {
        Request::builder()
            .method("POST")
            .uri("/v1/clients/join")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::json!({ "code": code, "device": "Pixel 9" }).to_string()))
            .unwrap()
    };
    // Only a device that is in can ask for one.
    let res = r.clone().oneshot(req("POST", "/v1/clients/code", None)).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let made: JoinCode = body(r.clone().oneshot(req("POST", "/v1/clients/code", Some(&token))).await.unwrap()).await;
    assert_eq!(made.valid_s, 1200);
    // An invite's page needs no token, and neither has nor takes a code.
    let res = r.clone().oneshot(req("GET", "/v1/join", None)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(res.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/html"));

    let res = r.clone().oneshot(join("22222222")).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(body::<serde_json::Value>(res).await["code"], "bad_code");

    let joined: Joined = body(r.clone().oneshot(join(&made.code.to_lowercase())).await.unwrap()).await;
    assert_ne!(joined.token, token);
    let res = r.clone().oneshot(req("GET", "/v1/home", Some(&joined.token))).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(r.oneshot(join(&made.code)).await.unwrap().status(), StatusCode::FORBIDDEN);

    // It can be revoked on its own.
    let names = app.db(|c| clients::list_clients(c)).await.unwrap();
    assert!(names.iter().any(|c| c.name == "Pixel 9"));
}
