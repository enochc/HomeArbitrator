//! What reaches Home Assistant when people move and rooms are renamed, checked
//! against a stand-in for its REST API.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use arbitrator_core::{clients, db, phones::Phone};
use arbitrator_server::{
    router,
    voice::{HaRest, VoiceConfig},
    App,
};
use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;

const CONFIG: &str = "/api/config/automation/config/";

/// Keeps every write, and automations by path so a GET finds them.
#[derive(Default)]
struct Ha {
    writes: Mutex<Vec<(String, Value)>>,
    configs: Mutex<HashMap<String, Value>>,
    /// What `GET /api/states` answers.
    states: Mutex<Vec<Value>>,
}

impl Ha {
    fn start() -> (Arc<Ha>, String) {
        let ha = Arc::new(Ha::default());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let h = ha.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                h.answer(stream);
            }
        });
        (ha, url)
    }

    fn answer(&self, mut stream: std::net::TcpStream) {
        let mut r = BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        if r.read_line(&mut first).unwrap_or(0) == 0 {
            return;
        }
        let mut len = 0;
        loop {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            if line.trim().is_empty() {
                break;
            }
            if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                len = n.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; len];
        r.read_exact(&mut body).unwrap();
        let mut parts = first.split_whitespace();
        let (method, path) = (parts.next().unwrap(), parts.next().unwrap().to_string());
        let mut status = "200 OK";
        let mut reply = "[]".to_string();
        if method == "GET" && path == "/api/states" {
            reply = Value::Array(self.states.lock().unwrap().clone()).to_string();
        } else if method == "POST" {
            let body: Value = serde_json::from_slice(&body).unwrap();
            if path.starts_with(CONFIG) {
                self.configs.lock().unwrap().insert(path.clone(), body.clone());
            }
            self.writes.lock().unwrap().push((path, body));
        } else if path.starts_with(CONFIG) && !self.configs.lock().unwrap().contains_key(&path) {
            status = "404 Not Found";
        }
        let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
    }

    /// Wait for `n` writes, then hand them over.
    async fn take(&self, n: usize) -> Vec<(String, Value)> {
        let start = Instant::now();
        while self.writes.lock().unwrap().len() < n {
            assert!(start.elapsed() < Duration::from_secs(10), "only got {:?}", self.writes.lock().unwrap());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        std::mem::take(&mut *self.writes.lock().unwrap())
    }
}

fn setup() -> (Router, Arc<App>, Arc<Ha>, String) {
    let (ha, url) = Ha::start();
    let conn = db::open_in_memory().unwrap();
    let token = clients::add_client(&conn, "test", 0).unwrap();
    let voice = VoiceConfig { ha: Some(HaRest { url, token: "t".into() }), ..Default::default() };
    conn.execute("INSERT INTO rooms (name, source_name, house_id) VALUES ('Loft', 'Loft', 1)", []).unwrap();
    arbitrator_core::phones::save(&conn, &Phone { beacon: "1111-2222".into(), name: "Enoch".into(), custom: false }, 0).unwrap();
    let app = App::new(conn, vec![], 30, voice).unwrap();
    (router(app.clone()), app, ha, token)
}

async fn call(r: &Router, token: &str, method: &str, uri: &str, body: Value) -> StatusCode {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    r.clone().oneshot(req).await.unwrap().status()
}

#[tokio::test(flavor = "multi_thread")]
async fn who_is_where_is_written_before_the_trigger() {
    let (r, _app, ha, token) = setup();
    let put = |room: &'static str| json!({ "beacon": "1111-2222", "room": room });
    assert!(call(&r, &token, "POST", "/v1/presence/room", put("Loft")).await.is_success());
    ha.take(2).await;

    assert!(call(&r, &token, "POST", "/v1/presence/room", put("Kitchen")).await.is_success());
    let w = ha.take(2).await;
    assert_eq!(w[0].0, "/api/states/sensor.homevoice_room");
    assert_eq!(w[0].1["attributes"]["occupants"], json!({ "Enoch": "Kitchen" }), "already out of the Loft");
    assert_eq!(w[1].0, "/api/states/sensor.homevoice_room_enoch");
    assert_eq!(w[1].1["state"], "Kitchen");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rule_follows_its_room_through_a_rename() {
    let (r, app, ha, token) = setup();
    let spec = json!({
        "name": "Loft off",
        "trigger": { "kind": "room_leave", "person": "Enoch", "room": "Loft" },
        "conditions": [{ "kind": "room_empty", "room": "Loft" }],
        "actions": [{ "kind": "delay", "seconds": 5 }]
    });
    assert_eq!(call(&r, &token, "POST", "/v1/automations", spec).await, StatusCode::OK);
    assert_eq!(ha.take(1).await[0].1["triggers"][0]["from"], "Loft");

    assert_eq!(call(&r, &token, "PATCH", "/v1/rooms/1", json!({ "name": "Attic" })).await, StatusCode::OK);
    let (path, config) = ha.take(1).await.remove(0);
    assert_eq!(path, format!("{CONFIG}arbitrator_loft_off"));
    // The scanner still says "Loft", so both names count.
    assert_eq!(config["triggers"][0]["from"], json!(["Attic", "Loft"]));
    assert!(config["conditions"][0]["value_template"].as_str().unwrap().contains("['attic', 'loft']"));
    let saved = app.db(|c| arbitrator_core::house::get_rule(c, "arbitrator_loft_off")).await.unwrap().unwrap();
    assert_eq!(saved["trigger"]["room"], "Attic");
    assert_eq!(saved["conditions"][0]["room"], "Attic");
    assert!(!saved["description"].as_str().unwrap().contains("Loft"), "{saved}");

    // Deleted in Home Assistant: a rename must not bring it back.
    ha.configs.lock().unwrap().clear();
    assert_eq!(call(&r, &token, "PATCH", "/v1/rooms/1", json!({ "name": "Top" })).await, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(ha.writes.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_rule_never_takes_an_id_home_assistant_has() {
    let (r, _app, ha, token) = setup();
    // In HA but not in Arbitrator's database, as after a database reset.
    ha.states.lock().unwrap().push(json!({
        "entity_id": "automation.loft_off",
        "state": "off",
        "attributes": { "id": "arbitrator_loft_off", "friendly_name": "Loft off" }
    }));
    let spec = json!({
        "name": "Loft off",
        "trigger": { "kind": "room_leave", "person": "Enoch", "room": "Loft" },
        "conditions": [],
        "actions": [{ "kind": "delay", "seconds": 5 }]
    });
    assert_eq!(call(&r, &token, "POST", "/v1/automations", spec).await, StatusCode::OK);
    assert_eq!(ha.take(1).await[0].0, format!("{CONFIG}arbitrator_loft_off_2"));
}
