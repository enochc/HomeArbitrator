//! What a question costs: which requests reach Home Assistant and the voice
//! model, against stand-ins for both.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use arbitrator_connectors::{Assistant, Connector, ConnectorError, Understood};
use arbitrator_core::{clients, db, Action, Discovery, Outcome};
use arbitrator_server::{
    router,
    voice::{spawn_keep_warm, HaRest, VoiceConfig},
    App,
};
use async_trait::async_trait;
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::State,
    http::{header, Method, Request, StatusCode, Uri},
    Json, Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;

/// Answers by "METHOD /path", after a wait. Anything else is a 404.
#[derive(Default)]
struct Web {
    answers: Mutex<HashMap<String, (Duration, Value)>>,
    asked: Mutex<Vec<(String, String)>>,
}

impl Web {
    async fn start() -> (Arc<Web>, String) {
        async fn answer(State(web): State<Arc<Web>>, method: Method, uri: Uri, body: Bytes) -> (StatusCode, Json<Value>) {
            let what = format!("{method} {}", uri.path());
            web.asked.lock().unwrap().push((what.clone(), String::from_utf8_lossy(&body).into_owned()));
            let found = web.answers.lock().unwrap().get(&what).cloned();
            let Some((wait, reply)) = found else { return (StatusCode::NOT_FOUND, Json(json!({}))) };
            tokio::time::sleep(wait).await;
            (StatusCode::OK, Json(reply))
        }
        let web = Arc::new(Web::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(answer).with_state(web.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (web, url)
    }

    fn on(&self, what: &str, wait: Duration, reply: Value) {
        self.answers.lock().unwrap().insert(what.into(), (wait, reply));
    }

    /// The requests since the last call.
    fn asked(&self) -> Vec<String> {
        self.take().into_iter().map(|(what, _)| what).collect()
    }

    fn take(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }

    async fn wait_for_one(&self) -> (String, String) {
        let start = Instant::now();
        loop {
            if let Some(got) = self.take().pop() {
                return got;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "nothing was asked");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

const ASSIST: &str = "POST /api/conversation/process";
const MODEL: &str = "POST /v1/chat/completions";
const FORECASTS: &str = "POST /api/services/weather/get_forecasts";

/// Home Assistant's side of the open connection: which sentences it knows.
#[derive(Default)]
struct Knows {
    sentences: Mutex<HashMap<String, Understood>>,
    broken: Mutex<bool>,
}

#[async_trait]
impl Connector for Knows {
    fn id(&self) -> &str {
        "ha"
    }
    fn kind(&self) -> &'static str {
        "home_assistant"
    }
    async fn discover(&self) -> Result<Discovery, ConnectorError> {
        Err(ConnectorError::Unsupported)
    }
    async fn execute(&self, _: &Action) -> Result<Outcome, ConnectorError> {
        Err(ConnectorError::Unsupported)
    }
    fn assistant(&self) -> Option<&dyn Assistant> {
        Some(self)
    }
}

#[async_trait]
impl Assistant for Knows {
    async fn understands(&self, sentence: &str) -> Result<Understood, ConnectorError> {
        if *self.broken.lock().unwrap() {
            return Err(ConnectorError::Source("Unknown command.".into()));
        }
        Ok(self.sentences.lock().unwrap().get(sentence).copied().unwrap_or(Understood::No))
    }
}

struct Setup {
    router: Router,
    app: Arc<App>,
    assistant: Arc<Knows>,
    ha: Arc<Web>,
    llm: Arc<Web>,
    token: String,
}

async fn setup() -> Setup {
    let ((ha, ha_url), (llm, llm_url)) = (Web::start().await, Web::start().await);
    llm.on(MODEL, Duration::ZERO, json!({ "choices": [{ "message": { "content": "say: Paris." } }] }));
    let conn = db::open_in_memory().unwrap();
    let token = clients::add_client(&conn, "test", 0).unwrap();
    conn.execute_batch(
        "INSERT INTO sources (id, kind) VALUES ('ha', 'home_assistant');
         INSERT INTO rooms (name, source_name, house_id) VALUES ('Den', 'Den', 1);
         INSERT INTO devices (id, name, source_name, room_id, kind, hidden, created_at) VALUES
           (1, 'Lamp', 'Lamp', 1, 'light', 0, 0), (2, 'Forecast', 'Forecast', NULL, 'weather', 0, 0);
         INSERT INTO entities (device_id, source_id, external_id, name, domain, actions, via, controls) VALUES
           (1, 'ha', 'light.lamp', 'Lamp', 'light', '[\"turn_on\",\"turn_off\"]', '[]', '{}'),
           (2, 'ha', 'weather.home', 'Forecast', 'weather', '[]', '[]', '{}');",
    )
    .unwrap();
    let voice = VoiceConfig {
        ha: Some(HaRest { url: ha_url, token: "t".into() }),
        llm_url: Some(llm_url),
        assist: true,
        keep_warm: true,
        ..Default::default()
    };
    let assistant = Arc::new(Knows::default());
    let app = App::new(conn, vec![assistant.clone()], 30, voice).unwrap();
    Setup { router: router(app.clone()), app, assistant, ha, llm, token }
}

impl Setup {
    async fn call(&self, method: &str, uri: &str, body: Value) -> Value {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = self.router.clone().oneshot(req).await.unwrap();
        assert!(res.status().is_success(), "{method} {uri}: {}", res.status());
        serde_json::from_slice(&to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap()
    }

    async fn say(&self, text: &str) -> Value {
        self.call("POST", "/v1/voice", json!({ "text": text })).await
    }

    async fn say_in(&self, room: &str, text: &str) -> Value {
        self.call("POST", "/v1/voice", json!({ "text": text, "room": room })).await
    }

    fn knows(&self, sentence: &str, how: Understood) {
        self.assistant.sentences.lock().unwrap().insert(sentence.into(), how);
    }
}

fn assist(kind: &str, speech: &str) -> Value {
    json!({ "response": { "response_type": kind, "speech": { "plain": { "speech": speech } } } })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_goes_to_the_model_when_assist_is_slow() {
    let s = setup().await;
    s.knows("what is the capital of france", Understood::Answers);
    s.ha.on(ASSIST, Duration::from_secs(20), assist("error", "Sorry"));
    let start = Instant::now();
    let out = s.say("what is the capital of france").await;
    assert_eq!((out["source"].as_str(), out["say"].as_str()), (Some("llm"), Some("Paris.")), "{out}");
    let took = start.elapsed();
    assert!(took > Duration::from_millis(2900) && took < Duration::from_secs(6), "{took:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_answer_from_assist_beats_a_later_one_from_the_model() {
    let s = setup().await;
    let lights = "how many lights are on upstairs";
    s.knows(lights, Understood::Answers);
    s.ha.on(ASSIST, Duration::from_millis(3500), assist("query_answer", "Two"));
    s.llm.on(MODEL, Duration::from_millis(1500), json!({ "choices": [{ "message": { "content": "say: Nine." } }] }));
    assert_eq!(s.say(lights).await["say"], "Two");
    assert_eq!(s.llm.asked(), [MODEL]);

    // Without the model, Assist gets the time it needs.
    s.llm.answers.lock().unwrap().clear();
    s.ha.on(ASSIST, Duration::from_millis(4500), assist("query_answer", "Two"));
    assert_eq!(s.say(lights).await["say"], "Two");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_the_model_may_not_answer_waits_for_assist() {
    let s = setup().await;
    s.call("PATCH", "/v1/voice/gate", json!({ "open": false })).await;
    s.knows("how many lights are on upstairs", Understood::Answers);
    s.ha.on(ASSIST, Duration::from_secs(4), assist("query_answer", "Two"));
    assert_eq!(s.say("how many lights are on upstairs").await["say"], "Two");
    assert_eq!(s.llm.asked(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_waits_for_assist() {
    let s = setup().await;
    s.knows("start movie time", Understood::Acts);
    // Assist may be carrying it out, so the model must not do it as well.
    s.ha.on(ASSIST, Duration::from_secs(4), assist("action_done", "Started movie time"));
    let out = s.say("start movie time").await;
    assert_eq!((out["source"].as_str(), out["say"].as_str()), (Some("assist"), Some("Started movie time")), "{out}");
    assert_eq!(s.llm.asked(), Vec::<String>::new());
}

/// Home Assistant acts on its guesses: "what is the capital of France", asked
/// in the den, came back as "Den is off".
#[tokio::test(flavor = "multi_thread")]
async fn assist_only_gets_what_it_knows() {
    let s = setup().await;
    s.ha.on(ASSIST, Duration::ZERO, assist("action_done", "Turned on the light"));
    let out = s.say_in("Den", "what is the capital of france").await;
    assert_eq!((out["source"].as_str(), out["say"].as_str()), (Some("llm"), Some("Paris.")), "{out}");
    assert_eq!(out["room"], Value::Null);
    // The model hears the question as it was asked.
    let (_, prompt) = s.llm.take().pop().unwrap();
    assert!(prompt.contains("capital of france") && !prompt.contains("in the den"), "{prompt}");

    // The same for a command, which does need the room.
    s.say_in("Den", "make it cozy").await;
    let (_, prompt) = s.llm.take().pop().unwrap();
    assert!(prompt.contains("make it cozy in the den"), "{prompt}");
    assert_eq!(s.ha.asked(), Vec::<String>::new(), "nothing may reach Assist");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_never_makes_assist_switch_anything() {
    let s = setup().await;
    s.ha.on(ASSIST, Duration::ZERO, assist("action_done", "Opened the garage door"));
    s.knows("is the garage locked", Understood::Acts);
    assert_eq!(s.say("is the garage locked").await["source"], "llm");
    assert_eq!(s.ha.asked(), Vec::<String>::new());
    s.knows("open up the garage", Understood::Acts);
    assert_eq!(s.say("open up the garage").await["say"], "Opened the garage door");
}

#[tokio::test(flavor = "multi_thread")]
async fn assist_gets_the_wording_it_knows() {
    let s = setup().await;
    s.ha.on(ASSIST, Duration::ZERO, assist("query_answer", "Ann"));
    let asked = |s: &Setup| {
        let sent: Vec<Value> = s.ha.take().iter().map(|(_, body)| serde_json::from_str(body).unwrap()).collect();
        sent.iter().map(|b| b["text"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    // A question means what it says, though Assist would take it with the room.
    s.knows("who is home", Understood::Answers);
    s.knows("who is home in the den", Understood::Answers);
    assert_eq!(s.say_in("Den", "who is home").await["room"], Value::Null);
    assert_eq!(asked(&s), ["who is home"]);
    // Some need the room.
    assert_eq!(s.say_in("Den", "how humid is it").await["source"], "llm");
    s.knows("how humid is it in the den", Understood::Answers);
    assert_eq!(s.say_in("Den", "how humid is it").await["room"], "Den");
    assert_eq!(asked(&s), ["how humid is it in the den"]);

    // A command is about the room, unless it makes no sense there.
    s.knows("volume up", Understood::Acts);
    s.knows("volume up in the den", Understood::Acts);
    s.knows("add milk to my shopping list", Understood::Acts);
    s.say_in("Den", "volume up").await;
    s.say_in("Den", "add milk to my shopping list").await;
    assert_eq!(asked(&s), ["volume up in the den", "add milk to my shopping list"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn assist_is_left_out_when_it_cant_be_checked() {
    let s = setup().await;
    s.ha.on(ASSIST, Duration::ZERO, assist("action_done", "Done"));
    *s.assistant.broken.lock().unwrap() = true;
    assert_eq!(s.say("what is the capital of france").await["source"], "llm");
    assert_eq!(s.say("make it cozy").await["source"], "llm");
    assert_eq!(s.ha.asked(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_weather_question_fetches_only_the_weather() {
    let s = setup().await;
    let state = |id: &str, t: i64| {
        json!({ "entity_id": id, "state": "sunny", "attributes": { "temperature": t, "temperature_unit": "°F" } })
    };
    s.ha.on("GET /api/states/weather.home", Duration::ZERO, state("weather.home", 41));
    s.ha.on("GET /api/states", Duration::ZERO, json!([state("light.lamp", 0), state("weather.new", 50)]));
    s.ha.on(FORECASTS, Duration::ZERO, json!({ "service_response": {} }));
    let out = s.say("how cold is it outside").await;
    assert_eq!(out["source"], "weather", "{out}");
    assert!(out["say"].as_str().unwrap().contains("41°F"), "{out}");
    let asked = s.ha.asked();
    assert!(asked.contains(&"GET /api/states/weather.home".into()) && !asked.contains(&"GET /api/states".into()), "{asked:?}");

    // Home Assistant has another one now: found among all the states.
    s.ha.answers.lock().unwrap().remove("GET /api/states/weather.home");
    let out = s.say("how cold is it outside").await;
    assert!(out["say"].as_str().unwrap().contains("50°F"), "{out}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_model_is_warmed_after_edits_and_otherwise_left_alone() {
    let s = setup().await;
    spawn_keep_warm(s.app.clone());
    let (what, prompt) = s.llm.wait_for_one().await;
    assert_eq!(what, MODEL);
    assert!(prompt.contains("Lamp"));

    // A new name is read by the model, once, without anyone asking.
    s.call("PATCH", "/v1/devices/1", json!({ "name": "Reading light" })).await;
    s.call("PATCH", "/v1/devices/1", json!({ "name": "Desk light" })).await;
    let (_, prompt) = s.llm.wait_for_one().await;
    assert!(prompt.contains("Desk light") && !prompt.contains("Lamp"), "{prompt}");
    // So is a fact it was told.
    s.say("remember that the filter is changed in May").await;
    let (_, prompt) = s.llm.wait_for_one().await;
    assert!(prompt.contains("changed in May"), "{prompt}");

    // An edit that changes nothing it reads costs no request, and neither
    // does time passing.
    s.call("PATCH", "/v1/devices/1", json!({ "name": "Desk light" })).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(s.llm.asked(), Vec::<String>::new());
}
