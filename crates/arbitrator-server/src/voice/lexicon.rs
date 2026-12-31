//! The words voice listens for and the sentences it says, per language.
//!
//! Nothing in the pipeline spells out a word of any language: verbs, kinds of
//! device, colors, places, question openers and every spoken reply come from
//! a lexicon file. English is built in (lang/en.json). Another language is a
//! copy of that file, translated, named by `ARB_VOICE_LEXICON`; any key it
//! leaves out falls back to English.

use std::{collections::HashMap, sync::OnceLock};

use serde::Deserialize;
use serde_json::Value;

const ENGLISH: &str = include_str!("lang/en.json");

#[derive(Debug, Clone, Deserialize)]
pub struct Lexicon {
    pub language: String,
    pub on_off_verbs: Vec<String>,
    pub on: Vec<String>,
    pub off: Vec<String>,
    pub set_verbs: Vec<String>,
    pub to: Vec<String>,
    pub brightness_words: Vec<String>,
    pub temperature_words: Vec<String>,
    pub make_it: Vec<String>,
    pub white: Vec<String>,
    pub cool_white: Vec<String>,
    /// Color word -> hue in degrees.
    pub colors: HashMap<String, f64>,
    /// Device kind -> words that name it in a sentence.
    pub kinds: HashMap<String, Vec<String>>,
    /// Device kind -> [singular, plural], for replies.
    pub kind_names: HashMap<String, Vec<String>>,
    pub automation_words: Vec<String>,
    /// Rooms and places people name when they mean a device there.
    pub places: Vec<String>,
    pub outdoor_places: Vec<String>,
    /// Words in room names that say nothing about which room ("room").
    pub room_words: Vec<String>,
    pub question_starts: Vec<String>,
    /// Endings that make a sentence a question, for languages that mark it
    /// there. One that starts with a space only matches a whole word.
    pub question_ends: Vec<String>,
    /// How a question is written, with `{text}` for the words: `{text}?`.
    pub question_form: String,
    pub request_starts: Vec<String>,
    pub own_room: Vec<String>,
    /// Questions the clock answers: the time, the date, the year.
    /// How a sentence that asks who is answering ends.
    pub ask_name: Vec<String>,
    pub ask_time: Vec<String>,
    pub ask_date: Vec<String>,
    pub ask_year: Vec<String>,
    /// How a question whether the lights are on opens, the words that make it
    /// about the whole house, and those that add nothing to it. A question
    /// with any other word in it is about something else.
    pub ask_on_off: Vec<String>,
    pub whole_house: Vec<String>,
    pub on_off_fillers: Vec<String>,
    /// Ways to ask for something to be played, with `{what}` where it goes.
    pub play: Vec<String>,
    /// Words that link a request to a place or device at its end ("in the").
    pub place_links: Vec<String>,
    /// Words for a TV, also found in the names of the things plugged into it.
    pub tv_words: Vec<String>,
    /// Ways to put a message on a TV, with `{tv}` and `{message}`. The first
    /// that fits wins. One that also fits `tv_not_message` is a command.
    pub tv_message: Vec<String>,
    pub tv_not_message: Vec<String>,
    /// Device kind -> word starts that point at it (thermostat, lock, cover).
    pub hints: HashMap<String, Vec<String>>,
    say: HashMap<String, String>,
}

static ACTIVE: OnceLock<Lexicon> = OnceLock::new();

/// The lexicon in use: the one [init] set, else English.
pub fn lex() -> &'static Lexicon {
    ACTIVE.get_or_init(|| parse(None).expect("the built-in English lexicon parses"))
}

/// Use a lexicon file instead of English. Call once at start, before any
/// voice command.
pub fn init(file: Option<&str>) -> anyhow::Result<&'static Lexicon> {
    let Some(path) = file else { return Ok(lex()) };
    let text = std::fs::read_to_string(path).map_err(|e| anyhow::anyhow!("ARB_VOICE_LEXICON {path}: {e}"))?;
    let l = parse(Some(&text)).map_err(|e| anyhow::anyhow!("ARB_VOICE_LEXICON {path}: {e}"))?;
    let _ = ACTIVE.set(l);
    Ok(lex())
}

/// English, with `over`'s keys laid on top (one level deep for maps, so a
/// file can replace a few replies and keep the rest).
fn parse(over: Option<&str>) -> anyhow::Result<Lexicon> {
    let mut base: Value = serde_json::from_str(ENGLISH)?;
    if let Some(text) = over {
        let over: Value = serde_json::from_str(text)?;
        let (Some(b), Some(o)) = (base.as_object_mut(), over.as_object()) else {
            anyhow::bail!("expected a JSON object like lang/en.json");
        };
        for (k, v) in o {
            match (b.get_mut(k).and_then(Value::as_object_mut), v.as_object()) {
                (Some(bm), Some(om)) if k == "say" => {
                    bm.extend(om.iter().map(|(a, b)| (a.clone(), b.clone())));
                }
                _ => {
                    b.insert(k.clone(), v.clone());
                }
            }
        }
    }
    Ok(serde_json::from_value(base)?)
}

/// Lower case, punctuation to spaces, one space between words and one at
/// each end, so `contains(" word ")` finds whole words in any script.
pub fn normalize(s: &str) -> String {
    let cleaned: String =
        s.to_lowercase().chars().map(|c| if c.is_alphanumeric() || c.is_whitespace() { c } else { ' ' }).collect();
    format!(" {} ", cleaned.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Marks that end a sentence in one script or another, and the Spanish ones
/// that open it. Speech recognition may or may not write them.
const SENTENCE_MARKS: [char; 13] = ['.', '!', '?', ';', '…', '¿', '¡', '。', '！', '？', '؟', '।', '\u{37e}'];

/// `text` without the marks around the sentence.
fn bare(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || SENTENCE_MARKS.contains(&c))
}

impl Lexicon {
    /// Whether a sentence asks something. One that opens like a request ("can
    /// you") doesn't.
    pub fn asks(&self, text: &str) -> bool {
        let t = normalize(text);
        let starts = |w: &String| {
            let w = normalize(w);
            w.trim() != "" && t.starts_with(&w)
        };
        if self.request_starts.iter().any(starts) {
            return false;
        }
        let end = bare(text).to_lowercase();
        self.question_starts.iter().any(starts)
            || self.question_ends.iter().any(|w| w.trim() != "" && end.ends_with(&w.to_lowercase()))
    }

    /// A question as this language writes it, whatever marks it came with.
    pub fn as_question(&self, text: &str) -> String {
        self.question_form.replace("{text}", bare(text))
    }

    /// Whether normalized text `t` says any of `words` (each whole, and each
    /// may be several words).
    pub fn says(t: &str, words: &[String]) -> bool {
        Self::which(t, words).is_some()
    }

    /// The first of `words` that `t` says.
    pub fn which<'a>(t: &str, words: &'a [String]) -> Option<&'a str> {
        words.iter().find(|w| {
            let w = normalize(w);
            w.trim() != "" && t.contains(&w)
        }).map(String::as_str)
    }

    /// The kind a sentence names, and the word it used.
    pub fn kind_in(&self, t: &str) -> Option<(&str, &str)> {
        let mut best: Option<(&str, &str)> = None;
        for (kind, words) in &self.kinds {
            for w in words {
                let n = normalize(w);
                if n.trim() != "" && t.contains(&n) && best.is_none_or(|(_, b)| w.len() > b.len()) {
                    best = Some((kind.as_str(), w.as_str()));
                }
            }
        }
        best
    }

    /// A kind's name for replies: singular or plural.
    pub fn kind_name(&self, kind: &str, plural: bool) -> String {
        self.kind_names
            .get(kind)
            .and_then(|n| n.get(usize::from(plural)).or(n.first()))
            .cloned()
            .unwrap_or_else(|| kind.to_string())
    }

    /// The color word for a hue, for replies.
    pub fn color_name(&self, hue: f64) -> String {
        self.colors
            .iter()
            .find(|(_, h)| (**h - hue).abs() < 1.0)
            .map(|(c, _)| c.clone())
            .unwrap_or_else(|| self.say("that_color", &[]))
    }

    /// A reply, with `{name}` style slots filled in.
    pub fn say(&self, key: &str, args: &[(&str, &str)]) -> String {
        let template = self.say.get(key).cloned().unwrap_or_else(|| {
            tracing::warn!(key, language = %self.language, "voice: no reply text for this key");
            key.to_string()
        });
        args.iter().fold(template, |s, (k, v)| s.replace(&format!("{{{k}}}"), v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_is_built_in_and_files_override_parts() {
        let en = parse(None).unwrap();
        assert_eq!(en.say("turn_on", &[("name", "Porch")]), "Turning on Porch.");
        let es = parse(Some(r#"{"language":"es","on":["encender","enciende"],"say":{"turn_on":"Encendiendo {name}."}}"#))
            .unwrap();
        assert_eq!(es.language, "es");
        assert!(Lexicon::says(&normalize("Enciende la luz"), &es.on));
        assert_eq!(es.say("turn_on", &[("name", "la luz")]), "Encendiendo la luz.");
        let es_clock = parse(Some(r#"{"ask_time":["qué hora es"]}"#)).unwrap();
        assert!(Lexicon::says(&normalize("¿Qué hora es?"), &es_clock.ask_time));
        assert!(!Lexicon::says(&normalize("what time is it"), &es_clock.ask_time));
        // Left out: English.
        assert_eq!(es.say("turn_off", &[("name", "x")]), "Turning off x.");
        assert!(parse(Some("[]")).is_err());
    }

    #[test]
    fn questions_are_written_the_way_the_language_does() {
        let en = parse(None).unwrap();
        assert!(en.asks("where is Belgium"));
        assert!(!en.asks("can you turn on the porch light?"));
        for heard in ["where is Belgium", "where is Belgium?", "where is Belgium. "] {
            assert_eq!(en.as_question(heard), "where is Belgium?");
        }
        assert_eq!(en.as_question("what is 20% of 1.5"), "what is 20% of 1.5?");

        let es = parse(Some(r#"{"question_starts":["dónde"],"question_form":"¿{text}?"}"#)).unwrap();
        assert!(es.asks("¿Dónde está Bélgica?"));
        assert_eq!(es.as_question("dónde está Bélgica"), "¿dónde está Bélgica?");
        assert_eq!(es.as_question("¿Dónde está Bélgica?"), "¿Dónde está Bélgica?");

        // Languages that mark a question at its end.
        let ja = parse(Some(r#"{"question_ends":["か"],"question_form":"{text}？"}"#)).unwrap();
        assert!(ja.asks("ベルギーはどこですか。"));
        assert!(!ja.asks("ライトをつけて"));
        assert_eq!(ja.as_question("ベルギーはどこですか。"), "ベルギーはどこですか？");
        let tr = parse(Some(r#"{"question_ends":[" mi"]}"#)).unwrap();
        assert!(tr.asks("ışık açık mi"));
        assert!(!tr.asks("bizim gemi"));
    }

    #[test]
    fn words_match_whole_and_in_any_script() {
        let t = normalize("Schalte das Wohnzimmer-Licht ein!");
        assert!(Lexicon::says(&t, &["licht".into()]));
        assert!(!Lexicon::says(&t, &["lich".into()]));
        assert!(Lexicon::says(&normalize("リビング の ライト"), &["ライト".into()]));
        let en = parse(None).unwrap();
        assert_eq!(en.kind_in(&normalize("turn off the lamps")), Some(("light", "lamps")));
        assert_eq!(en.kind_name("light", true), "lights");
        assert_eq!(en.color_name(235.0), "blue");
    }
}
