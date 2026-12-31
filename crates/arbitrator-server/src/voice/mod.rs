//! Voice commands: `POST /v1/voice` with `{"text": "...", "room": "..."}`.
//!
//! The same pipeline MeatHandler ran, now built from Arbitrator's database, so
//! the model sees the names, aliases and rooms people set in the app:
//!
//! 1. Memory ("remember that ..."), clock, name ("what's your name"), sun and
//!    weather questions are answered directly. The sun comes from `sun.sun` in
//!    the database (pushed by Home Assistant), the forecast from Home
//!    Assistant's REST API.
//!    "Play ..." goes to the speaker in the room as a request for its own
//!    assistant, and "tell the TV ..." shows a message on it (media.rs).
//! 2. "What room am I in" is answered from the room the phone sent.
//!    Questions about a device's state ("is the porch light on") or a room's
//!    ("are the lights on") are answered from the database (state.rs).
//! 3. A phrase matcher handles plain "turn on/off <device>" commands, and
//!    "turn on/off the lights" acts on the room said, or the speaker's room.
//! 4. Home Assistant's Assist gets the next try, when it is on and knows the
//!    sentence. Its guesses are not used, and a question never makes it switch
//!    anything. A question goes to the model as well after 3 s, and the first
//!    answer counts.
//! 5. Anything else goes to llama-server on the Pi 5, held to a grammar of the
//!    real devices and their actions. Its spoken answers pass the answer gate
//!    (the `answer_gate` rule) or become "I don't know".
//! 6. Actions run through the device's connector, all of a room's together,
//!    and every command is logged to the `commands` table.
//!
//! The spoken `say` text is English, as MeatHandler's was; errors outside the
//! pipeline are machine codes like every other route.
//!
//! A background thread keeps the LLM warm: at the start, when the prompt
//! changes (devices, names, facts) and every 5 minutes, it sends one throwaway
//! request so the model has read the device list before the next real command.

mod house;
pub mod lexicon;
mod logic;
pub(crate) mod media;
mod state;
mod weather;

use std::{
    collections::HashMap,
    sync::{mpsc, Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use arbitrator_api::{codes, Home};
use arbitrator_connectors::{Assistant, Connector, ConnectorError, Understood};
use arbitrator_core::{home, house as db_house, Action};
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::runtime::Handle;

use self::{
    house::{AnswerRules, MemoryCmd},
    lexicon::lex,
    logic::{Entity, Intent, Outcome, RoomCommand, RoomName},
};
use crate::{error, internal, room_lights::load_home, App};

/// Domains the model may act on. Sensors, the sun and the weather are in the
/// database for questions, not for commands.
const DOMAINS: [&str; 10] =
    ["light", "switch", "fan", "cover", "lock", "climate", "media_player", "scene", "script", "automation"];
/// How often the model is asked to go over its prompt again. While it still
/// has it that takes about a second; after a restart of llama-server this is
/// what finds out and has it read the prompt again.
const WARM_EVERY: Duration = Duration::from_secs(5 * 60);
/// The first wait when the model doesn't answer. Doubles up to [`WARM_EVERY`].
const WARM_RETRY: Duration = Duration::from_secs(30);
/// Edits often come a few at a time, so give the next one this long.
const EDITS_SETTLE: Duration = Duration::from_secs(2);
/// A warm-up that took longer than this read the whole prompt.
const WARM_IS_QUICK: Duration = Duration::from_secs(5);

/// How long Home Assistant's REST API gets to answer, and Assist to say what it
/// would do.
const HA_WAIT: Duration = Duration::from_secs(15);
/// How long Assist gets for a question before the model is asked too. It loads
/// its sentences for the first one after a restart, which is slow on a small
/// Home Assistant machine, and the model answers in under 2 s. A command waits
/// until Assist is done: it may be carrying it out, and the model would do it a
/// second time.
const ASSIST_HEAD_START: Duration = Duration::from_secs(3);

/// Voice settings, from `ARB_*` variables (see config.rs).
#[derive(Debug, Clone, Default)]
pub struct VoiceConfig {
    /// llama-server, e.g. `http://<llm-host>:<port>`. Without it only the
    /// matcher, Assist and the direct answers work.
    pub llm_url: Option<String>,
    /// Home Assistant's REST API for Assist, the forecast and the sun's
    /// fallback.
    pub ha: Option<HaRest>,
    /// Try Assist before the model.
    pub assist: bool,
    /// The weather entity to use instead of the first one found.
    pub weather_entity: Option<String>,
    /// Keep the LLM warm in the background.
    pub keep_warm: bool,
    /// The house-wide Home Assistant sensor room presence writes ("Current
    /// Room"); each person also gets `sensor.homevoice_room_<name>`.
    pub presence_entity: String,
    /// The Alexa skill endpoint, `POST /v1/alexa` (alexa/mod.rs).
    pub alexa: Option<crate::alexa::AlexaConfig>,
}

#[derive(Debug, Clone)]
pub struct HaRest {
    pub url: String,
    pub token: String,
}

pub struct Voice {
    cfg: VoiceConfig,
    /// Fingerprint of the prompt the LLM's cache holds. Held while warming, so
    /// two warm-ups never run at once.
    warmed: Mutex<Option<u64>>,
    /// Set when names, rooms or facts may have changed (see [`Voice::edited`]).
    edits: (Mutex<bool>, Condvar),
    alexa: Option<crate::alexa::Alexa>,
}

impl Voice {
    pub fn new(cfg: VoiceConfig) -> Self {
        let alexa = cfg.alexa.clone().map(crate::alexa::Alexa::new);
        Voice { cfg, warmed: Mutex::new(None), edits: Default::default(), alexa }
    }

    pub(crate) fn alexa(&self) -> Option<&crate::alexa::Alexa> {
        self.alexa.as_ref()
    }

    pub fn config(&self) -> &VoiceConfig {
        &self.cfg
    }

    /// Names, rooms or facts may have changed: have the warm-up thread compare
    /// the prompt with the one the model has read. Cheap when nothing did.
    pub(crate) fn edited(&self) {
        *self.edits.0.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.edits.1.notify_all();
    }

    /// Wait for an edit, `max` at most. Returns whether there was one.
    fn wait_for_edit(&self, max: Duration) -> bool {
        let told = self.edits.0.lock().unwrap_or_else(|p| p.into_inner());
        let (mut told, _) = self.edits.1.wait_timeout_while(told, max, |t| !*t).unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *told)
    }
}

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/v1/voice", post(handle))
        .route("/v1/voice/refresh", post(refresh))
        .route("/v1/voice/rooms", get(get_rooms))
        .route("/v1/voice/facts", get(get_facts).put(put_facts))
        .route("/v1/voice/gate", get(get_gate).patch(patch_gate))
}

// ---------- What the pipeline reads from the database ----------

struct Snapshot {
    home: Home,
    entities: Vec<Entity>,
    /// entity id -> connector id
    sources: HashMap<String, String>,
    facts: String,
    rules: AnswerRules,
}

/// The controllable entities as voice sees them. A device with one such
/// entity lends it the device's name; in a device with several, the one that
/// matches the device's kind gets the device's name and the others keep their
/// own. All of them carry the device's aliases and room.
fn voice_entities(home: &Home) -> (Vec<Entity>, HashMap<String, String>) {
    let rooms: HashMap<i64, &str> = home.rooms.iter().map(|r| (r.id, r.name.as_str())).collect();
    let mut out = Vec::new();
    let mut sources = HashMap::new();
    for d in &home.devices {
        let controls: Vec<_> = d.entities.iter().filter(|e| DOMAINS.contains(&e.domain.as_str())).collect();
        let primary = controls.iter().position(|e| e.domain == d.kind).unwrap_or(0);
        for (i, e) in controls.iter().enumerate() {
            let name = if controls.len() == 1 || i == primary { d.name.clone() } else { e.name.clone() };
            out.push(Entity {
                id: e.id.clone(),
                name,
                room: d.room_id.and_then(|r| rooms.get(&r)).map(|s| s.to_string()),
                aliases: d.aliases.clone(),
                kind: d.kind.clone(),
                actions: e.actions.clone(),
            });
            sources.insert(e.id.clone(), e.source.clone());
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out.dedup_by(|a, b| a.id == b.id);
    (out, sources)
}

fn snapshot(conn: &Connection) -> rusqlite::Result<Snapshot> {
    let home = load_home(conn, false)?;
    let (entities, sources) = voice_entities(&home);
    let facts = db_house::get_facts(conn)?.join("\n");
    let rules = read_rules(conn)?;
    Ok(Snapshot { home, entities, sources, facts, rules })
}

impl App {
    fn lock_db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|p| p.into_inner())
    }
}

// ---------- Routes ----------

#[derive(Deserialize)]
struct VoiceRequest {
    text: String,
    /// The room the phone thinks it's in, if any.
    #[serde(default)]
    room: Option<String>,
    /// The phone's presence beacon: without a room, the room presence puts
    /// that phone in is used.
    #[serde(default)]
    beacon: Option<String>,
}

async fn handle(State(app): State<Arc<App>>, body: Result<Json<VoiceRequest>, JsonRejection>) -> Response {
    let Ok(Json(req)) = body else { return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST) };
    let text = req.text.trim().to_string();
    if text.is_empty() || text.len() > 500 {
        return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST);
    }
    let room = req
        .room
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty() && r.len() <= 60)
        .or_else(|| req.beacon.as_deref().and_then(|b| crate::presence::room_for(&app, b)));
    let rt = Handle::current();
    match tokio::task::spawn_blocking(move || run(&app, &rt, &text, room.as_deref())).await {
        Ok(body) => Json(body).into_response(),
        Err(e) => internal(e),
    }
}

/// `POST /v1/voice/refresh`: refresh every source, then warm the LLM if the
/// device list changed, so the retry that usually follows is fast. Can take
/// up to a minute when it warms.
async fn refresh(State(app): State<Arc<App>>) -> Response {
    let started = Instant::now();
    let before = match app.db(|c| snapshot(c)).await {
        Ok(s) => s.entities,
        Err(e) => return internal(e),
    };
    let Some(report) = app.refresh().await else { return error(StatusCode::CONFLICT, codes::REFRESH_BUSY) };
    if let Some(bad) = report.sources.iter().find(|s| !s.ok) {
        return error(StatusCode::BAD_GATEWAY, bad.error.as_deref().unwrap_or(codes::INTERNAL));
    }
    crate::automations::room_rules::resync_soon(&app);
    let a = app.clone();
    let out = tokio::task::spawn_blocking(move || {
        let after = snapshot(&a.lock_db())?.entities;
        let warmed = match ensure_warm(&a) {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!("voice: warm-up after refresh failed: {e:#}");
                false
            }
        };
        anyhow::Ok((after, warmed))
    })
    .await;
    let (after, warmed) = match out {
        Ok(Ok(x)) => x,
        Ok(Err(e)) => return internal(e),
        Err(e) => return internal(e),
    };
    let names = |a: &[Entity], b: &[Entity]| -> Vec<String> {
        a.iter().filter(|e| !b.iter().any(|o| o.id == e.id)).map(|e| e.name.clone()).collect()
    };
    Json(json!({
        "ok": true,
        "devices": after.len(),
        "added": names(&after, &before),
        "removed": names(&before, &after),
        "warmed": warmed,
        "ms": started.elapsed().as_millis() as u64,
    }))
    .into_response()
}

/// `GET /v1/voice/rooms`: room names, for the phone's room picker.
async fn get_rooms(State(app): State<Arc<App>>) -> Response {
    match app.db(|c| home::load_home(c, false)).await {
        Ok(h) => {
            let mut rooms: Vec<String> = h.rooms.into_iter().map(|r| r.name).collect();
            rooms.sort_by_key(|r| r.to_lowercase());
            Json(json!({ "rooms": rooms })).into_response()
        }
        Err(e) => internal(e),
    }
}

fn read_rules(conn: &Connection) -> rusqlite::Result<AnswerRules> {
    Ok(match db_house::get_rule(conn, db_house::ANSWER_GATE)? {
        Some(v) => serde_json::from_value(v).unwrap_or_else(|e| {
            tracing::warn!("voice: the answer gate rule doesn't parse, using the default: {e}");
            AnswerRules::default()
        }),
        None => AnswerRules::default(),
    })
}

/// `GET /v1/voice/gate`: `{"open": true}` when the model may answer any
/// question, false when only the allowed kinds (math, units, facts, small
/// talk) get its answer.
async fn get_gate(State(app): State<Arc<App>>) -> Response {
    match app.db(|c| read_rules(c)).await {
        Ok(r) => Json(json!({ "open": r.general })).into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct GatePatch {
    open: bool,
}

/// `PATCH /v1/voice/gate` with `{"open": bool}`. Keeps the rest of the rule.
async fn patch_gate(State(app): State<Arc<App>>, body: Result<Json<GatePatch>, JsonRejection>) -> Response {
    let Ok(Json(p)) = body else { return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST) };
    let now = arbitrator_core::now();
    let out = app
        .db(move |c| {
            let mut r = read_rules(c)?;
            r.general = p.open;
            let body = serde_json::to_value(&r).unwrap_or_default();
            db_house::set_rule(c, db_house::ANSWER_GATE, "answer_gate", &body, now)?;
            Ok::<_, rusqlite::Error>(r.general)
        })
        .await;
    match out {
        Ok(open) => Json(json!({ "ok": true, "open": open })).into_response(),
        Err(e) => internal(e),
    }
}

/// `GET /v1/voice/facts`: the facts as one text, a fact per line, as the
/// phone's editor expects. `/v1/facts` has the same facts as a list.
async fn get_facts(State(app): State<Arc<App>>) -> Response {
    match app.db(|c| db_house::get_facts(c)).await {
        Ok(f) => Json(json!({ "facts": f.join("\n"), "max_chars": db_house::MAX_FACTS_CHARS })).into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct FactsText {
    facts: String,
}

/// `PUT /v1/voice/facts` with `{"facts": "..."}`. The warm-up thread is told
/// (`note_edits` in lib.rs) and has the model read the new facts.
async fn put_facts(State(app): State<Arc<App>>, body: Result<Json<FactsText>, JsonRejection>) -> Response {
    let Ok(Json(f)) = body else { return error(StatusCode::BAD_REQUEST, codes::INVALID_REQUEST) };
    let facts = db_house::facts_from_text(&f.facts);
    let now = arbitrator_core::now();
    match app.db(move |c| db_house::set_facts(c, &facts, now)).await {
        Ok(true) => match app.db(|c| db_house::get_facts(c)).await {
            Ok(f) => Json(json!({ "ok": true, "facts": f.join("\n") })).into_response(),
            Err(e) => internal(e),
        },
        Ok(false) => error(StatusCode::PAYLOAD_TOO_LARGE, codes::FACTS_TOO_LONG),
        Err(e) => internal(e),
    }
}

// ---------- The pipeline ----------

/// Run a command and log what came of it.
pub(crate) fn run(app: &App, rt: &Handle, heard: &str, room: Option<&str>) -> Value {
    let out = run_inner(app, rt, heard, room);
    tracing::info!(
        heard,
        room = out["room"].as_str().or(room),
        source = out["source"].as_str().unwrap_or(""),
        ok = out["ok"].as_bool().unwrap_or(false),
        say = out["say"].as_str().unwrap_or(""),
        ms = out["ms"].as_u64().unwrap_or(0),
        "voice"
    );
    let local = chrono::Local::now();
    let raw = out.to_string();
    if let Err(e) = db_house::insert_command(&app.lock_db(), &out, local.timestamp(), &local.to_rfc3339(), &raw) {
        tracing::warn!("voice: could not log the command: {e}");
    }
    out
}

/// A reply that didn't need a device or the model.
fn direct_reply(heard: &str, source: &str, ok: bool, say: String, started: Instant) -> Value {
    json!({
        "heard": heard, "room": null, "ok": ok, "say": say, "can_refresh": false,
        "source": source, "action": "answer", "entity_id": "", "value": null,
        "ms": started.elapsed().as_millis() as u64,
    })
}

fn run_inner(app: &App, rt: &Handle, heard: &str, room: Option<&str>) -> Value {
    let started = Instant::now();
    let v = &app.voice;
    if let Some(cmd) = house::memory_command(heard) {
        let (ok, say) = memory(app, &cmd);
        v.edited();
        return direct_reply(heard, "memory", ok, say, started);
    }
    // Before the questions: a message for the TV may be about the time or the
    // weather, and so may a song.
    if media::may_be(heard) {
        match snapshot(&app.lock_db()) {
            Ok(snap) => {
                if let Some(out) = play_or_show(app, rt, heard, room, &snap, started) {
                    return out;
                }
            }
            Err(e) => tracing::error!("voice: could not read the database: {e}"),
        }
    }
    if let Some(say) = house::clock_answer(heard, house::now()) {
        return direct_reply(heard, "clock", true, say, started);
    }
    if let Some(say) = logic::own_name_answer(heard) {
        return direct_reply(heard, "name", true, say, started);
    }
    let snap = match snapshot(&app.lock_db()) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("voice: could not read the database: {e}");
            return direct_reply(heard, "error", false, "Sorry, something went wrong on my end.".into(), started);
        }
    };
    if let Some(q) = house::sun_question(heard) {
        // Never the model's guess: it doesn't know where the house is.
        let (ok, say) = match sun_state(v, &snap.home) {
            Ok(state) => match house::sun_answer(q, &state, &chrono::Local::now()) {
                Some(say) => (true, say),
                None => (false, "Home Assistant doesn't have the sun times.".to_string()),
            },
            Err(e) => {
                tracing::warn!("voice: sun.sun: {e:#}");
                (false, "I can't reach Home Assistant for the sun times right now.".to_string())
            }
        };
        return direct_reply(heard, "sun", ok, say, started);
    }
    if let Some(q) = weather::question(heard).filter(|_| !logic::names_indoor_room(heard)) {
        let (ok, say) = match weather_answer(v, &snap.home, q) {
            Ok(say) => (true, say),
            Err(e) => {
                tracing::warn!("voice: weather: {e:#}");
                (false, format!("I couldn't get the forecast from Home Assistant: {e}"))
            }
        };
        return direct_reply(heard, "weather", ok, say, started);
    }
    if logic::asks_own_room(heard) {
        let rooms: Vec<(String, Vec<String>, Option<String>)> =
            snap.home.rooms.iter().map(|r| (r.name.clone(), r.aliases.clone(), r.floor.clone())).collect();
        let mut out = direct_reply(heard, "presence", room.is_some(), logic::own_room_answer(room, &rooms), started);
        out["room"] = json!(room);
        return out;
    }
    if let Some(say) = state::answer(heard, room, &snap.home, &snap.entities) {
        return direct_reply(heard, "state", true, say, started);
    }

    let entities = &snap.entities;
    let facts = &snap.facts;
    // The matcher only sees what was said: "in the office" would make it pick
    // the light called "Office" for "turn on the lamp". For a command, the
    // model and the guards get the room. A question means what it says, and
    // most have nothing to do with the room.
    let asks = logic::is_question(heard);
    let (placed, own_room) = logic::with_room(heard, room, entities);
    let (text, room_used) = if asks { (heard, None) } else { (placed.as_str(), own_room.clone()) };
    let matched = logic::match_phrase(heard, entities);
    // Why a command that names a kind of device, not a device, couldn't be
    // settled here. Said if the model can't settle it either.
    let mut unsettled: Option<String> = None;
    if matched.is_none() {
        let rooms: Vec<RoomName> = snap.home.rooms.iter().map(Into::into).collect();
        match logic::room_command(heard, room, &rooms, entities) {
            RoomCommand::NotOne => {}
            RoomCommand::Act { action, value, room, kind, ids } => {
                return room_reply(app, rt, heard, &snap, &action, value, &room, &kind, &ids, started);
            }
            RoomCommand::NoneThere { room, kind } => {
                let kind = lex().kind_name(&kind, false);
                unsettled = Some(lex().say("none_there", &[("kind", &kind), ("room", &room)]));
            }
            RoomCommand::NoRoom { kind } => {
                let kind = lex().kind_name(&kind, false);
                unsettled = Some(lex().say("no_room", &[("kind", &kind)]));
            }
        }
    }
    let (intent, source) = match matched {
        Some(i) => (Ok(i), "matcher"),
        None => {
            let by_assist = |(text, a): (String, logic::AssistReply)| {
                tracing::info!(text, kind = %a.kind, "voice: Home Assistant Assist handled it");
                let room = own_room.as_deref().filter(|_| text == placed);
                json!({
                    "heard": heard, "room": room, "ok": a.ok, "say": a.say, "can_refresh": false,
                    "source": "assist", "action": a.kind, "entity_id": "", "value": null,
                    "ms": started.elapsed().as_millis() as u64,
                })
            };
            // The other wording is for what doesn't make sense with the room
            // ("add milk to the shopping list") or without it ("what's the
            // temperature").
            let mut wordings = vec![text.to_string(), if asks { placed.clone() } else { heard.to_string() }];
            wordings.dedup();
            let assist = ask_assist(app, rt, wordings, asks);
            let gate = asks.then(|| snap.rules.decide(heard, facts));
            let head_start = matches!(gate, Some((true, _))).then_some(ASSIST_HEAD_START);
            if let Some(a) = head_start.map_or_else(|| assist.wait(), |t| assist.within(t)) {
                return by_assist(a);
            }
            // A question the model can't be trusted with: don't spend time on a guess.
            if let Some((false, why)) = gate {
                let mut out = direct_reply(heard, "policy", true, snap.rules.dont_know.clone(), started);
                out["gate"] = json!(why);
                return out;
            }
            let answer = ask_llm(v, text, entities, facts);
            // Assist may have finished meanwhile. It knows the house, the model
            // guesses. Without an answer from the model it gets its full time.
            if let Some(a) = if answer.is_ok() { assist.within(Duration::ZERO) } else { assist.wait() } {
                return by_assist(a);
            }
            (answer, "llm")
        }
    };
    let think_ms = started.elapsed().as_millis() as u64;
    let mut intent = match intent {
        Ok(i) => i,
        Err(e) => {
            tracing::warn!("voice: llm failed: {e}");
            let say = match &unsettled {
                Some(why) => why.clone(),
                None => e.say(),
            };
            return json!({ "heard": heard, "room": room_used, "ok": false, "say": say,
                           "source": source, "error": e.code(), "detail": e.to_string(),
                           "ms": think_ms, "can_refresh": false });
        }
    };
    if source == "llm" {
        // That request read the current prompt, so the cache is warm now.
        mark_warm(v, entities, facts);
    }
    let mut gate = Value::Null;
    if intent.action == "answer" {
        let (allowed, why) = snap.rules.decide(heard, facts);
        if !allowed {
            tracing::info!(text, said = %intent.say, gate = %why, "voice: dropped the model's answer");
            intent.say = if asks {
                snap.rules.dont_know.clone()
            } else {
                lex().say("no_match", &[])
            };
        }
        gate = json!(why);
    }
    let out = carry_out(app, rt, &intent, text, &snap);
    tracing::debug!(text, source, action = %intent.action, entity = %intent.entity_id, ok = out.ok, think_ms, "voice: intent");
    json!({
        "heard": heard,
        "room": room_used,
        "ok": out.ok,
        "say": out.say,
        "can_refresh": out.can_refresh,
        "source": source,
        "action": intent.action,
        "entity_id": intent.entity_id,
        "value": intent.value,
        "gate": gate,
        "ms": started.elapsed().as_millis() as u64,
    })
}

/// Music for a speaker, or a message for a TV. None when it's neither.
fn play_or_show(app: &App, rt: &Handle, heard: &str, room: Option<&str>, snap: &Snapshot, started: Instant) -> Option<Value> {
    let rooms: Vec<RoomName> = snap.home.rooms.iter().map(Into::into).collect();
    let (action, entity_id, ok, say) = match media::command(heard, room, &rooms, &snap.entities)? {
        media::Media::Say(say) => ("answer", String::new(), false, say),
        media::Media::Do { action, id, text, say } => {
            let name = entity_name(snap, &id);
            let off = snap.home.devices.iter().flat_map(|d| &d.entities).any(|e| {
                e.id == id && e.state.as_ref().is_some_and(|s| s.value == "off")
            });
            let source = snap.sources.get(&id);
            let connector = source.and_then(|s| app.connectors.iter().find(|c| c.id() == s));
            let (ok, say) = match connector {
                _ if off && action == media::SHOW => (false, lex().say("tv_is_off", &[("name", &name)])),
                None => (false, lex().say("cant_reach", &[("name", &name)])),
                Some(c) => {
                    let a = Action { external_id: id.clone(), action: action.into(), option: Some(text), ..Default::default() };
                    match rt.block_on(c.execute(&a)) {
                        Ok(_) => (true, say),
                        Err(e) => (false, no_response(snap, c.id(), &a, &e)),
                    }
                }
            };
            (action, id, ok, say)
        }
    };
    let mut out = direct_reply(heard, "media", ok, say, started);
    out["action"] = json!(action);
    out["entity_id"] = json!(entity_id);
    Some(out)
}

/// "Remember that ...", "forget ...", "what do you remember".
fn memory(app: &App, cmd: &MemoryCmd) -> (bool, String) {
    let mut conn = app.lock_db();
    let current = match db_house::get_facts(&conn) {
        Ok(f) => f.join("\n"),
        Err(e) => return (false, format!("I couldn't read the house facts: {e}")),
    };
    let mut save = |new: &str| {
        db_house::set_facts(&mut conn, &db_house::facts_from_text(new), arbitrator_core::now())
            .map_err(|e| e.to_string())
            .and_then(|ok| if ok { Ok(()) } else { Err("that's more than I can remember".to_string()) })
    };
    match cmd {
        MemoryCmd::List => {
            let lines: Vec<&str> = house::fact_lines(&current).collect();
            match lines.len() {
                0 => (true, "I don't have any house facts yet. Say \"remember that\" and a fact.".into()),
                n => {
                    let spoken: Vec<&str> = lines.iter().take(5).copied().collect();
                    let more = if n > 5 { format!(" And {} more in the app.", n - 5) } else { String::new() };
                    (true, format!("I remember: {}{more}", spoken.join(" ")))
                }
            }
        }
        MemoryCmd::Remember(fact) => match house::add_fact(&current, fact) {
            Ok(new) => match save(&new) {
                Ok(()) => (true, format!("Got it. I'll remember that {}", house::lower_first(fact))),
                Err(e) => (false, format!("I couldn't save that: {e}")),
            },
            Err(why) => (false, why.to_string()),
        },
        MemoryCmd::Forget(what) => match house::remove_fact(&current, what) {
            Some((new, removed)) => match save(&new) {
                Ok(()) => (true, format!("Okay, I forgot that {}", house::lower_first(&removed))),
                Err(e) => (false, format!("I couldn't save that: {e}")),
            },
            None => (false, "I don't remember anything like that.".into()),
        },
    }
}

fn carry_out(app: &App, rt: &Handle, i: &Intent, text: &str, snap: &Snapshot) -> Outcome {
    if let Some(o) = logic::check(i, text, &snap.entities) {
        return o;
    }
    // check() returned None: the entity exists and the action fits it.
    let name = entity_name(snap, &i.entity_id);
    match execute(app, rt, i, snap) {
        Ok(()) => logic::outcome(true, logic::confirmation(i, &name), false),
        Err(say) => logic::outcome(false, say, false),
    }
}

fn entity_name(snap: &Snapshot, id: &str) -> String {
    snap.entities.iter().find(|e| e.id == id).map(|e| e.name.clone()).unwrap_or_default()
}

/// The connector that owns the intent's entity, and the action for it. Err is
/// what to say.
fn resolve<'a>(app: &'a App, i: &Intent, snap: &Snapshot) -> Result<(&'a Arc<dyn Connector>, Action), String> {
    let name = entity_name(snap, &i.entity_id);
    let Some(action) = logic::action_for(i, &snap.entities) else {
        return Err(lex().say("cant_do", &[("name", &name)]));
    };
    let connector = snap.sources.get(&i.entity_id).and_then(|s| app.connectors.iter().find(|c| c.id() == s));
    match connector {
        Some(c) => Ok((c, action)),
        None => Err(lex().say("cant_reach", &[("name", &name)])),
    }
}

/// What to say when a connector could not carry out an action.
fn no_response(snap: &Snapshot, source: &str, a: &Action, e: &ConnectorError) -> String {
    tracing::warn!(entity = %a.external_id, action = %a.action, source, "voice: action failed: {e}");
    let name = entity_name(snap, &a.external_id);
    lex().say("no_response", &[("name", &name), ("code", &e.code().replace('_', " "))])
}

/// Hand one action to the connector that owns the entity. Err is what to say.
fn execute(app: &App, rt: &Handle, i: &Intent, snap: &Snapshot) -> Result<(), String> {
    let (connector, action) = resolve(app, i, snap)?;
    rt.block_on(connector.execute(&action)).map(|_| ()).map_err(|e| no_response(snap, connector.id(), &action, &e))
}

/// The same for several at once: each source gets all of its actions
/// together. One result per intent, in order.
fn execute_all(app: &App, rt: &Handle, intents: &[Intent], snap: &Snapshot) -> Vec<Result<(), String>> {
    let mut results = vec![Ok(()); intents.len()];
    let mut todo = Vec::new();
    for (n, i) in intents.iter().enumerate() {
        match resolve(app, i, snap) {
            Ok((connector, action)) => todo.push((n, (connector.id(), action))),
            Err(say) => results[n] = Err(say),
        }
    }
    let (places, actions): (Vec<usize>, Vec<(&str, Action)>) = todo.into_iter().unzip();
    let answers = rt.block_on(app.execute_all(&actions));
    for ((n, (source, action)), answer) in places.into_iter().zip(&actions).zip(answers) {
        results[n] = answer.map(|_| ()).map_err(|e| no_response(snap, source, action, &e));
    }
    results
}

/// Run a room-level command ("turn off the lights") on every match, together.
#[allow(clippy::too_many_arguments)]
fn room_reply(
    app: &App,
    rt: &Handle,
    heard: &str,
    snap: &Snapshot,
    action: &str,
    value: Option<f64>,
    room: &str,
    kind: &str,
    ids: &[String],
    started: Instant,
) -> Value {
    // Some lights' remotes only toggle, so "off" would turn one on that is
    // off. A light named by itself always gets its command (the matcher).
    let wanted = action.strip_prefix("turn_").filter(|_| kind == "light");
    let (already, todo): (Vec<String>, Vec<String>) = ids.iter().cloned().partition(|id| {
        let e = snap.home.devices.iter().flat_map(|d| &d.entities).find(|e| &e.id == id);
        e.zip(wanted).is_some_and(|(e, value)| app.is_already(e, value))
    });
    let names: Vec<String> = already.iter().map(|id| entity_name(snap, id)).collect();
    let nothing = logic::already(action, room, kind, &names).filter(|_| todo.is_empty());
    let ids = if todo.is_empty() { &already } else { &todo };
    let intents: Vec<Intent> = todo
        .iter()
        .map(|id| Intent { action: action.into(), entity_id: id.clone(), value, say: String::new() })
        .collect();
    let mut done = Vec::new();
    let mut failed = Vec::new();
    for (id, result) in todo.iter().zip(execute_all(app, rt, &intents, snap)) {
        match result {
            Ok(()) => done.push(entity_name(snap, id)),
            Err(say) => failed.push(say),
        }
    }
    let say = match (done.is_empty(), failed.as_slice()) {
        (true, []) => nothing.unwrap_or_default(),
        (false, []) => logic::room_confirmation(action, value, room, kind, &done),
        (true, [one]) => one.clone(),
        (true, _) => {
            let none = lex().say("none_responded", &[("kinds", &lex().kind_name(kind, true)), ("room", room)]);
            format!("{none} {}", failed[0])
        }
        (false, _) => format!("{} {}", logic::room_confirmation(action, value, room, kind, &done), failed.join(" ")),
    };
    json!({
        "heard": heard,
        "room": if room.is_empty() { Value::Null } else { json!(room) },
        "ok": failed.is_empty(),
        "say": say,
        "can_refresh": false,
        "source": "room",
        "action": action,
        "entity_id": ids.join(", "),
        "value": value,
        "ms": started.elapsed().as_millis() as u64,
    })
}

// ---------- Home Assistant REST ----------

/// Any Home Assistant REST call: (status, body). An error status is returned,
/// not an Err, so callers can explain it.
pub(crate) fn ha(v: &Voice, method: &str, path: &str, body: Option<&Value>) -> anyhow::Result<(u16, String)> {
    let Some(h) = &v.cfg.ha else { anyhow::bail!("Home Assistant is not configured (ARB_HA_URL, ARB_HA_TOKEN)") };
    rest(h, method, path, body)
}

fn rest(h: &HaRest, method: &str, path: &str, body: Option<&Value>) -> anyhow::Result<(u16, String)> {
    let req = ureq::request(method, &format!("{}{path}", h.url.trim_end_matches('/')))
        .timeout(HA_WAIT)
        .set("Authorization", &format!("Bearer {}", h.token));
    let res = match body {
        Some(b) => req.set("Content-Type", "application/json").send_string(&b.to_string()),
        None => req.call(),
    };
    match res {
        Ok(r) => Ok((r.status(), r.into_string()?)),
        Err(ureq::Error::Status(code, r)) => Ok((code, r.into_string().unwrap_or_default())),
        Err(e) => Err(e.into()),
    }
}

/// sun.sun from the database (kept current by push), else from Home Assistant.
fn sun_state(v: &Voice, home: &Home) -> anyhow::Result<Value> {
    let stored = home.devices.iter().flat_map(|d| &d.entities).find(|e| e.id == "sun.sun").and_then(|e| e.state.as_ref());
    if let Some(s) = stored {
        return Ok(json!({ "state": s.value, "attributes": s.attributes }));
    }
    let (status, body) = ha(v, "GET", "/api/states/sun.sun", None)?;
    anyhow::ensure!(status == 200, "Home Assistant said {status}");
    Ok(serde_json::from_str(&body)?)
}

/// The weather entity as Home Assistant has it now, units included. The
/// database knows which one it is, so only that one is fetched. Every state in
/// the house is the fallback, for a weather entity that isn't in the database
/// or was hidden, or when there are several and none is the usual one.
fn weather_state(v: &Voice, home: &Home) -> anyhow::Result<Value> {
    let known: Vec<&str> =
        home.devices.iter().flat_map(|d| &d.entities).filter(|e| e.domain == "weather").map(|e| e.id.as_str()).collect();
    let id = match (v.cfg.weather_entity.as_deref(), known.as_slice()) {
        (Some(id), _) => Some(id),
        (None, [only]) => Some(*only),
        (None, _) => known.iter().find(|id| **id == weather::USUAL_ENTITY).copied(),
    };
    if let Some(id) = id {
        let (status, body) = ha(v, "GET", &format!("/api/states/{id}"), None)?;
        if status == 200 {
            return Ok(serde_json::from_str(&body)?);
        }
        anyhow::ensure!(status == 404, "Home Assistant said {status}");
    }
    let (status, body) = ha(v, "GET", "/api/states", None)?;
    anyhow::ensure!(status == 200, "Home Assistant said {status}");
    weather::pick_entity(&serde_json::from_str(&body)?, v.cfg.weather_entity.as_deref())
        .ok_or_else(|| anyhow::anyhow!("there's no weather entity (add the Met.no integration)"))
}

/// A weather answer from Home Assistant's weather entity and its forecast.
fn weather_answer(v: &Voice, home: &Home, q: weather::Question) -> anyhow::Result<String> {
    let state = weather_state(v, home)?;
    let id = state["entity_id"].as_str().unwrap_or_default().to_string();
    let forecast = |kind: &str| -> Vec<Value> {
        let req = json!({ "entity_id": id, "type": kind });
        match ha(v, "POST", "/api/services/weather/get_forecasts?return_response", Some(&req)) {
            Ok((200, b)) => serde_json::from_str(&b).map(|r: Value| weather::forecast_list(&r, &id)).unwrap_or_default(),
            Ok((s, b)) => {
                tracing::warn!(status = s, kind, "voice: get_forecasts: {}", b.chars().take(200).collect::<String>());
                Vec::new()
            }
            Err(e) => {
                tracing::warn!(kind, "voice: get_forecasts: {e:#}");
                Vec::new()
            }
        }
    };
    let daily = forecast("daily");
    let hourly = if q.needs_hourly() { forecast("hourly") } else { Vec::new() };
    Ok(weather::answer(q, &state, &daily, &hourly, &chrono::Local::now()))
}

/// An answer on its way from Assist.
struct Assist(mpsc::Receiver<Option<(String, logic::AssistReply)>>);

impl Assist {
    /// The wording it understood and its answer, if it comes in time. None too
    /// when there won't be one.
    fn within(&self, wait: Duration) -> Option<(String, logic::AssistReply)> {
        self.0.recv_timeout(wait).ok().flatten()
    }

    /// The same, however long it takes: at most [`HA_WAIT`] to understand the
    /// sentence and as long again to answer it.
    fn wait(&self) -> Option<(String, logic::AssistReply)> {
        self.0.recv().ok().flatten()
    }
}

/// Ask Home Assistant's built-in Assist, on a thread of its own so the model
/// can be asked while it thinks. It gets the first of `wordings` it knows. No
/// answer when it's off, unreachable, or knows none (then the model tries).
fn ask_assist(app: &App, rt: &Handle, wordings: Vec<String>, asks: bool) -> Assist {
    let (tx, rx) = mpsc::channel();
    let cfg = &app.voice.cfg;
    let connector = app.connectors.iter().find(|c| c.assistant().is_some()).cloned();
    if let (Some(h), Some(connector)) = (cfg.ha.clone().filter(|_| cfg.assist), connector) {
        let rt = rt.clone();
        let ask = move || {
            let started = Instant::now();
            let known = connector.assistant().and_then(|a| {
                let known = async { tokio::time::timeout(HA_WAIT, known_wording(a, wordings, asks)).await };
                rt.block_on(known).unwrap_or_else(|_| {
                    tracing::warn!("voice: Assist took too long to say what it would do, so it isn't asked");
                    None
                })
            });
            let answer = known.and_then(|text| assist_answer(&h, &text).map(|a| (text, a)));
            tracing::info!(ms = started.elapsed().as_millis() as u64, answered = answer.is_some(), "voice: Assist");
            let _ = tx.send(answer);
        };
        if let Err(e) = std::thread::Builder::new().name("voice-assist".into()).spawn(ask) {
            tracing::error!("voice: could not ask Assist: {e}");
        }
    }
    Assist(rx)
}

/// The first wording the assistant is sure about. Only that one may be sent to
/// it, because it acts on its guesses. A question must not make it switch
/// anything, however sure it is.
async fn known_wording(assistant: &dyn Assistant, wordings: Vec<String>, asks: bool) -> Option<String> {
    for text in wordings {
        match assistant.understands(&text).await {
            Ok(Understood::Answers) => return Some(text),
            Ok(Understood::Acts) => return (!asks).then_some(text),
            Ok(Understood::No) => {}
            Err(e) => {
                tracing::warn!("voice: can't check what Assist would do, so it isn't asked: {e}");
                return None;
            }
        }
    }
    None
}

fn assist_answer(h: &HaRest, text: &str) -> Option<logic::AssistReply> {
    let body = json!({ "text": text, "language": "en", "agent_id": "conversation.home_assistant" });
    match rest(h, "POST", "/api/conversation/process", Some(&body)) {
        Ok((200, reply)) => logic::parse_assist(&reply),
        Ok((status, reply)) => {
            tracing::warn!(status, "voice: Assist refused: {}", reply.chars().take(200).collect::<String>());
            None
        }
        Err(e) => {
            tracing::warn!("voice: Assist unreachable: {e:#}");
            None
        }
    }
}

// ---------- The LLM ----------

/// Why the model gave no intent. `say()` is the spoken reason, so a failure
/// says what went wrong instead of a catch-all.
#[derive(Debug)]
enum LlmError {
    /// ARB_LLM_URL is off.
    NotConfigured,
    /// Nothing answered at the address.
    Unreachable(String),
    /// It answered too slowly.
    TimedOut,
    /// It answered with an error status.
    Status(u16),
    /// It answered, but not with a line we can read.
    Unreadable(String),
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LlmError::NotConfigured => write!(f, "no LLM configured (ARB_LLM_URL)"),
            LlmError::Unreachable(e) => write!(f, "llm unreachable: {e}"),
            LlmError::TimedOut => write!(f, "llm timed out"),
            LlmError::Status(s) => write!(f, "llm answered {s}"),
            LlmError::Unreadable(e) => write!(f, "unreadable llm reply: {e}"),
        }
    }
}

impl LlmError {
    fn code(&self) -> &'static str {
        match self {
            LlmError::NotConfigured => "llm_not_configured",
            LlmError::Unreachable(_) => "llm_unreachable",
            LlmError::TimedOut => "llm_timeout",
            LlmError::Status(_) => "llm_error",
            LlmError::Unreadable(_) => "llm_unreadable",
        }
    }

    fn say(&self) -> String {
        match self {
            LlmError::Status(s) => lex().say("llm_error", &[("status", &s.to_string())]),
            other => lex().say(other.code(), &[]),
        }
    }

    fn from_ureq(e: ureq::Error) -> Self {
        match e {
            ureq::Error::Status(code, _) => LlmError::Status(code),
            ureq::Error::Transport(t) => match t.kind() {
                ureq::ErrorKind::Io if is_timeout(&t) => LlmError::TimedOut,
                _ => LlmError::Unreachable(t.to_string()),
            },
        }
    }
}

fn is_timeout(t: &ureq::Transport) -> bool {
    use std::error::Error;
    let mut src = t.source();
    while let Some(e) = src {
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            return matches!(io.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock);
        }
        src = e.source();
    }
    t.to_string().contains("timed out")
}

fn ask_llm(v: &Voice, text: &str, entities: &[Entity], facts: &str) -> Result<Intent, LlmError> {
    let Some(url) = &v.cfg.llm_url else { return Err(LlmError::NotConfigured) };
    let body = logic::llm_body(entities, facts, text, 48);
    let reply = ureq::post(&format!("{url}/v1/chat/completions"))
        .timeout(Duration::from_secs(90))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string())
        .map_err(LlmError::from_ureq)?
        .into_string()
        .map_err(|e| LlmError::Unreadable(e.to_string()))?;
    let reply: Value = serde_json::from_str(&reply).map_err(|e| LlmError::Unreadable(e.to_string()))?;
    let content = reply
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| LlmError::Unreadable("no message in the reply".into()))?;
    logic::parse_line(content).ok_or_else(|| LlmError::Unreadable(format!("{content:?}")))
}

/// Note that the LLM has read the prompt for these entities (a real command just did).
fn mark_warm(v: &Voice, entities: &[Entity], facts: &str) {
    if let Ok(mut w) = v.warmed.try_lock() {
        *w = Some(logic::fingerprint(entities, facts));
    }
}

/// Make sure llama-server's cache holds the current prompt by sending a
/// one-token request that reads it. Returns whether it had to warm.
fn ensure_warm(app: &App) -> anyhow::Result<bool> {
    warm(app, false)
}

/// [`ensure_warm`]; with `again`, also when the model should still have the
/// prompt, in case llama-server was restarted since.
fn warm(app: &App, again: bool) -> anyhow::Result<bool> {
    let v = &app.voice;
    let Some(url) = &v.cfg.llm_url else { return Ok(false) };
    let snap = snapshot(&app.lock_db())?;
    let want = logic::fingerprint(&snap.entities, &snap.facts);
    let mut warmed = v.warmed.lock().unwrap_or_else(|p| p.into_inner());
    let had = *warmed == Some(want);
    if had && !again {
        return Ok(false);
    }
    // Unknown until it answers.
    *warmed = None;
    let started = Instant::now();
    // Same system prompt, examples and grammar as a real command; only the
    // last few words differ, and those are read every time anyway.
    ureq::post(&format!("{url}/v1/chat/completions"))
        .timeout(Duration::from_secs(180))
        .set("Content-Type", "application/json")
        .send_string(&logic::llm_body(&snap.entities, &snap.facts, "turn on the lights", 1).to_string())?
        .into_string()?;
    *warmed = Some(want);
    let took = started.elapsed();
    if !had || took > WARM_IS_QUICK {
        tracing::info!(devices = snap.entities.len(), secs = took.as_secs(), "voice: LLM warmed");
    }
    Ok(true)
}

/// Start the warm-up thread, if an LLM is configured and warming is on. It
/// warms the model at the start, after an edit that changes the prompt, and
/// every [`WARM_EVERY`] in case llama-server was restarted.
pub fn spawn_keep_warm(app: Arc<App>) {
    if app.voice.cfg.llm_url.is_none() || !app.voice.cfg.keep_warm {
        return;
    }
    let spawned = std::thread::Builder::new().name("voice-warm".into()).spawn(move || {
        let mut up = None;
        let mut retry = WARM_RETRY;
        let mut again = true;
        loop {
            let wait = match warm(&app, again) {
                Ok(_) => {
                    if up != Some(true) {
                        tracing::info!("voice: LLM is up");
                    }
                    up = Some(true);
                    retry = WARM_RETRY;
                    WARM_EVERY
                }
                Err(e) => {
                    if up != Some(false) {
                        tracing::warn!("voice: LLM doesn't answer: {e:#}");
                    }
                    up = Some(false);
                    let wait = retry;
                    retry = (retry * 2).min(WARM_EVERY);
                    wait
                }
            };
            let edited = app.voice.wait_for_edit(wait);
            if edited {
                std::thread::sleep(EDITS_SETTLE);
                app.voice.wait_for_edit(Duration::ZERO);
            }
            again = !edited;
        }
    });
    if let Err(e) = spawned {
        tracing::error!("voice: could not start the warm-up thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrator_api::{Device, Entity as ApiEntity, Room};

    fn e(id: &str, name: &str) -> ApiEntity {
        ApiEntity {
            id: id.into(),
            source: "ha_main".into(),
            name: name.into(),
            domain: id.split('.').next().unwrap().into(),
            actions: vec![],
            via: vec![],
            controls: Default::default(),
            state: None,
        }
    }

    #[test]
    fn voice_entities_name_the_main_entity_after_the_device() {
        let home = Home {
            houses: vec![],
            floors: vec![],
            rooms: vec![Room { id: 1, name: "Bedroom".into(), house_id: 1, floor_id: None, floor: None, aliases: vec![], lights: vec![] }],
            devices: vec![
                Device {
                    id: 1,
                    name: "Bedroom fan".into(),
                    aliases: vec!["ceiling fan".into()],
                    room_id: Some(1),
                    kind: "fan".into(),
                    hidden: false,
                    entities: vec![e("light.bf", "Bedroom Fan Light"), e("fan.bf", "Bedroom Fan"), e("sensor.bf_power", "Power")],
                },
                Device {
                    id: 2,
                    name: "Sun".into(),
                    aliases: vec![],
                    room_id: None,
                    kind: "sun".into(),
                    hidden: false,
                    entities: vec![e("sun.sun", "Sun")],
                },
            ],
            synced_at: None,
        };
        let (list, sources) = voice_entities(&home);
        let got: Vec<(&str, &str)> = list.iter().map(|e| (e.id.as_str(), e.name.as_str())).collect();
        assert_eq!(got, [("fan.bf", "Bedroom fan"), ("light.bf", "Bedroom Fan Light")]);
        assert_eq!(list[0].room.as_deref(), Some("Bedroom"));
        assert_eq!(list[0].aliases, ["ceiling fan"]);
        assert_eq!(sources["fan.bf"], "ha_main");
        assert!(!sources.contains_key("sun.sun"));
    }
}
