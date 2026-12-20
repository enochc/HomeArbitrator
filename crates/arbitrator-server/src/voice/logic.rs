//! The voice pipeline's pure parts, ported from MeatHandler's voice.rs: the
//! phrase matcher, the guards around the model, the prompt and grammar, and
//! reading replies. Nothing here does I/O; `mod.rs` fetches and calls.

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};

use arbitrator_core::Action;
use serde_json::{json, Value};

use super::house;

/// One controllable entity as voice sees it: Arbitrator's name for it, the
/// aliases people gave it, its room, its device's kind, and the actions its
/// connector says it accepts. Voice never asks which source is behind it.
#[derive(Debug, Clone, PartialEq, Hash)]
pub struct Entity {
    pub id: String,
    pub name: String,
    pub room: Option<String>,
    pub aliases: Vec<String>,
    /// The device's kind (`light`, `fan`, ...): a plug that runs a lamp is a
    /// `switch` entity on a `light` device.
    pub kind: String,
    pub actions: Vec<String>,
}

impl Entity {
    pub fn domain(&self) -> &str {
        self.id.split('.').next().unwrap_or("")
    }

    /// Every word that can identify it: name, aliases, entity id and room.
    fn words(&self) -> String {
        normalize(&format!(
            "{} {} {} {}",
            self.name,
            self.aliases.join(" "),
            self.id.replace(['.', '_'], " "),
            self.room.as_deref().unwrap_or("")
        ))
    }
}

/// Actions that need a number.
const NEEDS_VALUE: [&str; 5] = ["set_brightness", "set_temperature", "set_volume", "set_color", "set_color_temp"];

/// The Arbitrator action for an intent, if the entity's connector lists the
/// action for it and the intent has the number it needs. The connector turns
/// it into whatever its source wants when it runs.
pub fn action_for(i: &Intent, entities: &[Entity]) -> Option<Action> {
    let e = entities.iter().find(|e| e.id == i.entity_id)?;
    if !e.actions.contains(&i.action) {
        return None;
    }
    if NEEDS_VALUE.contains(&i.action.as_str()) && i.value.is_none() {
        return None;
    }
    Some(Action { external_id: i.entity_id.clone(), action: i.action.clone(), value: i.value, saturation: None })
}

/// What the model (or the phrase matcher) decided to do.
#[derive(Debug, Clone, PartialEq)]
pub struct Intent {
    pub action: String,
    pub entity_id: String,
    pub value: Option<f64>,
    pub say: String,
}


/// What Home Assistant's Assist did with a sentence.
#[derive(Debug, PartialEq)]
pub struct AssistReply {
    pub ok: bool,
    pub say: String,
    /// action_done, query_answer or partial_action_done.
    pub kind: String,
}

/// Assist's answer, or None for an error (didn't understand, no such device),
/// which leaves the sentence to the model.
pub fn parse_assist(body: &str) -> Option<AssistReply> {
    let v: Value = serde_json::from_str(body).ok()?;
    let kind = v.pointer("/response/response_type")?.as_str()?;
    if !matches!(kind, "action_done" | "query_answer" | "partial_action_done") {
        return None;
    }
    let say = v.pointer("/response/speech/plain/speech").and_then(Value::as_str).unwrap_or("Done.").trim().to_string();
    Some(AssistReply { ok: kind != "partial_action_done", say, kind: kind.to_string() })
}


/// Short spoken confirmation, built here so the slow model only has to
/// produce the action, not a sentence.
pub fn confirmation(i: &Intent, name: &str) -> String {
    let v = i.value.map(|x| format!("{}", x.round() as i64)).unwrap_or_default();
    match i.action.as_str() {
        "turn_on" => format!("Turning on {name}."),
        "turn_off" => format!("Turning off {name}."),
        "toggle" => format!("Toggling {name}."),
        "trigger" => format!("Running {name}."),
        "set_brightness" => format!("Setting {name} to {v} percent."),
        "set_temperature" => format!("Setting {name} to {v} degrees."),
        "set_volume" => format!("Setting {name} volume to {v}."),
        "open" => format!("Opening {name}."),
        "close" => format!("Closing {name}."),
        "lock" => format!("Locking {name}."),
        "unlock" => format!("Unlocking {name}."),
        _ => "Okay.".into(),
    }
}

/// What came of a command. `can_refresh` means it looked like it was meant
/// for a device that isn't in the list, so reloading the list might help.
#[derive(Debug, PartialEq)]
pub struct Outcome {
    pub ok: bool,
    pub say: String,
    pub can_refresh: bool,
}

pub fn outcome(ok: bool, say: impl Into<String>, can_refresh: bool) -> Outcome {
    Outcome { ok, say: say.into(), can_refresh }
}


/// Everything about an intent that can be decided without calling Home
/// Assistant. `None` means go ahead.
pub fn check(i: &Intent, text: &str, entities: &[Entity]) -> Option<Outcome> {
    if i.action == "answer" {
        let say = if i.say.trim().is_empty() { "I'm not sure." } else { i.say.trim() };
        // A spoken answer to something that wasn't a question usually means
        // the model couldn't find the device being asked for.
        return Some(outcome(true, say, !is_question(text)));
    }
    let Some(name) = entities.iter().find(|e| e.id == i.entity_id).map(|e| e.name.clone()) else {
        return Some(outcome(false, "I couldn't find that device.", true));
    };
    if !plausible(i, text, entities) {
        tracing::warn!(text, entity = %i.entity_id, "voice: model picked a device the words don't mention, not acting");
        return Some(outcome(false, "Sorry, I'm not sure which device you meant.", true));
    }
    if action_for(i, entities).is_none() {
        return Some(outcome(false, format!("I can't do that with {name}."), false));
    }
    None
}


// ---------- Phrase matcher ----------

/// Lower case, punctuation to spaces, one space between words and one at
/// each end, so `contains(" word ")` finds whole words.
pub fn normalize_text(s: &str) -> String {
    normalize(s)
}

fn normalize(s: &str) -> String {
    let cleaned: String = s
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() || c == ' ' { c } else { ' ' })
        .collect();
    format!(" {} ", cleaned.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// "turn off the kitchen lights" style commands, answered without the LLM.
/// Only fires when exactly one verb and one device name are clear; anything
/// fuzzier is left for the model.
pub fn match_phrase(text: &str, entities: &[Entity]) -> Option<Intent> {
    let t = normalize(text);
    if ![" turn ", " switch ", " shut "].iter().any(|v| t.contains(v)) {
        return None;
    }
    let action = match (t.contains(" on "), t.contains(" off ")) {
        (true, false) => "turn_on",
        (false, true) => "turn_off",
        _ => return None,
    };
    // Longest friendly name found in the sentence wins ("kitchen island
    // lights" over "kitchen"). A tie between two different devices is unclear.
    let mut best: Option<(&Entity, usize)> = None;
    let mut tie = false;
    // Automations only when the sentence says so: "turn off the arriving
    // home automation", never "turn off arriving home" by accident.
    let automations = t.contains(" automation") || t.contains(" routine");
    for e in entities
        .iter()
        .filter(|e| matches!(e.domain(), "light" | "switch" | "fan") || (automations && e.domain() == "automation"))
    {
        // The longest of its names said in the sentence: name or an alias.
        let Some(n) = std::iter::once(&e.name)
            .chain(&e.aliases)
            .map(|x| normalize(x))
            .filter(|n| !n.trim().is_empty() && t.contains(n.as_str()))
            .max_by_key(|n| n.len())
        else {
            continue;
        };
        match best {
            Some((_, len)) if n.len() < len => {}
            Some((_, len)) if n.len() == len => tie = true,
            _ => {
                best = Some((e, n.len()));
                tie = false;
            }
        }
    }
    let (e, _) = best.filter(|_| !tie)?;
    Some(Intent { action: action.into(), entity_id: e.id.clone(), value: None, say: String::new() })
}

// ---------- Commands by room ----------
//
// "Turn off the light" names no device, only a kind of device. The room
// decides which: the one the sentence names ("the loft lights") or, failing
// that, the room the speaker's phone is in. Every device of that kind in the
// room gets the command, which is what people mean by "the lights".

/// Words that name a kind of device, and the kind they name.
const KIND_WORDS: [(&str, &str); 6] =
    [("light", "light"), ("lights", "light"), ("lamp", "light"), ("lamps", "light"), ("fan", "fan"), ("fans", "fan")];

/// What a room-level command came to.
#[derive(Debug, PartialEq)]
pub enum RoomCommand {
    /// Not a "turn on/off the <kind>" sentence: leave it to the rest.
    NotOne,
    /// These entities, in this room.
    Act { action: String, room: String, word: String, ids: Vec<String> },
    /// The room is known but has nothing of that kind.
    NoneThere { room: String, word: String },
    /// No room in the sentence and none from the phone, with several to pick from.
    NoRoom { word: String },
}

/// A room of the home: its name and aliases.
pub struct RoomName<'a> {
    pub name: &'a str,
    pub aliases: &'a [String],
}

impl RoomName<'_> {
    fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.name).chain(self.aliases.iter().map(String::as_str))
    }
}

/// Whether an entity is a device of this kind: its own kind, or a switch on a
/// device of that kind (a plug-in lamp). Of a fan with a light, "the light"
/// is the light entity and "the fan" the fan entity.
fn is_kind(e: &Entity, kind: &str) -> bool {
    e.domain() == kind || (e.domain() == "switch" && e.kind == kind)
}

/// "Turn off the light(s)" and "turn on the loft fan" when no device's own
/// name matched. `speaker_room` is the room the phone says it's in.
pub fn room_command(text: &str, speaker_room: Option<&str>, rooms: &[RoomName], entities: &[Entity]) -> RoomCommand {
    let t = normalize(text);
    if ![" turn ", " switch ", " shut "].iter().any(|v| t.contains(v)) {
        return RoomCommand::NotOne;
    }
    let action = match (t.contains(" on "), t.contains(" off ")) {
        (true, false) => "turn_on",
        (false, true) => "turn_off",
        _ => return RoomCommand::NotOne,
    };
    let Some((word, kind)) = KIND_WORDS.iter().find(|(w, _)| t.contains(&format!(" {w} "))) else {
        return RoomCommand::NotOne;
    };
    let word = word.trim_end_matches('s').to_string();
    // The longest room name said wins ("family room" over "family").
    let said = rooms
        .iter()
        .filter_map(|r| {
            r.names()
                .map(normalize)
                .filter(|n| !n.trim().is_empty() && t.contains(n.as_str()))
                .map(|n| n.len())
                .max()
                .map(|len| (r, len))
        })
        .max_by_key(|(_, len)| *len)
        .map(|(r, _)| r);
    // The phone's room may be a scanner's name for it: match names and aliases.
    let speaker = speaker_room.and_then(|s| {
        let s = normalize(s);
        rooms.iter().find(|r| r.names().any(|n| normalize(n) == s))
    });
    let of_kind: Vec<&Entity> =
        entities.iter().filter(|e| is_kind(e, kind) && e.actions.iter().any(|a| a == action)).collect();
    if said.is_none() && ROOMS.iter().any(|r| t.contains(&format!(" {r} ")) || t.contains(&format!(" {r}s "))) {
        // Names a place that isn't one of the home's rooms ("the garage
        // light" with no Garage): not the speaker's room, and not ours to guess.
        return RoomCommand::NotOne;
    }
    let Some(room) = said.or(speaker) else {
        return match of_kind.as_slice() {
            [only] => RoomCommand::Act {
                action: action.into(),
                room: only.room.clone().unwrap_or_default(),
                word,
                ids: vec![only.id.clone()],
            },
            _ => RoomCommand::NoRoom { word },
        };
    };
    let ids: Vec<String> = of_kind
        .iter()
        .filter(|e| e.room.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(room.name)))
        .map(|e| e.id.clone())
        .collect();
    if ids.is_empty() {
        return RoomCommand::NoneThere { room: room.name.to_string(), word };
    }
    RoomCommand::Act { action: action.into(), room: room.name.to_string(), word, ids }
}

/// "What room am I in", "where am I", "which floor am I on": answered from
/// the room the phone sent, never the model's guess.
pub fn asks_own_room(text: &str) -> bool {
    let t = normalize(text);
    [" what room am i ", " which room am i ", " where am i ", " what floor am i ", " which floor am i "]
        .iter()
        .any(|p| t.contains(p))
}

/// The answer to [asks_own_room], with the floor when the room has one.
pub fn own_room_answer(speaker_room: Option<&str>, rooms: &[(String, Vec<String>, Option<String>)]) -> String {
    let Some(said) = speaker_room else {
        return "I don't know which room you're in. Your phone hasn't reported a room.".into();
    };
    let s = normalize(said);
    let found = rooms.iter().find(|(name, aliases, _)| {
        std::iter::once(name).chain(aliases).any(|n| normalize(n) == s)
    });
    match found {
        Some((name, _, Some(floor))) => format!("You're in the {name}, on the {floor}."),
        Some((name, _, None)) => format!("You're in the {name}."),
        None => format!("Your phone says you're in the {}.", said.trim()),
    }
}

/// What to say after acting on a room. `done` are the names that worked.
pub fn room_confirmation(action: &str, room: &str, word: &str, done: &[String]) -> String {
    let verb = if action == "turn_on" { "on" } else { "off" };
    match done {
        [one] => format!("Turning {verb} {one}."),
        many => format!("Turning {verb} {} {word}s in the {room}.", many.len()),
    }
}

// ---------- Guards ----------
//
// A wrong guess on a light is a nuisance; on a thermostat or a lock it is a
// real problem. On Nov 30, 2026 an older build sent "what's the capital of
// France" to the living room thermostat. So two checks sit around the model.

/// Sentences that open like a question only ever get a spoken answer.
/// "Can you" / "could you" / "will you" open requests, not questions.
pub fn is_question(text: &str) -> bool {
    let t = normalize(text);
    let mut words = t.split_whitespace();
    let first = words.next().unwrap_or("");
    let second = words.next().unwrap_or("");
    const ASK: [&str; 16] = ["what", "whats", "who", "whos", "when", "where", "why", "how", "hows", "is", "are",
        "does", "do", "did", "which", "whose"];
    if matches!(first, "can" | "could" | "will" | "would") && second == "you" {
        return false;
    }
    ASK.contains(&first)
}

/// Add the phone's room to a command that doesn't name one: "turn on the
/// light" in the office becomes "turn on the light in the office", and the
/// room guard then keeps the model to devices there. Only when some device's
/// name or entity id has the room in it; otherwise the room is ignored rather
/// than blocking every command. Returns the text to use and the room used.
pub fn with_room(text: &str, room: Option<&str>, entities: &[Entity]) -> (String, Option<String>) {
    let Some(room) = room else { return (text.to_string(), None) };
    let t = normalize(text);
    if ROOMS.iter().any(|r| t.contains(&format!(" {r} ")) || t.contains(&format!(" {r}s "))) {
        return (text.to_string(), None); // the sentence already says where
    }
    // "Living Room" -> ["living"]; "room" itself says nothing.
    let room_words: Vec<String> = normalize(room)
        .split_whitespace()
        .filter(|w| *w != "room" && w.len() >= 3)
        .map(str::to_string)
        .collect();
    if room_words.is_empty() {
        return (text.to_string(), None);
    }
    let in_room = |e: &Entity| {
        let device = e.words();
        let words: Vec<&str> = device.split_whitespace().collect();
        room_words.iter().all(|r| words.iter().any(|w| close_enough(r, w)))
    };
    if !entities.iter().any(in_room) {
        return (text.to_string(), None);
    }
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']);
    (format!("{trimmed} in the {}", room.trim().to_lowercase()), Some(room.trim().to_string()))
}

/// "How warm is the loft" is about the thermostat, not the weather. Outdoor
/// places ("will it rain on the patio") still count as weather.
pub fn names_indoor_room(text: &str) -> bool {
    const OUTDOORS: [&str; 11] =
        ["outside", "outdoor", "yard", "backyard", "frontyard", "garden", "patio", "deck", "driveway", "porch", "pool"];
    let t = normalize(text);
    ROOMS.iter().filter(|r| !OUTDOORS.contains(r)).any(|r| t.contains(&format!(" {r} ")) || t.contains(&format!(" {r}s ")))
}

/// Rooms and places people name when they mean a device there.
const ROOMS: [&str; 40] = [
    "kitchen", "bedroom", "bathroom", "office", "garage", "porch", "patio", "deck", "yard", "backyard",
    "frontyard", "garden", "driveway", "living", "dining", "family", "basement", "attic", "loft", "hallway",
    "hall", "den", "study", "nursery", "guest", "master", "laundry", "pantry", "closet", "foyer",
    "entry", "entryway", "mudroom", "theater", "media", "pool", "upstairs", "downstairs", "outdoor", "outside",
];

/// If the sentence names a room, the device has to be in it. A small model
/// asked for a device that isn't in its list picks the nearest one instead of
/// saying so: on Nov 30, 2026 "turn on the garage lights", with no garage
/// lights in the list, set the kitchen lights to 100%.
///
/// Device names come from people typing in Composer, so a near miss counts:
/// "porch" matches "Pourch" (one letter off), and longer words may be two off.
pub fn room_matches(text: &str, e: &Entity) -> bool {
    let t = normalize(text);
    let device = e.words();
    let words: Vec<&str> = device.split_whitespace().collect();
    ROOMS
        .iter()
        .filter(|r| t.contains(&format!(" {r} ")) || t.contains(&format!(" {r}s ")))
        .all(|r| words.iter().any(|w| close_enough(r, w)))
}

/// Same word, allowing a typo: one edit for words of 4+ letters, two for 7+.
/// A plural or other ending on the device's word is fine ("bedrooms").
fn close_enough(want: &str, word: &str) -> bool {
    if word.starts_with(want) {
        return true;
    }
    let allowed = match want.len() {
        0..=3 => 0,
        4..=6 => 1,
        _ => 2,
    };
    // Compare against the word cut to about the same length, so endings
    // like "s" or "lights" in "porchlights" don't count against it.
    let cut: String = word.chars().take(want.chars().count() + allowed).collect();
    edit_distance(want, word) <= allowed || edit_distance(want, &cut) <= allowed
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(ca != *cb)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Whether to act on the model's pick. The device has to be in any room the
/// sentence names; for thermostats, locks and covers the sentence also has to
/// say something that points at that kind of device, or a word from its name.
pub fn plausible(i: &Intent, text: &str, entities: &[Entity]) -> bool {
    let Some(e) = entities.iter().find(|e| e.id == i.entity_id) else { return false };
    if !room_matches(text, e) {
        return false;
    }
    let hints: &[&str] = match e.domain() {
        "climate" => &["temp", "warm", "cool", "cold", "hot", "heat", "degree", "thermostat", "air", "chilly", "freezing"],
        "lock" => &["lock", "door", "deadbolt"],
        "cover" => &["open", "close", "shut", "garage", "shade", "blind", "curtain", "door"],
        // Only when asked for by that word: "I'm home" must not run "Arriving home".
        "automation" => {
            let t = normalize(text);
            return t.contains(" automation") || t.contains(" routine");
        }
        _ => return true,
    };
    let t = normalize(text);
    if hints.iter().any(|h| t.contains(h)) {
        return true;
    }
    normalize(&format!("{} {}", e.name, e.aliases.join(" ")))
        .split_whitespace()
        .filter(|w| w.len() >= 4)
        .any(|w| t.contains(&format!(" {w}")))
}

// ---------- LLM ----------
//
// The model answers with one short line, held to a grammar built from the
// device list:
//
//   light.kitchen set_brightness 30
//   lock.front_door lock
//   say: Paris is the capital of France.
//
// The EVK generates only a few tokens a second, so every token counts: this
// is about a third of the equivalent JSON. The grammar also only offers each
// device the actions that make sense for it, so the model cannot set the
// volume of a light or open a thermostat.

/// Actions per domain. A trailing space means the action takes a number.
fn actions_for(domain: &str) -> &'static [&'static str] {
    match domain {
        "light" => &["turn_on", "turn_off", "toggle", "set_brightness "],
        "switch" | "fan" => &["turn_on", "turn_off", "toggle"],
        "cover" => &["open", "close"],
        "lock" => &["lock", "unlock"],
        "climate" => &["set_temperature ", "turn_on", "turn_off"],
        "media_player" => &["turn_on", "turn_off", "set_volume "],
        "scene" | "script" => &["turn_on"],
        "automation" => &["turn_on", "turn_off", "trigger"],
        _ => &[],
    }
}

fn gbnf_lit(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn grammar(entities: &[Entity], answer_only: bool) -> String {
    if answer_only {
        return "root ::= ans\nans ::= \"say: \" [^\\n]{1,160}\n".into();
    }
    let mut domains: Vec<&str> = entities.iter().map(|e| e.domain()).filter(|d| !actions_for(d).is_empty()).collect();
    domains.dedup();
    let mut g = String::from("root ::= ");
    let mut alts: Vec<String> = domains.iter().map(|d| format!("dev-{}", d.replace('_', "-"))).collect();
    alts.push("ans".into());
    g.push_str(&alts.join(" | "));
    g.push_str("\nans ::= \"say: \" [^\\n]{1,160}\nnum ::= [0-9]{1,3}\n");
    for d in domains {
        let ents: Vec<String> = entities.iter().filter(|e| e.domain() == d).map(|e| gbnf_lit(&e.id)).collect();
        let acts: Vec<String> = actions_for(d)
            .iter()
            .map(|a| if a.ends_with(' ') { format!("{} num", gbnf_lit(a)) } else { gbnf_lit(a) })
            .collect();
        g.push_str(&format!("dev-{} ::= ({}) \" \" ({})\n", d.replace('_', "-"), ents.join(" | "), acts.join(" | ")));
    }
    g
}

/// Turn the model's line back into an intent.
pub fn parse_line(line: &str) -> Option<Intent> {
    let line = line.trim();
    if let Some(say) = line.strip_prefix("say:") {
        return Some(Intent { action: "answer".into(), entity_id: String::new(), value: None, say: say.trim().into() });
    }
    let mut parts = line.split_whitespace();
    let entity_id = parts.next()?.to_string();
    let action = parts.next()?.to_string();
    let value = parts.next().and_then(|v| v.parse().ok());
    Some(Intent { action, entity_id, value, say: String::new() })
}

pub fn system_prompt(entities: &[Entity], facts: &str) -> String {
    let mut p = String::from(
        "You control a smart home. Reply with exactly one line.\n\
         For a device command: <entity_id> <action> [number]\n\
         For anything else (a question, a greeting, small talk, or no matching device): say: <one short sentence>\n\
         Numbers: brightness and volume 0-100, temperature in degrees F.\n\
         The earlier example turns use made-up devices; only use the devices listed here.\n",
    );
    // Facts sit here, in the part llama-server caches: free per command.
    let facts: Vec<&str> = house::fact_lines(facts).collect();
    if !facts.is_empty() {
        p.push_str("House facts (use them to answer questions):\n");
        for f in facts {
            p.push_str("- ");
            p.push_str(f);
            p.push('\n');
        }
    }
    p.push_str("Devices:\n");
    if entities.is_empty() {
        p.push_str("(none available)\n");
    }
    for e in entities {
        p.push_str(&format!("{} = {}", e.id, e.name));
        if !e.aliases.is_empty() {
            p.push_str(&format!(" (also: {})", e.aliases.join(", ")));
        }
        p.push('\n');
    }
    p
}

/// Worked examples, sent as earlier chat turns. A 1.5B model follows these far
/// better than examples written into the system prompt: on the EVK it stopped
/// sending questions to the thermostat. They sit before the user's words, so
/// llama-server's prompt cache covers them too.
const EXAMPLES: [(&str, &str); 8] = [
    ("turn off the bedroom lamp", "light.bedroom_lamp turn_off"),
    ("what's the weather like", "say: Sorry, I can't check the weather yet."),
    ("dim the hallway to 40", "light.hallway set_brightness 40"),
    ("tell me a joke", "say: Why did the light bulb fail school? It wasn't very bright."),
    ("open the shed", "cover.shed_door open"),
    ("good morning", "say: Good morning!"),
    ("make it 70 upstairs", "climate.upstairs set_temperature 70"),
    ("how are you", "say: Doing great, thanks for asking."),
];

pub fn messages(entities: &[Entity], facts: &str, text: &str) -> Vec<Value> {
    let mut m = vec![json!({ "role": "system", "content": system_prompt(entities, facts) })];
    for (user, reply) in EXAMPLES {
        m.push(json!({ "role": "user", "content": user }));
        m.push(json!({ "role": "assistant", "content": reply }));
    }
    // The time goes last, after everything llama-server caches, and only
    // when the sentence is about time: it changes every minute.
    let last = if house::needs_clock(text) {
        format!("(It is now {}.) {text}", house::now_phrase(house::now()))
    } else {
        text.to_string()
    };
    m.push(json!({ "role": "user", "content": last }));
    m
}

pub fn llm_body(entities: &[Entity], facts: &str, text: &str, max_tokens: u32) -> Value {
    json!({
        "messages": messages(entities, facts, text),
        "temperature": 0,
        "max_tokens": max_tokens,
        "cache_prompt": true,
        "grammar": grammar(entities, is_question(text)),
    })
}

/// Identifies the prompt the LLM has to read: same devices and facts, same prompt.
pub fn fingerprint(entities: &[Entity], facts: &str) -> u64 {
    let mut h = DefaultHasher::new();
    system_prompt(entities, facts).hash(&mut h);
    grammar(entities, false).hash(&mut h);
    h.finish()
}


#[cfg(test)]
mod tests {
    use super::*;

    fn ent(id: &str, name: &str) -> Entity {
        let domain = id.split('.').next().unwrap();
        let actions = arbitrator_connectors::home_assistant::actions_for(domain).iter().map(|a| a.to_string()).collect();
        Entity { id: id.into(), name: name.into(), room: None, aliases: vec![], kind: domain.into(), actions }
    }

    fn in_room(id: &str, name: &str, room: &str) -> Entity {
        Entity { room: Some(room.into()), ..ent(id, name) }
    }

    // Sorted by entity id, as the voice list is.
    fn house() -> Vec<Entity> {
        vec![
            ent("climate.upstairs", "Upstairs Thermostat"),
            ent("light.kitchen", "Kitchen Lights"),
            ent("light.kitchen_island", "Kitchen Island Lights"),
            ent("lock.front_door", "Front Door"),
            ent("switch.porch", "Porch Light"),
        ]
    }

    #[test]
    fn aliases_and_rooms_count() {
        let mut h = house();
        h.push(Entity {
            aliases: vec!["reading lamp".into()],
            ..in_room("light.philips_hue_light_os_3_3_0_hue_lamp", "hue lamp", "Office")
        });
        let i = match_phrase("turn on the reading lamp", &h).unwrap();
        assert_eq!(i.entity_id, "light.philips_hue_light_os_3_3_0_hue_lamp");
        // The room comes from Arbitrator now, not only from the device's name.
        let it = Intent { action: "turn_on".into(), entity_id: i.entity_id.clone(), value: None, say: String::new() };
        assert!(plausible(&it, "turn on the lamp in the office", &h));
        assert!(!plausible(&it, "turn on the lamp in the kitchen", &h));
        assert_eq!(with_room("turn on the lamp", Some("Office"), &h).0, "turn on the lamp in the office");
        assert!(system_prompt(&h, "").contains("= hue lamp (also: reading lamp)\n"));
    }

    #[test]
    fn matcher_handles_plain_commands() {
        let h = house();
        let i = match_phrase("Turn off the kitchen lights.", &h).unwrap();
        assert_eq!((i.action.as_str(), i.entity_id.as_str()), ("turn_off", "light.kitchen"));
        let i = match_phrase("turn the kitchen island lights on", &h).unwrap();
        assert_eq!((i.action.as_str(), i.entity_id.as_str()), ("turn_on", "light.kitchen_island"));
        let i = match_phrase("switch on porch light", &h).unwrap();
        assert_eq!(i.entity_id, "switch.porch");
        // Not for the matcher: no clear verb, or a device it shouldn't guess at.
        assert!(match_phrase("it's dark in the kitchen", &h).is_none());
        assert!(match_phrase("turn on the front door", &h).is_none());
        assert!(match_phrase("turn on and off the porch light", &h).is_none());
    }

    #[test]
    fn intents_become_actions() {
        let it = |a: &str, e: &str, v: Option<f64>| Intent { action: a.into(), entity_id: e.into(), value: v, say: String::new() };
        let h = house();
        let a = action_for(&it("set_brightness", "light.kitchen", Some(140.0)), &h).unwrap();
        assert_eq!((a.action.as_str(), a.value), ("set_brightness", Some(140.0)));
        assert!(action_for(&it("unlock", "lock.front_door", None), &h).is_some());
        assert!(action_for(&it("set_temperature", "climate.upstairs", Some(70.0)), &h).is_some());
        // Wrong pairings and missing numbers do nothing.
        assert!(action_for(&it("set_brightness", "lock.front_door", Some(50.0)), &h).is_none());
        assert!(action_for(&it("set_brightness", "light.kitchen", None), &h).is_none());
        // Only what the connector listed for the entity: a cover without stop.
        let mut door = ent("cover.garage", "Garage Door");
        door.actions = vec!["open".into(), "close".into()];
        assert!(action_for(&it("stop", "cover.garage", None), &[door]).is_none());
    }

    fn family() -> (Vec<Entity>, Vec<(String, Vec<String>)>) {
        let h = vec![
            in_room("light.family_room", "Family Room Light", "Family Room"),
            in_room("light.lamp", "Couch Lamp", "Family Room"),
            Entity { kind: "light".into(), ..in_room("switch.plug", "Corner Plug", "Family Room") },
            in_room("switch.speaker", "Speaker Power", "Family Room"),
            in_room("fan.loft", "Loft Fan", "Loft"),
            in_room("light.loft_fan", "Loft Fan Light", "Loft"),
            in_room("light.office", "Office", "Office"),
        ];
        let rooms = vec![
            ("Family Room".to_string(), vec!["Living Room".to_string()]),
            ("Loft".to_string(), vec![]),
            ("Office".to_string(), vec![]),
        ];
        (h, rooms)
    }

    #[test]
    fn lights_without_a_name_follow_the_room() {
        let (h, r) = family();
        let rooms: Vec<RoomName> = r.iter().map(|(n, a)| RoomName { name: n, aliases: a }).collect();
        let ids = |c: RoomCommand| match c {
            RoomCommand::Act { ids, room, .. } => (room, ids),
            other => panic!("{other:?}"),
        };
        // The speaker's room fills in: every light there, plug-in lamps too, not the speaker plug.
        let (room, got) = ids(room_command("Turn off the light", Some("Family Room"), &rooms, &h));
        assert_eq!(room, "Family Room");
        assert_eq!(got, ["light.family_room", "light.lamp", "switch.plug"]);
        // A scanner's name for the room (an alias) works too.
        assert_eq!(ids(room_command("turn on the lights", Some("living room"), &rooms, &h)).0, "Family Room");
        // The sentence's room wins over the phone's.
        let (room, got) = ids(room_command("turn on the loft light", Some("Office"), &rooms, &h));
        assert_eq!((room.as_str(), got.as_slice()), ("Loft", &["light.loft_fan".to_string()][..]));
        // "The fan" is the fan, not the fan's light.
        assert_eq!(ids(room_command("turn off the fan", Some("Loft"), &rooms, &h)).1, ["fan.loft"]);
        // Nothing of that kind there.
        assert_eq!(
            room_command("turn on the fan", Some("Office"), &rooms, &h),
            RoomCommand::NoneThere { room: "Office".into(), word: "fan".into() }
        );
        // No room at all, several lights.
        assert_eq!(room_command("turn off the light", None, &rooms, &h), RoomCommand::NoRoom { word: "light".into() });
        // A place that isn't one of the rooms is never the speaker's room.
        assert_eq!(room_command("turn off the garage light", Some("Office"), &rooms, &h), RoomCommand::NotOne);
        // Not a plain on/off of a kind of device.
        assert_eq!(room_command("dim the light", Some("Office"), &rooms, &h), RoomCommand::NotOne);
        assert_eq!(room_command("turn on the tv", Some("Office"), &rooms, &h), RoomCommand::NotOne);
        // One light in the whole house needs no room.
        let one = vec![in_room("light.office", "Office", "Office")];
        assert_eq!(ids(room_command("turn on the light", None, &rooms, &one)).1, ["light.office"]);
        assert_eq!(room_confirmation("turn_off", "Family Room", "light", &["A".into(), "B".into()]),
                   "Turning off 2 lights in the Family Room.");
        assert_eq!(room_confirmation("turn_on", "Loft", "light", &["Loft Fan Light".into()]), "Turning on Loft Fan Light.");
    }

    #[test]
    fn where_am_i_comes_from_the_phone() {
        assert!(asks_own_room("What room am I in?"));
        assert!(asks_own_room("where am I"));
        assert!(asks_own_room("which floor am I on"));
        assert!(!asks_own_room("where is the remote"));
        let rooms = vec![
            ("Family Room".to_string(), vec!["Living Room".to_string()], Some("Main Floor".to_string())),
            ("Loft".to_string(), vec![], None),
        ];
        assert_eq!(own_room_answer(Some("living room"), &rooms), "You're in the Family Room, on the Main Floor.");
        assert_eq!(own_room_answer(Some("Loft"), &rooms), "You're in the Loft.");
        assert_eq!(own_room_answer(Some("Garage"), &rooms), "Your phone says you're in the Garage.");
        assert!(own_room_answer(None, &rooms).starts_with("I don't know which room"));
    }

    #[test]
    fn grammar_offers_each_device_only_its_actions() {
        let g = grammar(&house(), false);
        assert!(g.contains(r#"dev-light ::= ("light.kitchen" | "light.kitchen_island") " " ("turn_on" | "turn_off" | "toggle" | "set_brightness " num)"#), "{g}");
        assert!(g.contains(r#"dev-lock ::= ("lock.front_door") " " ("lock" | "unlock")"#), "{g}");
        assert!(g.starts_with("root ::= dev-climate | dev-light | dev-lock | dev-switch | ans\n"), "{g}");
        assert!(system_prompt(&house(), "").contains("lock.front_door = Front Door"));
        let m = messages(&house(), "", "hi");
        assert_eq!(m.len(), 2 + 2 * EXAMPLES.len());
        assert_eq!(m.last().unwrap()["content"], "hi");
    }

    #[test]
    fn questions_only_get_answers() {
        assert!(is_question("What's the capital of France?"));
        assert!(is_question("is the porch light on"));
        assert!(!is_question("can you turn on the porch light"));
        assert!(!is_question("turn off the kitchen lights"));
        assert!(!is_question("it's too dark in here"));
        assert_eq!(grammar(&house(), true), "root ::= ans\nans ::= \"say: \" [^\\n]{1,160}\n");
    }

    #[test]
    fn thermostat_and_lock_need_a_matching_word() {
        let h = house();
        let it = |a: &str, e: &str| Intent { action: a.into(), entity_id: e.into(), value: Some(72.0), say: String::new() };
        // The Nov 30 mistake: a question routed to the thermostat.
        assert!(!plausible(&it("set_temperature", "climate.upstairs"), "what's the capital of France", &h));
        assert!(plausible(&it("set_temperature", "climate.upstairs"), "make it warmer", &h));
        assert!(plausible(&it("set_temperature", "climate.upstairs"), "set upstairs to 70", &h));
        assert!(!plausible(&it("unlock", "lock.front_door"), "I'm home", &h));
        assert!(plausible(&it("unlock", "lock.front_door"), "unlock the front door", &h));
        // Lights are not second-guessed.
        assert!(plausible(&it("turn_on", "light.kitchen"), "it's dark", &h));
    }

    #[test]
    fn a_named_room_has_to_match_the_device() {
        let h = house();
        let kitchen = h.iter().find(|e| e.id == "light.kitchen").unwrap();
        let porch = h.iter().find(|e| e.id == "switch.porch").unwrap();
        // The Nov 30 mistake: garage lights asked for, kitchen lights picked.
        assert!(!room_matches("turn on the garage lights", kitchen));
        assert!(room_matches("turn on the kitchen lights", kitchen));
        assert!(room_matches("it's too dark in here", kitchen));
        assert!(room_matches("porch light off", porch));
        assert!(!room_matches("turn off the kitchen and porch lights", porch));
        // A typo in the device's name still matches (the real porch light is "Pourch Lights").
        let pourch = ent("light.outdoor_plug_in_outlet_switch_pourch_lights", "Outdoor Plug-In Outlet Switch Pourch Lights");
        assert!(room_matches("turn on the porch lights", &pourch));
        assert!(room_matches("bedroom lamp on", &ent("light.x", "Master Bedrom Lamp")));
        // But a different room is still a different room.
        assert!(!room_matches("turn on the garage lights", &pourch));
        assert!(!room_matches("den lights on", &ent("light.x", "Kitchen Lights")));
        // Rooms that are spelled alike stay apart.
        let named = |n: &str| ent("light.x", n);
        assert!(!room_matches("bedroom light", &named("Bathroom Light")));
        assert!(!room_matches("garage light", &named("Garden Light")));
        assert!(!room_matches("living room lamp", &named("Dining Room Lamp")));
        // Room in the entity id counts too (light.office_color_lamp is "Color lamp").
        let lamp = ent("light.office_color_lamp", "Color lamp");
        assert!(room_matches("dim the office lamp", &lamp));
        let it = Intent { action: "turn_on".into(), entity_id: "light.kitchen".into(), value: None, say: String::new() };
        let o = check(&it, "turn on the garage lights", &h).unwrap();
        assert!(!o.ok && o.can_refresh);
    }

    #[test]
    fn the_phones_room_fills_in_when_the_sentence_names_none() {
        let mut h = house();
        h.push(ent("light.office_color_lamp", "Color lamp"));
        let (t, r) = with_room("Turn on the light.", Some("Kitchen"), &h);
        assert_eq!((t.as_str(), r.as_deref()), ("Turn on the light in the kitchen", Some("Kitchen")));
        // Room found through the entity id.
        assert_eq!(with_room("dim the lamp", Some("Office"), &h).1.as_deref(), Some("Office"));
        // The sentence's own room wins.
        assert_eq!(with_room("turn on the porch light", Some("Kitchen"), &h).0, "turn on the porch light");
        // A room with no devices, or none at all, changes nothing.
        assert_eq!(with_room("turn on the light", Some("Garage"), &h), ("turn on the light".into(), None));
        assert_eq!(with_room("turn on the light", None, &h), ("turn on the light".into(), None));
        // With the room added, the guard keeps the model to that room.
        let (t, _) = with_room("turn on the light", Some("Kitchen"), &h);
        let porch = Intent { action: "turn_on".into(), entity_id: "switch.porch".into(), value: None, say: String::new() };
        assert!(check(&porch, &t, &h).is_some_and(|o| !o.ok));
    }

    #[test]
    fn refresh_is_offered_when_the_device_seems_missing() {
        let h = house();
        let it = |a: &str, e: &str| Intent { action: a.into(), entity_id: e.into(), value: None, say: "Sorry.".into() };
        // The model answered a command instead of acting: maybe a new device.
        assert!(check(&it("answer", ""), "turn on the garage lights", &h).unwrap().can_refresh);
        // A plain question answered is just an answer.
        assert!(!check(&it("answer", ""), "what's the capital of France", &h).unwrap().can_refresh);
        // Unknown device, or a guard that stopped a guess.
        assert!(check(&it("turn_on", "light.garage"), "turn on the garage", &h).unwrap().can_refresh);
        assert!(check(&it("unlock", "lock.front_door"), "I'm home", &h).unwrap().can_refresh);
        // Known device, impossible action: reloading won't help.
        let o = check(&it("set_brightness", "lock.front_door"), "dim the front door lock", &h).unwrap();
        assert!(!o.can_refresh && !o.ok);
        // A good command goes ahead.
        assert!(check(&it("turn_on", "light.kitchen"), "kitchen lights on", &h).is_none());
    }

    #[test]
    fn device_list_changes_change_the_fingerprint() {
        let old = house();
        let mut new = house();
        new.retain(|e| e.id != "switch.porch");
        new.push(ent("light.garage", "Garage Lights"));
        assert_eq!(fingerprint(&old, ""), fingerprint(&house(), ""));
        assert_ne!(fingerprint(&old, ""), fingerprint(&new, ""));
        // A new house fact changes it too, so the model re-reads.
        assert_ne!(fingerprint(&old, ""), fingerprint(&old, "- Trash day is Tuesday."));
    }

    #[test]
    fn facts_are_cached_and_the_clock_is_not() {
        let facts = "# notes\n- Trash day is Tuesday.\nGuest wifi is HomeGuest";
        let p = system_prompt(&house(), facts);
        assert!(p.contains("House facts (use them to answer questions):\n- Trash day is Tuesday.\n- Guest wifi is HomeGuest\nDevices:"));
        assert!(!system_prompt(&house(), "").contains("House facts"));
        // The time is only in the last message, and only when it matters.
        let m = messages(&house(), facts, "how many days until Christmas");
        assert!(m.last().unwrap()["content"].as_str().unwrap().starts_with("(It is now "));
        assert!(!m[0]["content"].as_str().unwrap().contains("It is now"));
        let m = messages(&house(), facts, "turn on the kitchen lights");
        assert_eq!(m.last().unwrap()["content"], "turn on the kitchen lights");
    }

    #[test]
    fn automations_only_when_the_word_is_said() {
        let mut h = house();
        h.push(ent("automation.arriving_home", "Arriving home"));
        let i = match_phrase("turn off the arriving home automation", &h).unwrap();
        assert_eq!((i.action.as_str(), i.entity_id.as_str()), ("turn_off", "automation.arriving_home"));
        assert!(match_phrase("turn off arriving home", &h).is_none());
        let run = Intent { action: "trigger".into(), entity_id: "automation.arriving_home".into(), value: None, say: String::new() };
        assert!(plausible(&run, "run the arriving home routine", &h));
        assert!(!plausible(&run, "I'm home", &h));
        assert!(action_for(&run, &h).is_some());
        assert!(grammar(&h, false).contains("\"trigger\""));
    }

    #[test]
    fn assist_answers_are_used_and_errors_fall_through() {
        let done = r#"{"response":{"speech":{"plain":{"speech":"Turned on the light","extra_data":null}},"card":{},
            "language":"en","response_type":"action_done","data":{"success":[],"failed":[]}},"conversation_id":"x"}"#;
        assert_eq!(
            parse_assist(done),
            Some(AssistReply { ok: true, say: "Turned on the light".into(), kind: "action_done".into() })
        );
        let query = r#"{"response":{"speech":{"plain":{"speech":"Porch light is on"}},"response_type":"query_answer","data":{}}}"#;
        assert_eq!(parse_assist(query).unwrap().say, "Porch light is on");
        let err = r#"{"response":{"speech":{"plain":{"speech":"Sorry, I couldn't understand that"}},"response_type":"error",
            "data":{"code":"no_intent_match"}}}"#;
        assert_eq!(parse_assist(err), None);
        assert_eq!(parse_assist("not json"), None);
    }

    #[test]
    fn model_lines_parse() {
        assert_eq!(
            parse_line("light.kitchen set_brightness 30\n").unwrap(),
            Intent { action: "set_brightness".into(), entity_id: "light.kitchen".into(), value: Some(30.0), say: String::new() }
        );
        assert_eq!(parse_line("lock.front_door lock").unwrap().value, None);
        let a = parse_line("say: Paris is the capital of France.").unwrap();
        assert_eq!((a.action.as_str(), a.say.as_str()), ("answer", "Paris is the capital of France."));
        assert!(parse_line("").is_none());
    }
}
