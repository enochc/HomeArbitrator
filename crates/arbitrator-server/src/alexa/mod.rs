//! Alexa: `POST /v1/alexa`, the endpoint of a private custom skill, so
//! "Alexa, tell Arbi to turn on the loft lights" runs "turn on the loft
//! lights" through the voice pipeline and Alexa speaks the reply.
//!
//! Off unless `ARB_ALEXA_SKILL_ID` is set; then the route answers 404. It sits
//! outside the bearer-token check, because Alexa can't send a token. Instead a
//! request must either:
//!
//! - carry a valid Alexa signature (verify.rs), when Alexa calls this URL
//!   straight through MeatHandler's TLS, or
//! - carry `Authorization: Bearer <token>` for an Arbitrator client, when a
//!   relay such as an AWS Lambda function forwards Alexa's request.
//!
//! Either way the request's skill id must be ours and its timestamp within
//! 150 s. Anything else gets a bare 400, as Amazon asks.
//!
//! Alexa won't take free text on its own (an `AMAZON.SearchQuery` slot needs
//! a carrier phrase), so the interaction model (docs/alexa/) has one intent
//! per leading word: `Say_turn` with "turn {rest}", `Say_whats` with
//! "what's {rest}", and so on. The leading word is put back from the intent's
//! name. `Command` ("to {rest}", "please {rest}") adds nothing.
//!
//! Alexa waits about 8 s for an answer. A command that takes longer (the LLM
//! on a cold cache) keeps running, and Alexa says "Working on it" instead.

pub mod verify;

use std::{collections::HashMap, sync::Arc, time::Duration};

use axum::{
    body::Bytes,
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use tokio::runtime::Handle;

use crate::App;

/// How far a request's timestamp may be from our clock.
const MAX_SKEW_SECS: i64 = 150;
/// How long to wait for the pipeline before answering "working on it".
const DEFAULT_DEADLINE: Duration = Duration::from_millis(6500);

/// `ARB_ALEXA_*` settings (see config.rs).
#[derive(Debug, Clone)]
pub struct AlexaConfig {
    /// `ARB_ALEXA_SKILL_ID`, `amzn1.ask.skill.<uuid>` from the developer console.
    pub skill_id: String,
    /// `ARB_ALEXA_ROOMS`: Echo device id -> room, so "turn on the lights"
    /// means that room's lights. Unknown devices are logged with their id.
    pub rooms: HashMap<String, String>,
    /// `ARB_ALEXA_DEADLINE_MS`, default 6500.
    pub deadline: Duration,
}

impl AlexaConfig {
    pub fn new(skill_id: String, rooms: Option<&str>, deadline_ms: Option<u64>) -> Self {
        AlexaConfig {
            skill_id,
            rooms: rooms.map(parse_rooms).unwrap_or_default(),
            deadline: deadline_ms.map(Duration::from_millis).unwrap_or(DEFAULT_DEADLINE),
        }
    }
}

/// `deviceId=Room; deviceId=Room`.
pub fn parse_rooms(text: &str) -> HashMap<String, String> {
    text.split(';')
        .filter_map(|pair| {
            let (id, room) = pair.split_once('=')?;
            let (id, room) = (id.trim(), room.trim());
            (!id.is_empty() && !room.is_empty()).then(|| (id.to_string(), room.to_string()))
        })
        .collect()
}

pub struct Alexa {
    pub cfg: AlexaConfig,
    verifier: verify::Verifier,
}

impl Alexa {
    pub fn new(cfg: AlexaConfig) -> Self {
        Alexa { cfg, verifier: verify::Verifier::new() }
    }

    #[cfg(test)]
    pub fn with_verifier(cfg: AlexaConfig, verifier: verify::Verifier) -> Self {
        Alexa { cfg, verifier }
    }
}

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/v1/alexa", post(handle))
}

fn bad_request() -> Response {
    StatusCode::BAD_REQUEST.into_response()
}

async fn handle(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(alexa) = app.voice.alexa() else { return StatusCode::NOT_FOUND.into_response() };
    if body.len() > 64 * 1024 {
        return bad_request();
    }
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();

    // Who is calling: a relay with an Arbitrator token, or Alexa itself.
    let bearer = get(header::AUTHORIZATION.as_str()).strip_prefix("Bearer ").map(|t| t.trim().to_string());
    if let Some(token) = bearer.filter(|t| !t.is_empty()) {
        match app.db(move |c| arbitrator_core::clients::authenticate(c, &token, arbitrator_core::now())).await {
            Ok(Some(_)) => {}
            Ok(None) => return StatusCode::UNAUTHORIZED.into_response(),
            Err(e) => return crate::internal(e),
        }
    } else {
        let (url, sig, a, b) = (get("SignatureCertChainUrl"), get("Signature-256"), app.clone(), body.clone());
        let now = rustls_pki_types::UnixTime::now();
        let checked = tokio::task::spawn_blocking(move || {
            let alexa = a.voice.alexa().expect("checked above");
            alexa.verifier.check(&url, &sig, &b, now)
        })
        .await;
        match checked {
            Ok(Ok(())) => {}
            Ok(Err(why)) => {
                tracing::warn!("alexa: refused a request: {why}");
                return bad_request();
            }
            Err(e) => return crate::internal(e),
        }
    }

    let Ok(req) = serde_json::from_slice::<Value>(&body) else { return bad_request() };
    if let Err(why) = check_request(&req, &alexa.cfg.skill_id, chrono::Utc::now().timestamp()) {
        tracing::warn!("alexa: refused a request: {why}");
        return bad_request();
    }

    let device = req.pointer("/context/System/device/deviceId").and_then(Value::as_str).unwrap_or("");
    let room = alexa.cfg.rooms.get(device).cloned();
    if room.is_none() && !device.is_empty() {
        tracing::info!(device, "alexa: request from an Echo with no room (add it to ARB_ALEXA_ROOMS)");
    }

    match what_to_do(&req) {
        Step::Say { text, end } => Json(speak(&text, end)).into_response(),
        Step::Quiet => Json(json!({ "version": "1.0", "response": {} })).into_response(),
        Step::Run(command) => {
            let deadline = alexa.cfg.deadline;
            let (a, rt) = (app.clone(), Handle::current());
            let job = tokio::task::spawn_blocking(move || crate::voice::run(&a, &rt, &command, room.as_deref()));
            match tokio::time::timeout(deadline, job).await {
                Ok(Ok(out)) => {
                    let say = out["say"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Done.");
                    Json(speak(say, true)).into_response()
                }
                Ok(Err(e)) => crate::internal(e),
                // Still running; it finishes and is logged like any other command.
                Err(_) => Json(speak("Working on it.", true)).into_response(),
            }
        }
    }
}

/// Skill id and timestamp, on the parsed body.
pub fn check_request(req: &Value, skill_id: &str, now: i64) -> Result<(), &'static str> {
    let app_id = req
        .pointer("/context/System/application/applicationId")
        .or_else(|| req.pointer("/session/application/applicationId"))
        .and_then(Value::as_str);
    if app_id != Some(skill_id) {
        return Err("wrong skill id");
    }
    let ts = req.pointer("/request/timestamp").and_then(Value::as_str).ok_or("no timestamp")?;
    let ts = chrono::DateTime::parse_from_rfc3339(ts).map_err(|_| "bad timestamp")?.timestamp();
    if (now - ts).abs() > MAX_SKEW_SECS {
        return Err("timestamp too far from now");
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
pub enum Step {
    /// Say this; `end` closes the session, otherwise Alexa listens again.
    Say { text: String, end: bool },
    /// Run this through the voice pipeline and say its reply.
    Run(String),
    /// Answer with nothing (SessionEndedRequest).
    Quiet,
}

const HELP: &str = "Tell me what to do with the house. For example, say: turn on the loft lights, \
    or, is the porch light on. What should I do?";
const NOT_HEARD: &str = "Sorry, I didn't catch that. Try: tell Arbi to turn on the loft lights.";

pub fn what_to_do(req: &Value) -> Step {
    let say = |t: &str, end| Step::Say { text: t.to_string(), end };
    match req.pointer("/request/type").and_then(Value::as_str).unwrap_or("") {
        "LaunchRequest" => say("Arbi here. What should I do?", false),
        "SessionEndedRequest" => Step::Quiet,
        "IntentRequest" => {
            let intent = req.pointer("/request/intent/name").and_then(Value::as_str).unwrap_or("");
            match intent {
                "AMAZON.HelpIntent" => say(HELP, false),
                "AMAZON.StopIntent" | "AMAZON.CancelIntent" | "AMAZON.NavigateHomeIntent" => say("Okay.", true),
                "AMAZON.FallbackIntent" => say(NOT_HEARD, true),
                _ => match command_text(req, intent) {
                    Some(text) => Step::Run(text),
                    None => say(NOT_HEARD, true),
                },
            }
        }
        _ => say(NOT_HEARD, true),
    }
}

/// The words spoken after "tell Arbi to": the intent's leading word, if any,
/// and the `rest` slot.
fn command_text(req: &Value, intent: &str) -> Option<String> {
    let rest = req.pointer("/request/intent/slots/rest/value").and_then(Value::as_str).unwrap_or("").trim();
    if rest.is_empty() {
        return None;
    }
    let lead = match intent {
        "Command" => String::new(),
        _ => {
            let word = intent.strip_prefix("Say_")?;
            match word {
                "whats" => "what's".to_string(),
                "wheres" => "where's".to_string(),
                "whos" => "who's".to_string(),
                "hows" => "how's".to_string(),
                "dont" => "don't".to_string(),
                w => w.replace('_', " "),
            }
        }
    };
    let text = if lead.is_empty() { rest.to_string() } else { format!("{lead} {rest}") };
    (text.len() <= 500).then_some(text)
}

pub fn speak(text: &str, end: bool) -> Value {
    let mut response = json!({
        "outputSpeech": { "type": "PlainText", "text": text },
        "shouldEndSession": end,
    });
    if !end {
        response["reprompt"] = json!({ "outputSpeech": { "type": "PlainText", "text": "What should I do?" } });
    }
    json!({ "version": "1.0", "response": response })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(name: &str, rest: Option<&str>) -> Value {
        let slots = match rest {
            Some(r) => json!({ "rest": { "name": "rest", "value": r } }),
            None => json!({ "rest": { "name": "rest" } }),
        };
        json!({ "request": { "type": "IntentRequest", "intent": { "name": name, "slots": slots } } })
    }

    #[test]
    fn puts_the_leading_word_back() {
        assert_eq!(what_to_do(&intent("Say_turn", Some("on the loft lights"))), Step::Run("turn on the loft lights".into()));
        assert_eq!(what_to_do(&intent("Say_whats", Some("the temperature"))), Step::Run("what's the temperature".into()));
        assert_eq!(what_to_do(&intent("Say_good_night", Some("everyone"))), Step::Run("good night everyone".into()));
        assert_eq!(what_to_do(&intent("Command", Some("dim the office"))), Step::Run("dim the office".into()));
        assert!(matches!(what_to_do(&intent("Say_turn", None)), Step::Say { end: true, .. }));
        assert!(matches!(what_to_do(&intent("Other", Some("x"))), Step::Say { end: true, .. }));
    }

    #[test]
    fn built_in_requests() {
        let req = |t: &str| json!({ "request": { "type": t } });
        assert!(matches!(what_to_do(&req("LaunchRequest")), Step::Say { end: false, .. }));
        assert_eq!(what_to_do(&req("SessionEndedRequest")), Step::Quiet);
        assert!(matches!(what_to_do(&intent("AMAZON.HelpIntent", None)), Step::Say { end: false, .. }));
        assert!(matches!(what_to_do(&intent("AMAZON.StopIntent", None)), Step::Say { end: true, .. }));
    }

    #[test]
    fn skill_id_and_timestamp() {
        let req = json!({
            "context": { "System": { "application": { "applicationId": "amzn1.ask.skill.ours" } } },
            "request": { "timestamp": "2027-01-15T08:00:00Z" },
        });
        let t = chrono::DateTime::parse_from_rfc3339("2027-01-15T08:00:00Z").unwrap().timestamp();
        assert_eq!(check_request(&req, "amzn1.ask.skill.ours", t + 150), Ok(()));
        assert_eq!(check_request(&req, "amzn1.ask.skill.ours", t - 150), Ok(()));
        assert!(check_request(&req, "amzn1.ask.skill.ours", t + 151).is_err());
        assert!(check_request(&req, "amzn1.ask.skill.other", t).is_err());
    }

    #[test]
    fn rooms_from_env() {
        let r = parse_rooms("amzn1.ask.device.A = Loft; amzn1.ask.device.B=Office;;bad");
        assert_eq!(r.get("amzn1.ask.device.A").map(String::as_str), Some("Loft"));
        assert_eq!(r.get("amzn1.ask.device.B").map(String::as_str), Some("Office"));
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn reprompts_only_when_listening() {
        assert!(speak("x", true)["response"].get("reprompt").is_none());
        assert_eq!(speak("x", false)["response"]["shouldEndSession"], false);
    }
}
