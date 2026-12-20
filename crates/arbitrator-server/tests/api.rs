//! The HTTP API against a fake source, with no network.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use arbitrator_api::{Home, RefreshReport};
use arbitrator_connectors::{Connector, ConnectorError, LayoutSync};
use arbitrator_core::{
    clients, db, Action, DiscoveredArea, DiscoveredDevice, DiscoveredEntity, Discovery, EntityState, LayoutChange,
    MovedEntity, Outcome,
};
use arbitrator_server::{router, App};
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
    let fake = Arc::new(Fake { down: AtomicBool::new(false), layout: Mutex::new(Vec::new()) });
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
async fn presence_is_off_without_meathandler() {
    let (app, _, _, token) = setup();
    let r = app.oneshot(req("GET", "/v1/presence", Some(&token))).await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let e: arbitrator_api::ApiError = body(r).await;
    assert_eq!(e.code, "presence_off");
}

#[tokio::test]
async fn presence_comes_from_meathandler() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let served = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = [0u8; 2048];
        let n = s.read(&mut buf).unwrap();
        let body = r#"{"people":[{"beacon":"1111-2222","person":"Enoch","room":"Office","last_heard_s":2,"scanners":[{"room":"Office","rssi":-55.0,"age_s":2,"fresh":true}]}]}"#;
        write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        String::from_utf8_lossy(&buf[..n]).to_string()
    });
    let conn = db::open_in_memory().unwrap();
    let token = clients::add_client(&conn, "test", 0).unwrap();
    let voice = arbitrator_server::voice::VoiceConfig {
        presence: Some(arbitrator_server::presence::PresenceSource { url, token: "mh-secret".into() }),
        ..Default::default()
    };
    let app = App::new(conn, vec![], 30, voice).unwrap();
    let r = router(app).oneshot(req("GET", "/v1/presence", Some(&token))).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let p: arbitrator_api::Presence = body(r).await;
    assert_eq!(p.people[0].name.as_deref(), Some("Enoch"));
    assert_eq!(p.people[0].scanners[0].rssi, -55.0);
    let request = served.join().unwrap();
    assert!(request.starts_with("GET /api/voice/presence?all=1 "));
    assert!(request.to_lowercase().contains("authorization: bearer mh-secret"));
}

#[tokio::test]
async fn phone_motion_is_passed_on_to_meathandler() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let served = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut got = Vec::new();
        let mut buf = [0u8; 2048];
        // Headers and the small body may arrive in separate reads.
        while !String::from_utf8_lossy(&got).contains("climb_m") {
            let n = s.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        let body = r#"{"ok":true}"#;
        write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        String::from_utf8_lossy(&got).to_string()
    });
    let conn = db::open_in_memory().unwrap();
    let token = clients::add_client(&conn, "test", 0).unwrap();
    let voice = arbitrator_server::voice::VoiceConfig {
        presence: Some(arbitrator_server::presence::PresenceSource { url, token: "mh-secret".into() }),
        ..Default::default()
    };
    let r = router(App::new(conn, vec![], 30, voice).unwrap());
    let res = r
        .clone()
        .oneshot(json_req("POST", "/v1/presence/motion", &token, serde_json::json!({ "beacon": "1-2", "moving": true, "climb_m": 2.5 })))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let request = served.join().unwrap();
    assert!(request.starts_with("POST /api/voice/presence/motion "));
    assert!(request.to_lowercase().contains("authorization: bearer mh-secret"));
    assert!(request.contains(r#""climb_m":2.5"#) && request.contains(r#""moving":true"#));

    let res = r
        .clone()
        .oneshot(json_req("POST", "/v1/presence/register", &token, serde_json::json!({ "beacon": "1-2", "person": " " })))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let res = r
        .clone()
        .oneshot(json_req("POST", "/v1/presence/forget", &token, serde_json::json!({ "beacon": "  " })))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let long = "x".repeat(41);
    let res = r
        .oneshot(json_req("POST", "/v1/presence/name", &token, serde_json::json!({ "beacon": "1-2", "name": long })))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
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
