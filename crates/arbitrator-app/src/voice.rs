//! Push-to-talk, the parts every platform shares: what Arbitrator's
//! `POST /v1/voice` answers, the conversation shown under the talk button,
//! which room a command is for, and tidying what speech-to-text heard.
//!
//! How words get in (Whisper on desktop, Android's recognizer on the phone)
//! and how replies are read aloud live in speech/ and the Kotlin shell.

use arbitrator_api::{PersonPresence, Presence};
use serde::Deserialize;

/// What `POST /v1/voice` answers. Fields the app doesn't show are skipped.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct VoiceReply {
    #[serde(default)]
    pub heard: String,
    #[serde(default)]
    pub say: String,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub entity_id: String,
    #[serde(default)]
    pub ms: u64,
    /// The command seemed to be for a device the server doesn't know yet.
    #[serde(default)]
    pub can_refresh: bool,
    /// The room the server applied, if it used one.
    #[serde(default)]
    pub room: Option<String>,
}

/// What `POST /v1/voice/refresh` found.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RefreshReply {
    #[serde(default)]
    pub devices: u64,
    #[serde(default)]
    pub added: Vec<String>,
    #[serde(default)]
    pub removed: Vec<String>,
}

/// One card in the conversation.
#[derive(Debug, Clone, PartialEq)]
pub struct Exchange {
    /// What you said; empty for the app's own notes (a refresh summary).
    pub you: String,
    pub reply: String,
    pub ok: bool,
    /// Small print: where the answer came from, the room, the time taken.
    pub detail: String,
    pub can_refresh: bool,
    /// The language model wrote it, so it may be a surprise.
    pub from_model: bool,
}

/// The newest cards are kept; older ones fall off so memory stays bounded.
pub const MAX_EXCHANGES: usize = 30;

impl Exchange {
    /// A card for a server reply. `asked_room` is the room the app sent.
    pub fn from_reply(you: &str, r: &VoiceReply, asked_room: Option<&str>) -> Exchange {
        Exchange {
            you: you.to_string(),
            reply: r.say.clone(),
            ok: r.ok,
            detail: detail(r, asked_room),
            can_refresh: r.can_refresh,
            from_model: r.source == "llm",
        }
    }

    pub fn note(reply: String) -> Exchange {
        Exchange { you: String::new(), reply, ok: true, detail: "refresh".into(), can_refresh: false, from_model: false }
    }

    pub fn error(you: &str, reply: String, code: &str) -> Exchange {
        Exchange { you: you.to_string(), reply, ok: false, detail: code.to_string(), can_refresh: false, from_model: false }
    }
}

/// "llm · turn_on light.porch · room Office · 840 ms", as the phone showed it.
pub fn detail(r: &VoiceReply, asked_room: Option<&str>) -> String {
    let mut s = if r.source.is_empty() { "?".to_string() } else { r.source.clone() };
    if !r.action.is_empty() {
        s.push_str(" · ");
        s.push_str(&r.action);
    }
    if !r.entity_id.is_empty() {
        s.push(' ');
        s.push_str(&r.entity_id);
    }
    match (r.room.as_deref().filter(|x| !x.is_empty()), asked_room) {
        (Some(room), _) => s.push_str(&format!(" · room {room}")),
        (None, Some(asked)) => s.push_str(&format!(" · in {asked}, no devices there")),
        (None, None) => {}
    }
    s.push_str(&format!(" · {} ms", r.ms));
    s
}

/// "Found 42 devices. New: Porch light." for the card after a refresh.
pub fn refresh_summary(r: &RefreshReply) -> String {
    let mut s = format!("Found {} devices", r.devices);
    if !r.added.is_empty() {
        s.push_str(". New: ");
        s.push_str(&r.added.join(", "));
    }
    if !r.removed.is_empty() {
        s.push_str(". Gone: ");
        s.push_str(&r.removed.join(", "));
    }
    if r.added.is_empty() && r.removed.is_empty() {
        s.push_str(", no changes");
    }
    s.push('.');
    s
}

/// The room the scanners put `person` in, matched by name without case.
/// Commands like "turn on the lights" then mean the lights where you are.
pub fn room_for(presence: &Presence, person: &str) -> Option<String> {
    person_named(presence, person).and_then(|p| p.room.clone()).filter(|r| !r.is_empty())
}

/// The phone that goes by `person`'s name.
pub fn person_named<'a>(presence: &'a Presence, person: &str) -> Option<&'a PersonPresence> {
    let person = person.trim();
    if person.is_empty() {
        return None;
    }
    presence.people.iter().find(|p| p.name.as_deref().is_some_and(|n| n.trim().eq_ignore_ascii_case(person)))
}

/// Clean up a transcript: Whisper marks silence and noise with things like
/// `[BLANK_AUDIO]` or `(wind blowing)`, and often ends with a full stop the
/// server doesn't need. An empty result means nothing was said.
pub fn tidy_transcript(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let (mut depth, mut starred) = (0u32, false);
    for c in raw.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' if depth > 0 => depth -= 1,
            '*' => starred = !starred,
            _ if depth == 0 && !starred => out.push(c),
            _ => {}
        }
    }
    let words = out.split_whitespace().collect::<Vec<_>>().join(" ");
    words.trim_end_matches(['.', '!']).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(json: &str) -> VoiceReply {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn detail_reads_like_the_phone() {
        let r = reply(r#"{"heard":"lights on","say":"Done","ok":true,"source":"matcher","action":"turn_on",
                          "entity_id":"light.office","ms":120,"room":"Office","can_refresh":false}"#);
        assert_eq!(detail(&r, Some("Office")), "matcher · turn_on light.office · room Office · 120 ms");
        let r = reply(r#"{"say":"Hm","ok":false,"source":"llm","room":null,"ms":5}"#);
        assert_eq!(detail(&r, Some("Loft")), "llm · in Loft, no devices there · 5 ms");
        assert_eq!(detail(&r, None), "llm · 5 ms");
    }

    #[test]
    fn refresh_summaries() {
        let r = RefreshReply { devices: 3, added: vec!["Porch".into()], removed: vec![] };
        assert_eq!(refresh_summary(&r), "Found 3 devices. New: Porch.");
        let r = RefreshReply { devices: 3, added: vec![], removed: vec![] };
        assert_eq!(refresh_summary(&r), "Found 3 devices, no changes.");
    }

    #[test]
    fn room_is_found_by_name() {
        let p = Presence {
            people: vec![PersonPresence {
                beacon: "1-2".into(),
                name: Some("Enoch".into()),
                room: Some("Loft".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(room_for(&p, " enoch "), Some("Loft".into()));
        assert_eq!(room_for(&p, "Sam"), None);
        assert_eq!(room_for(&p, ""), None);
    }

    #[test]
    fn transcripts_lose_noise_marks() {
        assert_eq!(tidy_transcript(" Turn on the porch light."), "Turn on the porch light");
        assert_eq!(tidy_transcript("[BLANK_AUDIO]"), "");
        assert_eq!(tidy_transcript("(wind blowing) Lights off!"), "Lights off");
        assert_eq!(tidy_transcript("*music* "), "");
        assert_eq!(tidy_transcript("Is the garage open?"), "Is the garage open?");
    }
}
