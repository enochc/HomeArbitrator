#![no_std]

#[path = "../src/beacon.rs"]
pub mod beacon;
#[path = "../src/http.rs"]
pub mod http;
#[path = "../src/logbuf.rs"]
pub mod logbuf;
#[path = "../src/recovery.rs"]
pub mod recovery;
#[path = "../src/room.rs"]
pub mod room;
#[path = "../src/settings.rs"]
pub mod settings;

#[cfg(test)]
mod tests {
    extern crate std;
    use super::beacon::*;
    use std::string::String;

    /// A HomeVoice phone's advertisement: flags, then the Apple iBeacon.
    fn adv(major: u16, minor: u16, uuid: [u8; 16]) -> std::vec::Vec<u8> {
        let mut v = std::vec![0x02, 0x01, 0x06, 0x1a, 0xff, 0x4c, 0x00, 0x02, 0x15];
        v.extend_from_slice(&uuid);
        v.extend_from_slice(&major.to_be_bytes());
        v.extend_from_slice(&minor.to_be_bytes());
        v.push(0xc5);
        v
    }

    #[test]
    fn parses_homevoice_beacon() {
        let id = parse_homevoice(&adv(0x7a3f, 0x19b2, HOMEVOICE_UUID)).unwrap();
        assert_eq!(std::format!("{id}"), "7a3f-19b2");
    }

    #[test]
    fn ignores_other_ibeacons_and_garbage() {
        let mut other = HOMEVOICE_UUID;
        other[15] = 2;
        assert_eq!(parse_homevoice(&adv(1, 2, other)), None);
        assert_eq!(parse_homevoice(&[]), None);
        assert_eq!(parse_homevoice(&[0x1a, 0xff, 0x4c]), None); // truncated
        assert_eq!(parse_homevoice(&[0x00, 0x00]), None);
        // Microsoft company id instead of Apple.
        let mut ms = adv(1, 2, HOMEVOICE_UUID);
        ms[5] = 0x06;
        assert_eq!(parse_homevoice(&ms), None);
    }

    #[test]
    fn smooths_and_rate_limits() {
        let id = BeaconId { major: 1, minor: 2 };
        let mut t: Tracker<4> = Tracker::new();
        let mut out = [(id, 0.0); 4];
        t.record(id, -60, 0);
        t.record(id, -70, 100);
        assert_eq!(t.take_due(100, 1000, &mut out), 1);
        assert_eq!(out[0].1, -65.0);
        // Heard again, but the interval has not passed.
        t.record(id, -50, 200);
        assert_eq!(t.take_due(500, 1000, &mut out), 0);
        assert_eq!(t.take_due(1100, 1000, &mut out), 1);
        assert_eq!(out[0].1, -50.0);
        // Nothing heard since: nothing to send.
        assert_eq!(t.take_due(5000, 1000, &mut out), 0);
    }

    #[test]
    fn full_table_drops_the_stalest_phone() {
        let mut t: Tracker<2> = Tracker::new();
        let a = BeaconId { major: 0, minor: 1 };
        let b = BeaconId { major: 0, minor: 2 };
        let c = BeaconId { major: 0, minor: 3 };
        t.record(a, -60, 10);
        t.record(b, -60, 20);
        t.record(c, -60, 30); // replaces a
        let mut seen = std::vec::Vec::new();
        t.summary(|id, _, _| seen.push(id));
        assert_eq!(seen.len(), 2);
        assert!(!seen.contains(&a));
    }

    #[test]
    fn escapes_room_names() {
        let mut s = String::new();
        write_json_str(&mut s, "Kid's \"Room\"\\\n").unwrap();
        assert_eq!(s, "Kid's \\\"Room\\\"\\\\\\u000a");
    }

    #[test]
    fn room_names_follow_the_pi_rule() {
        use super::room::validate;
        assert_eq!(validate("  Family Room ").unwrap().as_str(), "Family Room");
        assert!(validate("Kid's Room").is_some());
        assert!(validate("Bedroom 2.5-B").is_some());
        assert!(validate("").is_none());
        assert!(validate(" Office/Den").is_none());
        assert!(validate("-Office").is_none());
        assert!(validate("Room\"").is_none());
        assert!(validate(&"a".repeat(61)).is_none());
        assert!(validate(&"a".repeat(60)).is_some());
    }

    #[test]
    fn room_record_round_trips() {
        use super::room::{RECORD_LEN, decode, encode};
        assert_eq!(RECORD_LEN % 4, 0);
        assert_eq!(decode(&encode("Family Room")).unwrap().as_str(), "Family Room");
        assert_eq!(decode(&encode("")), None);
        assert_eq!(decode(&[0xff; RECORD_LEN]), None); // erased flash
        let mut bad = encode("Office");
        bad[4] = 200;
        assert_eq!(decode(&bad), None);
    }

    #[test]
    fn parses_put_room() {
        use super::http::{Parse, parse};
        let req = b"PUT /room?x=1 HTTP/1.1\r\nHost: n\r\nauthorization: Bearer abc \r\nContent-Length: 11\r\n\r\nFamily Room";
        let Parse::Done(r) = parse(req) else { panic!() };
        assert_eq!((r.method, r.path, r.bearer, r.body), ("PUT", "/room", Some("abc"), &b"Family Room"[..]));
        // Body not all here yet.
        assert_eq!(parse(&req[..req.len() - 3]), Parse::Partial);
        assert_eq!(parse(b"GET / HTTP/1.1\r\nHost"), Parse::Partial);
        assert_eq!(parse(b"GET / HTTP/1.1\r\nnocolon\r\n\r\n"), Parse::Bad);
        let Parse::Done(g) = parse(b"GET / HTTP/1.1\r\n\r\n") else { panic!() };
        assert_eq!((g.method, g.path, g.bearer), ("GET", "/", None));
    }

    #[test]
    fn token_check() {
        use super::http::token_matches;
        assert!(token_matches(Some("abc"), "abc"));
        assert!(!token_matches(Some("abd"), "abc"));
        assert!(!token_matches(Some("ab"), "abc"));
        assert!(!token_matches(None, "abc"));
        assert!(!token_matches(Some(""), ""));
    }
}

#[cfg(test)]
mod settings_tests {
    use super::settings::*;

    #[test]
    fn round_trips_every_setting() {
        let mut s = Settings::default();
        let body = "room=Office\nmeathandler_url=http://mh.example:8000/\ntoken=abc123\nrssi_offset=-4.5\nwifi_ssid=home net\nwifi_password= spaced pw \nled=off\n";
        let changed = apply_body(&mut s, body).unwrap();
        assert_eq!(changed, Changed { wifi: true, other: true });
        assert_eq!(s.meathandler_url.as_deref(), Some("http://mh.example:8000"));
        assert_eq!(s.wifi_password.as_deref(), Some(" spaced pw "));
        assert_eq!(s.led, Some(false));
        let back = decode(&encode(&s));
        assert_eq!(back, s);
    }

    #[test]
    fn empty_value_goes_back_to_built_in() {
        let mut s = Settings::default();
        apply_body(&mut s, "meathandler_url=http://a.example\nroom=Loft").unwrap();
        let changed = apply_body(&mut s, "meathandler_url=\n").unwrap();
        assert_eq!(changed, Changed { wifi: false, other: true });
        assert_eq!(s.meathandler_url, None);
        assert_eq!(s.room.as_deref(), Some("Loft"));
    }

    #[test]
    fn led_is_on_off_or_built_in() {
        let mut s = Settings::default();
        assert_eq!(apply_body(&mut s, "led=off"), Ok(Changed { wifi: false, other: true }));
        assert_eq!(decode(&encode(&s)).led, Some(false));
        apply_body(&mut s, "led=on").unwrap();
        assert_eq!(decode(&encode(&s)).led, Some(true));
        assert_eq!(apply_body(&mut s, "led=dim"), Err(Invalid::Led));
        assert_eq!(s.led, Some(true));
        apply_body(&mut s, "led=").unwrap();
        assert_eq!(s.led, None);
    }

    #[test]
    fn the_servers_led_choice_wins_and_a_fresh_board_stays_dark() {
        assert_eq!(led_in_reply(br#"{"beacon":"1-2","changed":false,"led":false,"ok":true}"#), ServerLed::Set(false));
        assert_eq!(led_in_reply(br#"{"led": true}"#), ServerLed::Set(true));
        assert_eq!(led_in_reply(br#"{"led":null}"#), ServerLed::NoChoice);
        assert_eq!(led_in_reply(br#"{"person":"\"led\":true"}"#), ServerLed::NoChoice);
        assert_eq!(led_in_reply(b""), ServerLed::NoChoice);
        assert!(!led_on(ServerLed::Unheard, Some(true)));
        assert!(led_on(ServerLed::NoChoice, None));
        assert!(!led_on(ServerLed::NoChoice, Some(false)));
        assert!(!led_on(ServerLed::Set(false), Some(true)));
        assert!(led_on(ServerLed::Set(true), Some(false)));
    }

    #[test]
    fn a_bad_line_changes_nothing() {
        let mut s = Settings::default();
        apply_body(&mut s, "room=Office").unwrap();
        assert_eq!(apply_body(&mut s, "room=Kitchen\nmeathandler_url=https://x"), Err(Invalid::Url));
        assert_eq!(s.room.as_deref(), Some("Office"));
        assert_eq!(apply_body(&mut s, "colour=blue"), Err(Invalid::UnknownKey));
        assert_eq!(apply_body(&mut s, "wifi_password=short"), Err(Invalid::Password));
        assert_eq!(apply_body(&mut s, "rssi_offset=99"), Err(Invalid::Offset));
        assert_eq!(apply_body(&mut s, "meathandler_url=http://host/path"), Err(Invalid::Url));
    }

    #[test]
    fn reads_the_older_room_only_record_and_erased_flash() {
        let mut rec = [0xffu8; RECORD_LEN];
        let old = super::room::encode("Family Room");
        rec[..old.len()].copy_from_slice(&old);
        let s = decode(&rec);
        assert_eq!(s.room.as_deref(), Some("Family Room"));
        assert_eq!(s.meathandler_url, None);
        assert_eq!(decode(&[0xffu8; RECORD_LEN]), Settings::default());
    }
}

#[cfg(test)]
mod logbuf_tests {
    extern crate std;
    use super::logbuf::Ring;

    fn text<const N: usize>(r: &Ring<N>) -> std::string::String {
        let mut out = [0u8; 64];
        let n = r.copy_to(&mut out);
        std::string::String::from_utf8(out[..n].to_vec()).unwrap()
    }

    #[test]
    fn keeps_everything_until_full() {
        let mut r: Ring<32> = Ring::new();
        r.push(b"one\ntwo\n");
        assert_eq!(text(&r), "one\ntwo\n");
    }

    #[test]
    fn drops_oldest_and_starts_at_a_whole_line() {
        let mut r: Ring<16> = Ring::new();
        r.push(b"first line\n");
        r.push(b"second\nthird\n");
        // 24 bytes into 16: the ring holds "ne\nsecond\nthird\n", and the cut
        // "ne" is skipped.
        assert_eq!(text(&r), "second\nthird\n");
        r.push(b"a very long line that is longer than the ring\n");
        assert_eq!(text(&r).len(), 0, "a single cut line shows nothing rather than half a line");
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::recovery::*;

    /// Reports go unanswered every 4 s from `from` until a step other than
    /// waiting comes up. Returns when, and which.
    fn fail_from(r: &mut Recovery, from: u32) -> (u32, Step) {
        (from..from + 30_000)
            .step_by(4)
            .map(|t| (t, r.unanswered(t)))
            .find(|(_, step)| *step != Step::Wait)
            .expect("never did anything")
    }

    #[test]
    fn reconnects_then_restarts_when_nothing_answers() {
        let mut r = Recovery::new();
        r.answered();
        assert_eq!(fail_from(&mut r, 50_000), (50_120, Step::Reconnect));
        assert_eq!(fail_from(&mut r, 50_124), (50_300, Step::Restart));
    }

    #[test]
    fn a_long_outage_means_one_reconnect_and_one_restart_in_six_hours() {
        let mut r = Recovery::new();
        assert_eq!(fail_from(&mut r, 20), (140, Step::Reconnect));
        assert_eq!(fail_from(&mut r, 144), (21_600, Step::Restart));
    }

    #[test]
    fn a_connection_that_comes_and_goes_is_not_reconnected_all_day() {
        let mut r = Recovery::new();
        let (mut reconnects, mut restarts) = (0, 0);
        // Six hours of 10 minutes without answers, then one that gets through.
        for t in (0..21_600).step_by(4) {
            if t % 600 == 0 {
                r.answered();
                continue;
            }
            match r.unanswered(t) {
                Step::Wait => {}
                Step::Reconnect => reconnects += 1,
                Step::Restart => restarts += 1,
            }
        }
        assert!(reconnects <= 6, "{reconnects} reconnects in 6 hours");
        assert_eq!(restarts, 0);
    }

    #[test]
    fn an_answer_starts_the_count_again() {
        let mut r = Recovery::new();
        for t in (0..3_000).step_by(4) {
            // Nine lost for each one that gets through.
            if t % 40 == 0 { r.answered() } else { assert_eq!(r.unanswered(t), Step::Wait) }
        }
        r.answered();
        assert_eq!(fail_from(&mut r, 3_000), (3_120, Step::Reconnect));
    }

    #[test]
    fn a_few_lost_reports_far_apart_do_nothing() {
        let mut r = Recovery::new();
        r.answered();
        for hour in 0..9 {
            assert_eq!(r.unanswered(hour * 3_600), Step::Wait);
        }
    }
}
