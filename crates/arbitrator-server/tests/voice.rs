//! `/v1/voice` and push against a fake source, with no network and no model.

use std::sync::{Arc, Mutex};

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

#[derive(Default)]
struct Fake {
    done: Mutex<Vec<Action>>,
}

fn entity(id: &str, name: &str, domain: &str, value: &str) -> DiscoveredEntity {
    DiscoveredEntity {
        external_id: id.into(),
        name: name.into(),
        domain: domain.into(),
        device: Some(DiscoveredDevice { external_id: id.into(), name: name.into(), area: Some("k".into()) }),
        area: None,
        actions: match (domain, id) {
            ("light", _) => vec!["turn_on".into(), "turn_off".into()],
            (_, "media_player.echo") => vec!["ask_assistant".into()],
            ("media_player", _) => vec!["show_message".into()],
            _ => vec![],
        },
        via: vec![],
        hidden: false,
        controls: None,
        state: Some(EntityState { value: value.into(), attributes: Default::default(), changed: None }),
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
            entities: vec![
                entity("light.k", "Kitchen light", "light", "off"),
                entity("binary_sensor.back_door", "Back door", "binary_sensor", "off"),
                entity("media_player.echo", "Echo", "media_player", "idle"),
                entity("media_player.tv", "TV", "media_player", "on"),
                entity("media_player.old_tv", "Old TV", "media_player", "off"),
            ],
        })
    }
    async fn execute(&self, a: &Action) -> Result<Outcome, ConnectorError> {
        self.done.lock().unwrap().push(a.clone());
        Ok(Outcome { ok: true })
    }
    fn push(&self) -> Option<&dyn PushSource> {
        Some(self)
    }
}

#[async_trait]
impl PushSource for Fake {
    async fn subscribe(&self, tx: mpsc::Sender<Push>) -> Result<(), ConnectorError> {
        let _ = tx.send(Push::Subscribed("fake".into())).await;
        let change = |id: &str, value: &str| {
            Push::Change(StateChange {
                source: "fake".into(),
                external_id: id.into(),
                state: EntityState { value: value.into(), attributes: Default::default(), changed: None },
            })
        };
        let _ = tx.send(change("light.k", "on")).await;
        let _ = tx.send(change("light.unknown", "on")).await;
        std::future::pending::<()>().await;
        Ok(())
    }
    fn traffic(&self) -> arbitrator_core::SourceTraffic {
        arbitrator_core::TrafficCounter::new("fake").snapshot()
    }
}

async fn setup() -> (Router, Arc<App>, Arc<Fake>, String) {
    let conn = db::open_in_memory().unwrap();
    let token = clients::add_client(&conn, "test", 0).unwrap();
    let fake = Arc::new(Fake::default());
    let app = App::new(conn, vec![fake.clone() as Arc<dyn Connector>], 30, Default::default()).unwrap();
    app.refresh().await.unwrap();
    (router(app.clone()), app, fake, token)
}

async fn call(r: &Router, token: &str, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json");
    let req = b.body(body.map(|v| Body::from(v.to_string())).unwrap_or_else(Body::empty)).unwrap();
    let res = r.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn say(r: &Router, token: &str, text: &str) -> Value {
    let (status, v) = call(r, token, "POST", "/v1/voice", Some(json!({ "text": text }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_run_through_the_connector_and_are_logged() {
    let (r, app, fake, token) = setup().await;
    let v = say(&r, &token, "turn on the kitchen light").await;
    assert_eq!(v["source"], "matcher");
    assert_eq!(v["ok"], true);
    assert_eq!(v["say"], "Turning on Kitchen light.");
    assert_eq!(fake.done.lock().unwrap()[0].external_id, "light.k");

    let logged: i64 = app.db(|c| c.query_row("SELECT count(*) FROM commands WHERE source = 'matcher'", [], |r| r.get(0)))
        .await
        .unwrap();
    assert_eq!(logged, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn music_and_tv_messages_reach_the_connector() {
    let (r, _, fake, token) = setup().await;
    let v = say(&r, &token, "play what time is it in the kitchen").await;
    assert_eq!((v["source"].as_str(), v["ok"].as_bool()), (Some("media"), Some(true)), "{v}");
    assert_eq!(v["say"], "Asking Echo to play what time is it.");
    let v = say(&r, &token, "tell the TV that it will rain today").await;
    assert_eq!((v["say"].as_str(), v["entity_id"].as_str()), (Some("Showing that on TV."), Some("media_player.tv")), "{v}");
    // A TV that is off gets nothing.
    let v = say(&r, &token, "tell the old TV hello").await;
    assert_eq!((v["ok"].as_bool(), v["say"].as_str()), (Some(false), Some("Old TV is off, so nobody would see that.")));
    let done = fake.done.lock().unwrap();
    let got: Vec<_> = done.iter().map(|a| (a.external_id.as_str(), a.action.as_str(), a.option.as_deref().unwrap())).collect();
    assert_eq!(
        got,
        [
            ("media_player.echo", "ask_assistant", "play what time is it"),
            ("media_player.tv", "show_message", "It will rain today"),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn state_questions_come_from_the_database() {
    let (r, _, fake, token) = setup().await;
    let v = say(&r, &token, "is the kitchen light on?").await;
    assert_eq!(v["source"], "state");
    assert_eq!(v["say"], "No, Kitchen light is off.");
    let v = say(&r, &token, "is the back door open").await;
    assert_eq!(v["say"], "Back door is off.");
    assert!(fake.done.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn memory_commands_edit_the_facts() {
    let (r, _, _, token) = setup().await;
    let v = say(&r, &token, "remember that the wifi password is on the fridge").await;
    assert_eq!(v["source"], "memory");
    assert_eq!(v["ok"], true);
    let (_, f) = call(&r, &token, "GET", "/v1/voice/facts", None).await;
    assert_eq!(f["facts"], "The wifi password is on the fridge.");
    let (_, f) = call(&r, &token, "GET", "/v1/facts", None).await;
    assert_eq!(f["facts"], json!(["The wifi password is on the fridge."]));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_model_other_requests_fail_softly() {
    let (r, _, _, token) = setup().await;
    let v = say(&r, &token, "make it cozy in here").await;
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"], "llm_not_configured");
    assert!(v["say"].as_str().unwrap().contains("language model isn't set up"), "{v}");
    let (status, v) = call(&r, &token, "POST", "/v1/voice", Some(json!({ "text": "  " }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "invalid_request");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_light_with_no_room_said_uses_the_speakers_room() {
    let (r, _, fake, token) = setup().await;
    // One light in the house: no room needed.
    let v = say(&r, &token, "turn on the light").await;
    assert_eq!((v["source"].as_str(), v["ok"].as_bool()), (Some("room"), Some(true)), "{v}");
    assert_eq!(v["say"], "Turning on Kitchen light.");
    // The phone's room.
    let (_, v) = call(&r, &token, "POST", "/v1/voice", Some(json!({ "text": "turn on the lights", "room": "kitchen" }))).await;
    assert_eq!((v["source"].as_str(), v["room"].as_str()), (Some("room"), Some("Kitchen")), "{v}");
    assert_eq!(fake.done.lock().unwrap().len(), 2);
    // A room with nothing to turn on says so, even with no model to ask.
    let v = say(&r, &token, "turn on the kitchen fan").await;
    assert_eq!(v["ok"], false);
    assert_eq!(v["say"], "I don't see a fan in the Kitchen that I can control.");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_answer_gate_switch() {
    let (r, _, _, token) = setup().await;
    let (_, v) = call(&r, &token, "GET", "/v1/voice/gate", None).await;
    assert_eq!(v["open"], true);
    let (status, v) = call(&r, &token, "PATCH", "/v1/voice/gate", Some(json!({ "open": false }))).await;
    assert_eq!((status, v["open"].as_bool()), (StatusCode::OK, Some(false)));
    // Closed: a question with no rule for it gets "I don't know" without the model.
    let v = say(&r, &token, "who won the world cup").await;
    assert_eq!(v["source"], "policy");
    let (_, v) = call(&r, &token, "PATCH", "/v1/voice/gate", Some(json!({ "open": true }))).await;
    assert_eq!(v["open"], true);
    // Open: it goes to the model (none here, so it says why).
    let v = say(&r, &token, "who won the world cup").await;
    assert_eq!(v["error"], "llm_not_configured");
}

#[tokio::test(flavor = "multi_thread")]
async fn rooms_and_facts_text_routes() {
    let (r, _, _, token) = setup().await;
    let (_, v) = call(&r, &token, "GET", "/v1/voice/rooms", None).await;
    assert_eq!(v["rooms"], json!(["Kitchen"]));
    let (status, v) = call(&r, &token, "PUT", "/v1/voice/facts", Some(json!({ "facts": "A.\nB." }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["facts"], "A.\nB.");
    let long = "x".repeat(5000);
    let (status, v) = call(&r, &token, "PUT", "/v1/voice/facts", Some(json!({ "facts": long }))).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(v["code"], "facts_too_long");
}

#[tokio::test(flavor = "multi_thread")]
async fn pushed_changes_reach_the_database() {
    let (r, app, _, token) = setup().await;
    push::spawn(app.clone());
    let mut value = String::new();
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (_, home) = call(&r, &token, "GET", "/v1/home", None).await;
        value = home["devices"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|d| d["entities"].as_array().unwrap().clone())
            .find(|e| e["id"] == "light.k")
            .unwrap()["state"]["value"]
            .as_str()
            .unwrap()
            .to_string();
        if value == "on" {
            break;
        }
    }
    assert_eq!(value, "on");
}

#[tokio::test(flavor = "multi_thread")]
async fn device_actions_run_and_return_the_device() {
    let (r, app, fake, token) = setup().await;
    push::spawn(app.clone());
    let (_, home) = call(&r, &token, "GET", "/v1/home", None).await;
    let id_of = |name: &str| home["devices"].as_array().unwrap().iter().find(|d| d["name"] == name).unwrap()["id"].clone();
    let light = id_of("Kitchen light");
    let (status, d) =
        call(&r, &token, "POST", &format!("/v1/devices/{light}/action"), Some(json!({ "action": "turn_on" }))).await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(d["name"], "Kitchen light");
    assert_eq!(fake.done.lock().unwrap()[0].external_id, "light.k");

    let door = id_of("Back door");
    let (status, v) =
        call(&r, &token, "POST", &format!("/v1/devices/{door}/action"), Some(json!({ "action": "turn_on" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(v["code"], "unsupported_action");
    let (status, _) = call(&r, &token, "POST", "/v1/devices/9999/action", Some(json!({ "action": "turn_on" }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// `POST /v1/alexa` from a relay (bearer token), the way an AWS Lambda would
/// forward Alexa's request. The signed path is covered in alexa/verify.rs.
#[tokio::test(flavor = "multi_thread")]
async fn alexa_runs_commands_through_voice() {
    let conn = db::open_in_memory().unwrap();
    let token = clients::add_client(&conn, "relay", 0).unwrap();
    let fake = Arc::new(Fake::default());
    let voice = arbitrator_server::voice::VoiceConfig {
        alexa: Some(arbitrator_server::alexa::AlexaConfig::new(
            "amzn1.ask.skill.ours".into(),
            Some("amzn1.ask.device.kitchen=Kitchen"),
            None,
        )),
        ..Default::default()
    };
    let app = App::new(conn, vec![fake.clone() as Arc<dyn Connector>], 30, voice).unwrap();
    app.refresh().await.unwrap();
    let r = router(app);

    let request = |skill: &str, intent: &str, rest: &str| {
        json!({
            "version": "1.0",
            "context": { "System": {
                "application": { "applicationId": skill },
                "device": { "deviceId": "amzn1.ask.device.kitchen" },
            } },
            "request": {
                "type": "IntentRequest",
                "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                "intent": { "name": intent, "slots": { "rest": { "name": "rest", "value": rest } } },
            },
        })
    };

    let (status, v) =
        call(&r, &token, "POST", "/v1/alexa", Some(request("amzn1.ask.skill.ours", "Say_turn", "on the kitchen light"))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["response"]["outputSpeech"]["text"], "Turning on Kitchen light.");
    assert_eq!(v["response"]["shouldEndSession"], true);
    assert_eq!(fake.done.lock().unwrap()[0].external_id, "light.k");

    let (status, _) =
        call(&r, &token, "POST", "/v1/alexa", Some(request("amzn1.ask.skill.other", "Say_turn", "on the light"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) =
        call(&r, "arb_nope", "POST", "/v1/alexa", Some(request("amzn1.ask.skill.ours", "Say_turn", "on the light"))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // No token and no signature.
    let res = r
        .clone()
        .oneshot(Request::post("/v1/alexa").body(Body::from(request("amzn1.ask.skill.ours", "Say_turn", "x").to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn alexa_is_off_without_a_skill_id() {
    let (r, _, _, token) = setup().await;
    let (status, _) = call(&r, &token, "POST", "/v1/alexa", Some(json!({}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
