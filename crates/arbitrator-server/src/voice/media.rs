//! "Play ..." for a speaker with an assistant of its own, and messages for a
//! TV. Which entity takes them is up to its connector: it lists [`ASK`] or
//! [`SHOW`] among the entity's actions. The sentences are patterns in the
//! lexicon. Nothing here does I/O.

use super::{
    lexicon::{lex, normalize, Lexicon},
    logic::{Entity, RoomName},
};

/// Carry out a request as if it was spoken to the speaker.
pub const ASK: &str = "ask_assistant";
/// Show a message on the screen.
pub const SHOW: &str = "show_message";

#[derive(Debug, PartialEq)]
pub enum Media {
    /// Send `text` to the entity `id`, then say `say`.
    Do { action: &'static str, id: String, text: String, say: String },
    /// It can't be settled; this is why.
    Say(String),
}

/// Whether the sentence has the shape of one of these, before looking at
/// the home.
pub fn may_be(text: &str) -> bool {
    let l = lex();
    let words: Vec<&str> = text.split_whitespace().collect();
    l.play.iter().chain(&l.tv_message).any(|p| !fits(p, &words).is_empty())
}

/// None when the sentence is something else, or when there is no speaker to
/// ask at all.
pub fn command(text: &str, speaker_room: Option<&str>, rooms: &[RoomName], entities: &[Entity]) -> Option<Media> {
    let words: Vec<&str> = text.split_whitespace().collect();
    message(&words, speaker_room, rooms, entities).or_else(|| play(&words, speaker_room, rooms, entities))
}

// ---------- Patterns ----------

/// Every way `words` fit a pattern: what each slot holds, in the order the
/// slots stand in the pattern. Slots hold at least one word.
fn fits<'a>(pattern: &str, words: &[&'a str]) -> Vec<Vec<(String, Vec<&'a str>)>> {
    let parts: Vec<&str> = pattern.split_whitespace().collect();
    fit(&parts, words)
}

fn fit<'a>(parts: &[&str], words: &[&'a str]) -> Vec<Vec<(String, Vec<&'a str>)>> {
    let Some((part, rest)) = parts.split_first() else {
        return if words.is_empty() { vec![vec![]] } else { vec![] };
    };
    let Some(slot) = part.strip_prefix('{').and_then(|p| p.strip_suffix('}')) else {
        return match words.split_first() {
            Some((w, more)) if normalize(w) == normalize(part) => fit(rest, more),
            _ => vec![],
        };
    };
    let mut out = Vec::new();
    // The last slot of a pattern takes all that is left.
    let first = if rest.is_empty() { words.len().max(1) } else { 1 };
    for n in first..=words.len() {
        for mut more in fit(rest, &words[n..]) {
            more.insert(0, (slot.to_string(), words[..n].to_vec()));
            out.push(more);
        }
    }
    out
}

fn slot<'a>(fit: &[(String, Vec<&'a str>)], name: &str) -> Vec<&'a str> {
    fit.iter().find(|(n, _)| n == name).map(|(_, w)| w.clone()).unwrap_or_default()
}

// ---------- Places ----------

fn names(e: &Entity) -> impl Iterator<Item = &str> {
    std::iter::once(e.name.as_str()).chain(e.aliases.iter().map(String::as_str))
}

fn same(a: &str, b: &str) -> bool {
    let a = normalize(a);
    a.trim() != "" && a == normalize(b)
}

fn room_called<'a>(said: &str, rooms: &'a [RoomName]) -> Option<&'a str> {
    rooms.iter().find(|r| std::iter::once(r.name).chain(r.aliases.iter().map(String::as_str)).any(|n| same(n, said))).map(|r| r.name)
}

fn is_in(e: &Entity, room: &str) -> bool {
    e.room.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(room))
}

/// Splits "jazz in the family room" into "jazz" and "family room", for every
/// link word that could be meant, longest link first.
fn placed<'a, 'b>(words: &'b [&'a str]) -> impl Iterator<Item = (&'b [&'a str], String)> {
    let mut links: Vec<String> = lex().place_links.iter().map(|l| normalize(l)).filter(|l| l.trim() != "").collect();
    links.sort_by_key(|l| std::cmp::Reverse(l.len()));
    links.into_iter().flat_map(move |link| {
        let n = link.split_whitespace().count();
        (1..words.len())
            .filter(move |i| i + n < words.len() && normalize(&words[*i..i + n].join(" ")) == link)
            .map(move |i| (&words[..i], words[i + n..].join(" ")))
    })
}

fn list(found: &[&Entity]) -> String {
    let all: Vec<&str> = found.iter().map(|e| e.name.as_str()).collect();
    match all.split_last() {
        Some((last, rest)) if !rest.is_empty() => lex().say("list_last", &[("list", &rest.join(", ")), ("last", last)]),
        _ => all.join(""),
    }
}

// ---------- Play ----------

fn play(words: &[&str], speaker_room: Option<&str>, rooms: &[RoomName], entities: &[Entity]) -> Option<Media> {
    let l = lex();
    let what = l.play.iter().find_map(|p| fits(p, words).first().map(|f| slot(f, "what")))?;
    let players: Vec<&Entity> = entities.iter().filter(|e| e.actions.iter().any(|a| a == ASK)).collect();
    if players.is_empty() {
        return None;
    }
    let ask = |e: &Entity, what: &[&str]| {
        let what = what.join(" ");
        let what = what.trim_end_matches(['.', '!', '?', ',']);
        Media::Do {
            action: ASK,
            id: e.id.clone(),
            text: l.say("play_request", &[("what", what)]),
            say: l.say("asked_to_play", &[("name", &e.name), ("what", what)]),
        }
    };
    // A stick in the TV takes requests like a speaker does, but music is for
    // the speaker unless the TV is asked for.
    let (screens, speakers): (Vec<&Entity>, Vec<&Entity>) =
        players.iter().copied().partition(|e| names(e).any(|n| Lexicon::says(&normalize(n), &l.tv_words)));
    let mut spot = speaker_room.and_then(|r| room_called(r, rooms));
    let mut what = what;
    let mut pool = if speakers.is_empty() { &screens } else { &speakers };
    let by_name = placed(&what).find_map(|(rest, place)| {
        players.iter().find(|e| names(e).any(|n| same(n, &place))).map(|e| (*e, rest.to_vec()))
    });
    if let Some((e, rest)) = by_name {
        return Some(ask(e, &rest));
    }
    let by_room = placed(&what).find_map(|(rest, place)| room_called(&place, rooms).map(|r| (r, rest.to_vec())));
    if let Some((room, rest)) = by_room {
        (spot, what) = (Some(room), rest);
    }
    // "On the TV", with a stick there: the stick is asked. Without one the
    // speaker gets the words as said, since it may know the TV itself.
    let on_tv = placed(&what).find(|(_, place)| l.tv_words.iter().any(|w| same(w, place))).map(|(rest, _)| rest.to_vec());
    if let Some(rest) = on_tv {
        if spot.map_or(!screens.is_empty(), |r| screens.iter().any(|e| is_in(e, r))) {
            (what, pool) = (rest, &screens);
        }
    }
    let there: Vec<&Entity> = match spot {
        Some(room) => pool.iter().copied().filter(|e| is_in(e, room)).collect(),
        None => pool.clone(),
    };
    Some(match (there.as_slice(), spot) {
        ([one], _) => ask(one, &what),
        ([], Some(room)) => Media::Say(l.say("no_player_there", &[("room", room)])),
        (_, None) => Media::Say(l.say("no_player_room", &[])),
        (many, Some(_)) => Media::Say(l.say("which_player", &[("names", &list(many))])),
    })
}

// ---------- Messages ----------

/// The TVs `said` can mean. None when it doesn't name a TV.
fn tvs<'a>(said: &str, speaker_room: Option<&str>, rooms: &[RoomName], screens: &[&'a Entity]) -> Option<Vec<&'a Entity>> {
    if let Some(e) = screens.iter().find(|e| names(e).any(|n| same(n, said))) {
        return Some(vec![e]);
    }
    let words = &lex().tv_words;
    let in_room = |room: &str| screens.iter().copied().filter(|e| is_in(e, room)).collect::<Vec<_>>();
    if words.iter().any(|w| same(w, said)) {
        let near = speaker_room.and_then(|r| room_called(r, rooms)).map(in_room).unwrap_or_default();
        return Some(if near.is_empty() { screens.to_vec() } else { near });
    }
    // "Family room TV", "TV in the family room".
    let said: Vec<&str> = said.split_whitespace().collect();
    let before = (1..said.len()).find_map(|i| {
        words.iter().any(|w| same(w, &said[i..].join(" "))).then(|| room_called(&said[..i].join(" "), rooms)).flatten()
    });
    let after = || {
        placed(&said).find_map(|(tv, place)| {
            words.iter().any(|w| same(w, &tv.join(" "))).then(|| room_called(&place, rooms)).flatten()
        })
    };
    before.or_else(after).map(in_room)
}

fn message(words: &[&str], speaker_room: Option<&str>, rooms: &[RoomName], entities: &[Entity]) -> Option<Media> {
    let l = lex();
    let screens: Vec<&Entity> = entities.iter().filter(|e| e.actions.iter().any(|a| a == SHOW)).collect();
    // Of several ways to split a sentence, the longest name of a TV is meant:
    // "tell the TV in the family room dinner is ready".
    let find = |patterns: &[String]| {
        patterns.iter().find_map(|p| {
            fits(p, words)
                .iter()
                .filter_map(|f| {
                    let tv = slot(f, "tv");
                    tvs(&tv.join(" "), speaker_room, rooms, &screens).map(|found| (tv.len(), found, slot(f, "message")))
                })
                .max_by_key(|(len, ..)| *len)
        })
    };
    let (_, found, message) = find(&l.tv_message)?;
    if find(&l.tv_not_message).is_some() {
        return None;
    }
    Some(match found.as_slice() {
        [] => Media::Say(l.say("no_message_tv", &[])),
        [tv] => {
            let mut text = message.join(" ").chars().collect::<Vec<_>>();
            if let Some(first) = text.first().copied() {
                text.splice(..1, first.to_uppercase());
            }
            Media::Do {
                action: SHOW,
                id: tv.id.clone(),
                text: text.into_iter().collect(),
                say: l.say("shown_on_tv", &[("name", &tv.name)]),
            }
        }
        many => Media::Say(l.say("which_tv", &[("names", &list(many))])),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ent(id: &str, name: &str, room: &str, action: &str) -> Entity {
        Entity {
            id: id.into(),
            name: name.into(),
            room: Some(room.into()),
            aliases: vec![],
            kind: "media_player".into(),
            actions: vec!["set_volume".into(), action.into()],
        }
    }

    fn house() -> Vec<Entity> {
        vec![
            ent("media_player.family", "Family Echo", "Family Room", ASK),
            ent("media_player.stick", "Fire TV Stick", "Family Room", ASK),
            ent("media_player.lg", "LG TV", "Family Room", SHOW),
            ent("media_player.office", "Office Echo", "Office", ASK),
        ]
    }

    fn run(text: &str, room: Option<&str>, h: &[Entity]) -> Option<Media> {
        let living = ["Living Room".to_string()];
        let rooms = [("Family Room", &living[..]), ("Office", &[]), ("Loft", &[])]
            .map(|(name, aliases)| RoomName { name, aliases, lights: &[] });
        let got = command(text, room, &rooms, h);
        assert!(got.is_none() || may_be(text), "{text}");
        got
    }

    /// The entity and what it is sent.
    fn sent(text: &str, room: Option<&str>) -> (String, String) {
        match run(text, room, &house()) {
            Some(Media::Do { id, text, .. }) => (id.trim_start_matches("media_player.").into(), text),
            other => panic!("{text}: {other:?}"),
        }
    }

    fn said(text: &str, room: Option<&str>, h: &[Entity]) -> String {
        match run(text, room, h) {
            Some(Media::Say(s)) => s,
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn music_goes_to_the_speaker_in_the_room() {
        let to = |id: &str, text: &str| (id.to_string(), text.to_string());
        assert_eq!(sent("Play Fleetwood Mac.", Some("Office")), to("office", "play Fleetwood Mac"));
        // The Echo there, not the stick in the TV. The room may go by an alias.
        assert_eq!(sent("play some jazz", Some("living room")), to("family", "play some jazz"));
        assert_eq!(sent("can you play jazz in the family room?", Some("Office")), to("family", "play jazz"));
        assert_eq!(sent("play jazz on the office echo", None), to("office", "play jazz"));
        // Not a place, so part of the title.
        assert_eq!(sent("play dancing in the moonlight", Some("Office")), to("office", "play dancing in the moonlight"));
        assert_eq!(
            sent("play dancing in the moonlight in the living room", None),
            to("family", "play dancing in the moonlight")
        );
        assert_eq!(sent("play Stranger Things on the TV", Some("Family Room")), to("stick", "play Stranger Things"));
        // No stick in the office: its Echo gets the words as said.
        assert_eq!(sent("play Stranger Things on the TV", Some("Office")), to("office", "play Stranger Things on the TV"));
    }

    #[test]
    fn music_that_has_nowhere_to_go_says_why() {
        assert!(said("play jazz", Some("Loft"), &house()).contains("in the Loft"));
        assert!(said("play jazz", None, &house()).contains("which room"));
        let mut two = house();
        two.push(ent("media_player.show", "Echo Show", "Office", ASK));
        assert!(said("play jazz", Some("Office"), &two).contains("Office Echo and Echo Show"));
        // One speaker in the house needs no room.
        let one = [ent("media_player.a", "Echo", "Office", ASK)];
        assert!(matches!(run("play jazz", None, &one), Some(Media::Do { .. })));
        // Nothing to ask, nothing named, or something else.
        assert_eq!(run("play jazz", Some("Office"), &house()[2..3]), None);
        for other in ["play", "turn on the lights", "what's playing", "display the time"] {
            assert_eq!(run(other, Some("Office"), &house()), None, "{other}");
        }
    }

    #[test]
    fn messages_go_to_the_tv() {
        for (text, message) in [
            ("Tell the TV dinner is ready", "Dinner is ready"),
            ("tell the TV that dinner is ready", "Dinner is ready"),
            ("tell the TV in the family room that Dinner is ready!", "Dinner is ready!"),
            ("tell the TV in the family room dinner is ready", "Dinner is ready"),
            ("tell the living room television it's time for bed", "It's time for bed"),
            ("tell the LG TV hello", "Hello"),
            ("put a message on the TV saying come upstairs", "Come upstairs"),
            ("say what time is it on the TV", "What time is it"),
        ] {
            assert_eq!(sent(text, Some("Office")), ("lg".to_string(), message.to_string()), "{text}");
        }
        for other in ["turn off the TV", "tell the TV to turn off", "tell the kids dinner is ready", "tell me a joke"] {
            assert_eq!(run(other, Some("Office"), &house()), None, "{other}");
        }
        assert!(said("tell the TV hi", None, &house()[..2]).contains("TV that can show"));
        assert!(said("tell the office TV hi", None, &house()).contains("TV that can show"));
        let mut two = house();
        two.push(ent("media_player.den", "Loft Screen", "Loft", SHOW));
        assert!(said("tell the TV hi", Some("Office"), &two).contains("LG TV and Loft Screen"));
        assert!(matches!(run("tell the TV hi", Some("Loft"), &two), Some(Media::Do { id, .. }) if id == "media_player.den"));
    }

    #[test]
    fn a_verb_may_come_last() {
        let words: Vec<&str> = "jazz bitte abspielen".split_whitespace().collect();
        assert_eq!(slot(&fits("{what} bitte abspielen", &words)[0], "what"), ["jazz"]);
        assert!(fits("{what} abspielen bitte", &words).is_empty());
    }
}
