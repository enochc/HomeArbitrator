//! What reaches Home Assistant when people move and rooms are renamed, checked
//! against a stand-in for its REST API.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use arbitrator_connectors::{Connector, ConnectorError};
use arbitrator_core::{
    clients,
    db,
    phones::Phone,
    Action, Discovery, Outcome,
};
use arbitrator_server::{
    router,
    voice::{HaRest, VoiceConfig},
    App,
};
use async_trait::async_trait;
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
    /// What `GET /api/states` answers, and the automations and people in it
    /// for a template.
    states: Mutex<Vec<Value>>,
    /// Refuse templates, as for a token that isn't an administrator's.
    no_templates: AtomicBool,
    /// How often every state was fetched.
    all_states: AtomicUsize,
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
        if path == "/api/template" {
            let wanted = |s: &&Value| s["entity_id"].as_str().unwrap().starts_with(['a', 'p']);
            reply = Value::Array(self.states.lock().unwrap().iter().filter(wanted).cloned().collect()).to_string();
            if self.no_templates.load(Ordering::SeqCst) {
                status = "401 Unauthorized";
            }
        } else if method == "GET" && path == "/api/states" {
            self.all_states.fetch_add(1, Ordering::SeqCst);
            reply = Value::Array(self.states.lock().unwrap().clone()).to_string();
        } else if method == "POST" {
            let body: Value = serde_json::from_slice(&body).unwrap();
            if path.starts_with(CONFIG) {
                self.configs.lock().unwrap().insert(path.clone(), body.clone());
            }
            self.writes.lock().unwrap().push((path, body));
        } else if method == "DELETE" && self.configs.lock().unwrap().remove(&path).is_some() {
            self.writes.lock().unwrap().push((format!("DELETE {path}"), Value::Null));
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
    setup_with(vec![])
}

fn setup_with(connectors: Vec<Arc<dyn Connector>>) -> (Router, Arc<App>, Arc<Ha>, String) {
    let (ha, url) = Ha::start();
    let conn = db::open_in_memory().unwrap();
    let token = clients::add_client(&conn, "test", 0).unwrap();
    let voice = VoiceConfig { ha: Some(HaRest { url, token: "t".into() }), ..Default::default() };
    conn.execute("INSERT INTO rooms (name, source_name, house_id) VALUES ('Loft', 'Loft', 1)", []).unwrap();
    arbitrator_core::phones::save(&conn, &Phone { beacon: "1111-2222".into(), name: "Enoch".into(), custom: false }, 0).unwrap();
    let app = App::new(conn, connectors, 30, voice).unwrap();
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
async fn a_beacon_turned_off_is_in_no_room_but_did_not_leave() {
    let (r, _app, ha, token) = setup();
    let here = json!({ "beacon": "1111-2222", "room": "Loft" });
    let me = json!({ "beacon": "1111-2222" });
    for (route, state) in [("/v1/presence/off", "unknown"), ("/v1/presence/away", "away")] {
        assert!(call(&r, &token, "POST", "/v1/presence/room", here.clone()).await.is_success());
        ha.take(2).await;
        assert_eq!(call(&r, &token, "POST", route, me.clone()).await, StatusCode::NO_CONTENT);
        let w = ha.take(2).await;
        assert_eq!(w[0].1["attributes"]["occupants"], json!({}));
        assert_eq!((&w[0].1["state"], &w[1].1["state"]), (&json!(state), &json!(state)));
    }
    assert_eq!(call(&r, &token, "POST", "/v1/presence/off", json!({ "beacon": " " })).await, StatusCode::BAD_REQUEST);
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

/// A light, and a fan with its own light, in the Loft; a plug that is not a
/// light; a lamp in the Den.
async fn add_devices(app: &Arc<App>) {
    app.db(|c| {
        c.execute_batch(
            r#"INSERT OR IGNORE INTO sources (id, kind) VALUES ('ha', 'home_assistant');
               INSERT INTO rooms (name, source_name, house_id) VALUES ('Den', 'Den', 1);
               INSERT INTO devices (id, name, source_name, room_id, kind, hidden, created_at) VALUES
                 (1, 'Lamp', 'Lamp', 1, 'light', 0, 0), (2, 'Fan', 'Fan', 1, 'fan', 0, 0),
                 (3, 'Plug', 'Plug', 1, 'switch', 0, 0), (4, 'Den lamp', 'Den lamp', 2, 'light', 0, 0);
               INSERT INTO entities (device_id, source_id, external_id, name, domain, actions, via, controls) VALUES
                 (1, 'ha', 'light.lamp', 'Lamp', 'light', '["turn_on","turn_off"]', '[]', '{}'),
                 (1, 'ha', 'light.lamp_other_route', 'Lamp', 'light', '["turn_on","turn_off"]', '[]', '{}'),
                 (2, 'ha', 'fan.fan', 'Fan', 'fan', '["turn_on","turn_off"]', '[]', '{}'),
                 (2, 'ha', 'light.fan', 'Fan light', 'light', '["turn_on","turn_off"]', '[]', '{}'),
                 (3, 'ha', 'switch.plug', 'Plug', 'switch', '["turn_on","turn_off"]', '[]', '{}'),
                 (4, 'ha', 'light.den', 'Den lamp', 'light', '["turn_on","turn_off"]', '[]', '{}');"#,
        )
    })
    .await
    .unwrap();
}

async fn automations(r: &Router, token: &str) -> Value {
    let req = Request::builder().uri("/v1/automations").header(header::AUTHORIZATION, format!("Bearer {token}")).body(Body::empty()).unwrap();
    let res = r.clone().oneshot(req).await.unwrap();
    serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap()
}

fn rule_of(list: &Value, room: i64) -> &Value {
    list["room_rules"].as_array().unwrap().iter().find(|r| r["room_id"] == room).unwrap()
}

/// The command inside the steps that switch one light.
fn command(light: &Value) -> &Value {
    &light["then"][0]["repeat"]["sequence"][1]["then"][0]
}

/// The lights a compiled light rule turns on.
fn lights_of(config: &Value) -> Vec<&str> {
    let lights = config["actions"][0]["choose"][0]["sequence"][0]["parallel"].as_array().unwrap();
    lights.iter().filter_map(|l| command(l)["target"]["entity_id"].as_str()).collect()
}

const LIGHTS: &str = "/v1/rooms/1/rules/lights_follow";
const LIGHTS_ID: &str = "arbitrator_room_rule__lights_follow_1";

#[tokio::test(flavor = "multi_thread")]
async fn a_ready_made_rule_is_switched_on_and_off_per_room() {
    let (r, app, ha, token) = setup();
    assert_eq!(call(&r, &token, "PUT", LIGHTS, json!({ "enabled": true })).await, StatusCode::UNPROCESSABLE_ENTITY, "no lights yet");
    add_devices(&app).await;
    let list = automations(&r, &token).await;
    assert_eq!(rule_of(&list, 1), &json!({ "rule": "lights_follow", "room_id": 1, "enabled": false, "controls": ["Fan light", "Lamp"], "lights": [
        { "device_id": 2, "name": "Fan light", "included": true },
        { "device_id": 1, "name": "Lamp", "included": true },
        { "device_id": 3, "name": "Plug", "included": false },
    ], "at_sunset": true, "tv_welcome": null }));

    assert_eq!(call(&r, &token, "PUT", LIGHTS, json!({ "enabled": true })).await, StatusCode::NO_CONTENT);
    let (path, config) = ha.take(1).await.remove(0);
    assert_eq!(path, format!("{CONFIG}{LIGHTS_ID}"));
    assert_eq!(config["triggers"][0]["id"], "enter");
    assert!(config["triggers"][0]["value_template"].as_str().unwrap().ends_with("select('in', ['loft']) | list | length > 0 }}"));
    assert!(config["triggers"][1]["value_template"].as_str().unwrap().ends_with("length == 0 }}"));
    let choose = &config["actions"][0]["choose"];
    // One route per light, and no plug.
    assert_eq!(lights_of(&config), ["light.fan", "light.lamp"]);
    // Only a light that is in the other state gets a command.
    for (branch, from, to, service) in [(0, "off", "on", "turn_on"), (1, "on", "off", "turn_off")] {
        let step = &choose[branch]["sequence"][0]["parallel"][0];
        assert_eq!(step["if"][0]["value_template"], format!("{{{{ not is_state('light.fan', '{to}') }}}}"));
        let tries = &step["then"][0]["repeat"];
        // One that is off the network is waited for first.
        assert_eq!(tries["sequence"][0]["wait_template"], "{{ states('light.fan') in ['on', 'off'] }}");
        assert_eq!(tries["sequence"][1]["if"], json!([{ "condition": "state", "entity_id": "light.fan", "state": from }]));
        assert_eq!(command(step)["action"], format!("homeassistant.{service}"));
        // Sent again only after the light dropped out.
        assert!(tries["until"][0]["value_template"].as_str().unwrap().starts_with("{{ states('light.fan') in ['on', 'off'] or"));
    }
    assert_eq!(choose[0]["sequence"].as_array().unwrap().len(), 2, "the lights, then it waits");
    // On only in the dark; off in the dark, or while the run that turned them on waits.
    let night = json!({ "condition": "state", "entity_id": "sun.sun", "state": "below_horizon" });
    assert_eq!(choose[0]["conditions"][1], night);
    assert_eq!(choose[1]["conditions"][2]["conditions"][0], night);
    assert!(choose[1]["conditions"][2]["conditions"][1]["value_template"].as_str().unwrap().contains("this.attributes.current"));
    assert_eq!(config["mode"], "restart");
    // The last beacon being turned off isn't someone leaving.
    assert_eq!(choose[1]["conditions"][1]["value_template"], "{{ not is_state('sensor.homevoice_room', 'unknown') }}");

    // On here, off in the other room, and not among the other automations.
    ha.states.lock().unwrap().push(json!({ "entity_id": "automation.loft_lights", "state": "on", "attributes": { "id": LIGHTS_ID } }));
    let list = automations(&r, &token).await;
    assert_eq!(rule_of(&list, 1)["enabled"], true);
    assert_eq!(rule_of(&list, 2)["enabled"], false);
    assert_eq!(list["automations"], json!([]));
    // Switched off in Home Assistant shows as off.
    ha.states.lock().unwrap()[0]["state"] = json!("off");
    assert_eq!(rule_of(&automations(&r, &token).await, 1)["enabled"], false);

    assert_eq!(call(&r, &token, "PUT", LIGHTS, json!({ "enabled": false })).await, StatusCode::NO_CONTENT);
    assert_eq!(ha.take(1).await[0].0, format!("DELETE {CONFIG}{LIGHTS_ID}"));
    ha.states.lock().unwrap().clear();
    assert_eq!(rule_of(&automations(&r, &token).await, 1)["enabled"], false);
    assert_eq!(call(&r, &token, "PUT", "/v1/rooms/1/rules/nope", json!({ "enabled": true })).await, StatusCode::NOT_FOUND);
    assert_eq!(call(&r, &token, "PUT", "/v1/rooms/9/rules/lights_follow", json!({ "enabled": true })).await, StatusCode::NOT_FOUND);
}

/// Someone already in the room at sunset gets light too, unless the room has
/// that switched off.
#[tokio::test(flavor = "multi_thread")]
async fn lights_come_on_at_sunset_unless_the_room_says_no() {
    const ROOM: &str = "/v1/rooms/1";
    let (r, app, ha, token) = setup();
    add_devices(&app).await;
    assert_eq!(call(&r, &token, "PUT", LIGHTS, json!({ "enabled": true })).await, StatusCode::NO_CONTENT);
    let with = ha.take(1).await.remove(0).1;
    assert_eq!(with["triggers"][2], json!({
        "trigger": "state", "id": "sunset", "entity_id": "sun.sun", "from": "above_horizon", "to": "below_horizon",
    }));
    assert_eq!(with["actions"][0]["choose"][0]["conditions"][0], json!({ "condition": "trigger", "id": ["enter", "sunset"] }));
    // In an empty room, sunset doesn't even start a run: that would end one
    // that waits to turn the lights off.
    let guard = &with["conditions"][0]["conditions"];
    assert_eq!(guard[0], json!({ "condition": "trigger", "id": ["enter", "leave"] }));
    assert_eq!(guard[1]["value_template"], with["triggers"][0]["value_template"], "someone is there");

    // Off for this room: only coming in and leaving are left.
    assert_eq!(call(&r, &token, "PATCH", ROOM, json!({ "lights_at_sunset": false })).await, StatusCode::OK);
    let (path, without) = ha.take(1).await.remove(0);
    assert_eq!(path, format!("{CONFIG}{LIGHTS_ID}"));
    assert_eq!(without["triggers"], json!([with["triggers"][0], with["triggers"][1]]));
    assert_eq!(without["conditions"], json!([]));
    assert_eq!(without["actions"][0]["choose"][0]["conditions"][0], json!({ "condition": "trigger", "id": "enter" }));
    assert_eq!(without["actions"][0]["choose"][0]["sequence"], with["actions"][0]["choose"][0]["sequence"]);
    let list = automations(&r, &token).await;
    assert_eq!((&rule_of(&list, 1)["at_sunset"], &rule_of(&list, 2)["at_sunset"]), (&json!(false), &json!(true)));

    // The choice outlives the rule being off, and can be made while it is.
    assert_eq!(call(&r, &token, "PUT", LIGHTS, json!({ "enabled": false })).await, StatusCode::NO_CONTENT);
    ha.take(1).await;
    assert_eq!(call(&r, &token, "PUT", LIGHTS, json!({ "enabled": true })).await, StatusCode::NO_CONTENT);
    assert_eq!(ha.take(1).await[0].1, without);
    assert_eq!(call(&r, &token, "PATCH", ROOM, json!({ "lights_at_sunset": true })).await, StatusCode::OK);
    assert_eq!(ha.take(1).await[0].1, with);
}

/// Keeps what it was asked to show, and on what.
#[derive(Default)]
struct Tvs(Mutex<Vec<(String, String)>>);

#[async_trait]
impl Connector for Tvs {
    fn id(&self) -> &str {
        "ha"
    }
    fn kind(&self) -> &'static str {
        "home_assistant"
    }
    async fn discover(&self) -> Result<Discovery, ConnectorError> {
        Ok(Discovery { floors: vec![], areas: vec![], entities: vec![] })
    }
    async fn execute(&self, a: &Action) -> Result<Outcome, ConnectorError> {
        assert_eq!(a.action, "show_message");
        self.0.lock().unwrap().push((a.external_id.clone(), a.option.clone().unwrap()));
        Ok(Outcome { ok: true })
    }
}

/// With the TV on, the lights stay off and whoever comes in is welcomed on it.
#[tokio::test(flavor = "multi_thread")]
async fn a_tv_that_is_on_welcomes_people_in_place_of_the_lights() {
    const ROOM: &str = "/v1/rooms/1";
    let tvs = Arc::new(Tvs::default());
    let (r, app, ha, token) = setup_with(vec![tvs.clone()]);
    add_devices(&app).await;
    assert_eq!(call(&r, &token, "PUT", LIGHTS, json!({ "enabled": true })).await, StatusCode::NO_CONTENT);
    let plain = ha.take(1).await.remove(0).1;
    app.db(|c| {
        c.execute_batch(
            r#"INSERT INTO devices (id, name, source_name, room_id, kind, hidden, created_at) VALUES
                 (5, 'TV', 'TV', 1, 'media_player', 0, 0);
               INSERT INTO entities (device_id, source_id, external_id, name, domain, actions, via, controls) VALUES
                 (5, 'ha', 'media_player.tv', 'TV', 'media_player', '["turn_on","turn_off","show_message"]', '[]', '{}');"#,
        )
    })
    .await
    .unwrap();
    // Offered only where there is such a TV, and off to begin with.
    let list = automations(&r, &token).await;
    assert_eq!((&rule_of(&list, 1)["tv_welcome"], &rule_of(&list, 2)["tv_welcome"]), (&json!(false), &Value::Null));

    assert_eq!(call(&r, &token, "PATCH", ROOM, json!({ "tv_welcome": true })).await, StatusCode::OK);
    let mut with = ha.take(1).await.remove(0).1;
    assert_eq!(rule_of(&automations(&r, &token).await, 1)["tv_welcome"], true);
    let turn_on_if = with["actions"][0]["choose"][0]["conditions"].as_array_mut().unwrap();
    assert_eq!(turn_on_if.pop().unwrap(), json!({ "condition": "template", "value_template":
        "{{ [states('media_player.tv')] | reject('in', ['off', 'standby', 'unavailable', 'unknown']) | list | length == 0 }}" }));
    assert_eq!(with, plain, "nothing else changes: the lights still wait for the dark");

    let state = |id: &'static str, value: &'static str| {
        app.db(move |c| {
            c.execute(
                "INSERT OR REPLACE INTO state (entity_id, value, updated_at)
                 SELECT id, ?2, 0 FROM entities WHERE external_id = ?1",
                [id, value],
            )
        })
    };
    // Goes out of the room and back in; what the TV showed by then.
    let visit = async |beacon: &str| {
        for room in ["Den", "Loft"] {
            assert!(call(&r, &token, "POST", "/v1/presence/room", json!({ "beacon": beacon, "room": room })).await.is_success());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        std::mem::take(&mut *tvs.0.lock().unwrap())
    };
    let nothing: Vec<(String, String)> = vec![];
    state("media_player.tv", "off").await.unwrap();
    assert_eq!(visit("1111-2222").await, nothing, "nobody would see it");
    // Whatever the hour: nothing here says that it is dark.
    state("media_player.tv", "playing").await.unwrap();
    let shown = |text: &str| vec![("media_player.tv".to_string(), text.to_string())];
    assert_eq!(visit("1111-2222").await, shown("Welcome, Enoch"));
    assert_eq!(visit("1111-2222").await, nothing, "not again right away");
    assert_eq!(visit("3333-4444").await, shown("Welcome"), "someone else, with no name yet");

    // The rule or the setting being off means no welcome.
    assert_eq!(call(&r, &token, "PATCH", ROOM, json!({ "tv_welcome": false })).await, StatusCode::OK);
    assert_eq!(visit("5555-6666").await, nothing);
    assert_eq!(call(&r, &token, "PATCH", ROOM, json!({ "tv_welcome": true })).await, StatusCode::OK);
    assert_eq!(call(&r, &token, "PUT", LIGHTS, json!({ "enabled": false })).await, StatusCode::NO_CONTENT);
    assert_eq!(visit("5555-6666").await, nothing);
}

/// One wait for the whole house: sent to every room where the rule is on.
#[tokio::test(flavor = "multi_thread")]
async fn lights_can_wait_before_they_go_off() {
    const OPTIONS: &str = "/v1/rules/lights_follow";
    let (r, app, ha, token) = setup();
    add_devices(&app).await;
    assert_eq!(automations(&r, &token).await["off_after_min"], 0);
    assert_eq!(call(&r, &token, "PUT", LIGHTS, json!({ "enabled": true })).await, StatusCode::NO_CONTENT);
    let at_once = ha.take(1).await.remove(0).1;
    ha.states.lock().unwrap().push(json!({ "entity_id": "automation.loft_lights", "state": "on", "attributes": { "id": LIGHTS_ID } }));

    assert_eq!(call(&r, &token, "PUT", OPTIONS, json!({ "off_after_min": 5 })).await, StatusCode::NO_CONTENT);
    let (path, waits) = ha.take(1).await.remove(0);
    assert_eq!(path, format!("{CONFIG}{LIGHTS_ID}"));
    let choose = &waits["actions"][0]["choose"];
    assert_eq!(choose[1]["sequence"][0], json!({ "delay": { "minutes": 5 } }));
    assert_eq!(choose[1]["sequence"][1], at_once["actions"][0]["choose"][1]["sequence"][0], "then off as before");
    assert_eq!(choose[0], at_once["actions"][0]["choose"][0], "on as before, with no wait");
    assert_eq!(automations(&r, &token).await["off_after_min"], 5);

    // A room switched on later gets it too.
    assert_eq!(call(&r, &token, "PUT", "/v1/rooms/2/rules/lights_follow", json!({ "enabled": true })).await, StatusCode::NO_CONTENT);
    let den = ha.take(1).await.remove(0).1;
    assert_eq!(den["actions"][0]["choose"][1]["sequence"][0]["delay"]["minutes"], 5);
    assert_eq!(call(&r, &token, "PUT", "/v1/rooms/2/rules/lights_follow", json!({ "enabled": false })).await, StatusCode::NO_CONTENT);
    ha.take(1).await;

    // Back to 0 is exactly the rule without a wait.
    assert_eq!(call(&r, &token, "PUT", OPTIONS, json!({ "off_after_min": 0 })).await, StatusCode::NO_CONTENT);
    assert_eq!(ha.take(1).await[0].1, at_once);

    assert_eq!(call(&r, &token, "PUT", OPTIONS, json!({ "off_after_min": 241 })).await, StatusCode::BAD_REQUEST);
    assert_eq!(call(&r, &token, "PUT", OPTIONS, json!({ "off_after_min": -1 })).await, StatusCode::BAD_REQUEST);
    assert_eq!(call(&r, &token, "PUT", "/v1/rules/nope", json!({ "off_after_min": 5 })).await, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ready_made_rule_follows_its_room() {
    let (r, app, ha, token) = setup();
    add_devices(&app).await;
    assert_eq!(call(&r, &token, "PUT", LIGHTS, json!({ "enabled": true })).await, StatusCode::NO_CONTENT);
    ha.take(1).await;

    // A light moves out, then the room gets another name.
    assert_eq!(call(&r, &token, "PATCH", "/v1/devices/1", json!({ "room_id": 2 })).await, StatusCode::OK);
    let config = ha.take(1).await.remove(0).1;
    assert_eq!(lights_of(&config), ["light.fan"]);
    assert_eq!(call(&r, &token, "PATCH", "/v1/rooms/1", json!({ "name": "View Room" })).await, StatusCode::OK);
    let config = ha.take(1).await.remove(0).1;
    assert_eq!(config["alias"], "View Room: lights follow people");
    // The scanner may say "ViewRoom", or still "Loft".
    assert!(config["triggers"][0]["value_template"].as_str().unwrap().contains("select('in', ['loft', 'viewroom'])"));

    // An edit that changes nothing for the rule sends nothing.
    assert_eq!(call(&r, &token, "PATCH", "/v1/devices/3", json!({ "name": "Heater" })).await, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(ha.writes.lock().unwrap().is_empty());

    // Its lights are all gone for now: it stays on, doing nothing.
    assert_eq!(call(&r, &token, "PATCH", "/v1/devices/2", json!({ "hidden": true })).await, StatusCode::OK);
    assert_eq!(ha.take(1).await[0].1["actions"], json!([]));

    // Merged away: the rule carries on in the room that is left.
    assert_eq!(call(&r, &token, "POST", "/v1/rooms/2/merge", json!({ "from": 1 })).await, StatusCode::OK);
    let w = ha.take(2).await;
    assert_eq!(w[0].0, format!("{CONFIG}arbitrator_room_rule__lights_follow_2"));
    assert_eq!(lights_of(&w[0].1), ["light.den", "light.lamp"]);
    assert_eq!(w[1].0, format!("DELETE {CONFIG}{LIGHTS_ID}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn lights_are_put_in_and_taken_out_of_the_rule_one_by_one() {
    let (r, app, ha, token) = setup();
    add_devices(&app).await;
    // A plug named after a light is one; any other plug has to be put in.
    assert_eq!(call(&r, &token, "PATCH", "/v1/devices/3", json!({ "name": "Smart Light1 Socket" })).await, StatusCode::OK);
    assert_eq!(call(&r, &token, "PUT", LIGHTS, json!({ "enabled": true })).await, StatusCode::NO_CONTENT);
    assert_eq!(lights_of(&ha.take(1).await[0].1), ["light.fan", "light.lamp", "switch.plug"]);
    let choose = |v: Value| json!({ "lights_follow": v });

    assert_eq!(call(&r, &token, "PATCH", "/v1/devices/1", choose(json!(false))).await, StatusCode::OK);
    assert_eq!(lights_of(&ha.take(1).await[0].1), ["light.fan", "switch.plug"]);
    // The choice holds when a plug's name stops saying it is a light.
    assert_eq!(call(&r, &token, "PATCH", "/v1/devices/3", choose(json!(true))).await, StatusCode::OK);
    assert_eq!(call(&r, &token, "PATCH", "/v1/devices/3", json!({ "name": "Corner" })).await, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(ha.writes.lock().unwrap().is_empty());
    let list = automations(&r, &token).await;
    let of = |id: i64| rule_of(&list, 1)["lights"].as_array().unwrap().iter().find(|l| l["device_id"] == id).unwrap()["included"].clone();
    assert_eq!((of(1), of(2), of(3)), (json!(false), json!(true), json!(true)));

    // Back to the default: out, now that its name says nothing.
    assert_eq!(call(&r, &token, "PATCH", "/v1/devices/3", choose(Value::Null)).await, StatusCode::OK);
    assert_eq!(lights_of(&ha.take(1).await[0].1), ["light.fan"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn listing_automations_leaves_the_rest_of_the_house_alone() {
    let (r, _app, ha, token) = setup();
    *ha.states.lock().unwrap() = vec![
        json!({ "entity_id": "light.lamp", "state": "on", "attributes": {} }),
        json!({ "entity_id": "automation.porch", "state": "on", "attributes": { "id": "17", "friendly_name": "Porch at dusk" } }),
        json!({ "entity_id": "person.ann", "state": "home", "attributes": { "friendly_name": "Ann" } }),
    ];
    let list = automations(&r, &token).await;
    assert_eq!(list["automations"][0]["name"], "Porch at dusk");
    assert_eq!(list["ha_people"][0]["name"], "Ann");
    assert_eq!(ha.all_states.load(Ordering::SeqCst), 0);

    // Without an administrator's token the states still have them.
    ha.no_templates.store(true, Ordering::SeqCst);
    assert_eq!(automations(&r, &token).await, list);
    assert_eq!(ha.all_states.load(Ordering::SeqCst), 1);
}
