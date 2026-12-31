//! The first launch (`ui/setup.slint`): which step comes when. What a step
//! changes is saved in `lib.rs`.

use arbitrator_api::HaPerson;

use crate::prefs::Prefs;
use crate::{AppWindow, Page, SetupStep};

/// Show setup from `step`.
pub fn show(ui: &AppWindow, step: SetupStep) {
    ui.set_setup(true);
    ui.set_setup_step(step);
    ui.set_page(Page::Setup);
}

/// The step to go on with once the server let this device in. `None`: nothing
/// is left to ask, as on a device that was set up before and lost its login.
pub fn after_login(prefs: &Prefs, phone: bool) -> Option<SetupStep> {
    if prefs.person_name.trim().is_empty() {
        Some(SetupStep::Name)
    } else if prefs.setup_unfinished {
        after_name(phone)
    } else {
        None
    }
}

pub fn after_name(phone: bool) -> Option<SetupStep> {
    phone.then_some(SetupStep::Rooms)
}

/// A code for a new device in two halves, easier to read out and type.
pub fn shown_code(code: &str) -> String {
    match code.split_at_checked(code.len() / 2) {
        Some((a, b)) if !a.is_empty() => format!("{a}-{b}"),
        _ => code.to_string(),
    }
}

/// The link that opens the app on another device with this code filled in.
/// The code is behind a `#`, so it stays out of logs and link previews.
pub fn invite_link(server: &str, code: &str) -> String {
    let server = server.trim();
    // A phone's keyboard may have made it "Https://".
    let server = url::Url::parse(server).map_or(server.to_string(), |u| u.to_string());
    format!("{}/v1/join#{code}", server.trim_end_matches('/'))
}

/// The server and code of an opened invite, which reaches the app as
/// `homearbitrator://join?server=...&code=...` from the page of that link.
/// Anything can send one, so only a plain https address passes.
pub fn opened_invite(link: &str) -> Option<(String, String)> {
    let link = url::Url::parse(link).ok()?;
    if link.scheme() != "homearbitrator" || link.host_str() != Some("join") {
        return None;
    }
    let part = |name: &str| link.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    let server = url::Url::parse(&part("server")?).ok()?;
    let plain = server.scheme() == "https" && server.username().is_empty() && server.password().is_none();
    let code = arbitrator_api::join_code(&part("code")?)?;
    (plain && server.host_str().is_some()).then(|| (server.origin().ascii_serialization(), code))
}

/// A phone number as typed, without what is only there to read it by. `None`
/// if it isn't one.
pub fn phone_number(typed: &str) -> Option<String> {
    let number: String = typed.trim().chars().filter(|c| !matches!(c, ' ' | '-' | '(' | ')' | '.' | '/')).collect();
    let digits = number.strip_prefix('+').unwrap_or(&number);
    (digits.chars().all(|c| c.is_ascii_digit()) && (5..=15).contains(&digits.len())).then_some(number)
}

/// Names to pick from: people with a phone the scanners know, as they are
/// called there, then those only Home Assistant knows. "Sam" and "Sam Hill"
/// are one person, as on the server.
pub fn names(tracked: &[String], known: &[HaPerson]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in tracked.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        if !out.iter().any(|o| o.to_lowercase() == name.to_lowercase()) {
            out.push(name.to_string());
        }
    }
    let tracked = out.len();
    for name in known.iter().map(|p| p.name.trim()).filter(|n| !n.is_empty()) {
        let low = name.to_lowercase();
        let same = |o: &String| {
            let o = o.to_lowercase();
            low == o || low.starts_with(&format!("{o} "))
        };
        if !out[..tracked].iter().any(same) && !out[tracked..].iter().any(|o| o.to_lowercase() == low) {
            out.push(name.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shown_code_can_be_typed_as_it_is() {
        assert_eq!(shown_code("ABCDEFGH"), "ABCD-EFGH");
        assert_eq!(arbitrator_api::join_code(&shown_code("ABCDEFGH")).as_deref(), Some("ABCDEFGH"));
    }

    #[test]
    fn an_invite_is_read_from_its_link() {
        assert_eq!(invite_link("Https://h.example.net:1234/", "ABCDEFGH"), "https://h.example.net:1234/v1/join#ABCDEFGH");
        let opened = |s: &str| opened_invite(&format!("homearbitrator://join?server={s}"));
        let ok = Some(("https://h.example.net:1234".to_string(), "ABCDEFGH".to_string()));
        assert_eq!(opened("https%3A%2F%2Fh.example.net%3A1234&code=ABCD-efgh"), ok);
        for bad in ["http%3A%2F%2Fh.example.net&code=ABCDEFGH", "https%3A%2F%2Fa%40h.example.net&code=ABCDEFGH", "https%3A%2F%2Fh.example.net&code=ABC", "nonsense&code=ABCDEFGH", "https%3A%2F%2Fh.example.net"] {
            assert_eq!(opened(bad), None, "{bad}");
        }
        assert_eq!(opened_invite("https://h.example.net/v1/join#ABCDEFGH"), None);
    }

    #[test]
    fn phone_numbers_are_tidied() {
        assert_eq!(phone_number(" +1 (555) 010-1234").as_deref(), Some("+15550101234"));
        assert_eq!(phone_number("555.010.1234").as_deref(), Some("5550101234"));
        for bad in ["", "Sam", "12", "555+0101234", "555,0101234"] {
            assert_eq!(phone_number(bad), None, "{bad}");
        }
    }

    #[test]
    fn names_are_listed_once() {
        let known: Vec<_> = ["Sam Hill", "Alex", "Robin", "Samantha"]
            .iter()
            .map(|n| HaPerson { entity_id: String::new(), name: n.to_string() })
            .collect();
        let tracked = ["Sam".to_string(), "alex".into(), "Alex".into(), " ".into()];
        assert_eq!(names(&tracked, &known), ["Sam", "alex", "Robin", "Samantha"]);
        assert!(names(&[], &[]).is_empty());
    }

    #[test]
    fn only_what_is_missing_is_asked() {
        let named = |name: &str, setup_unfinished| Prefs { person_name: name.into(), setup_unfinished, ..Prefs::default() };
        assert_eq!(after_login(&named("", false), true), Some(SetupStep::Name));
        assert_eq!(after_login(&named("Sam", true), true), Some(SetupStep::Rooms));
        assert_eq!(after_login(&named("Sam", true), false), None);
        assert_eq!(after_login(&named("Sam", false), true), None, "set up before");
    }
}
