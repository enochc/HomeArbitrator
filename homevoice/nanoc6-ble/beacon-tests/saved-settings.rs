//! Prints the settings saved on a board, from a copy of the start of its `nvs`
//! partition. `../flash.sh --info` reads that over USB and runs this. The token
//! and Wi-Fi password are never printed, only whether they are saved.

use nanoc6_beacon_tests::settings::{self, Settings};

fn main() {
    let path = std::env::args().nth(1).expect("usage: saved-settings <file>");
    let rec = std::fs::read(&path).expect("read the copy of the board's settings");
    print!("{}", describe(&rec));
}

fn describe(rec: &[u8]) -> String {
    // Current record, older room-only record, or erased flash.
    if !matches!(rec.get(..4), Some(b"HVS1" | b"HVR1" | [0xff, 0xff, 0xff, 0xff])) {
        return "  not readable: this does not look like the scanner firmware's settings\n".into();
    }
    let Settings { room, meathandler_url, token, rssi_offset, wifi_ssid, wifi_password, led } = settings::decode(rec);
    let hidden = |saved: bool| saved.then(|| "saved (hidden)".to_string());
    [
        ("room", room.map(|v| v.to_string())),
        ("meathandler_url", meathandler_url.map(|v| v.to_string())),
        ("token", hidden(token.is_some())),
        ("rssi_offset", rssi_offset.map(|v| v.to_string())),
        ("wifi_ssid", wifi_ssid.map(|v| v.to_string())),
        ("wifi_password", hidden(wifi_password.is_some())),
        ("led", led.map(|v| settings::on_off(v).to_string())),
    ]
    .into_iter()
    .map(|(name, v)| format!("  {name:<16} {}\n", v.unwrap_or_else(|| "not saved".into())))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_saved_values_but_never_secrets() {
        let mut s = Settings::default();
        settings::apply_body(
            &mut s,
            "room=Family Room\ntoken=sekrit-token\nwifi_ssid=net\nwifi_password=sekrit-pass\nrssi_offset=-4.5\nled=off",
        )
        .unwrap();
        let out = describe(&settings::encode(&s));
        assert!(out.contains("room             Family Room\n"));
        assert!(out.contains("meathandler_url  not saved\n"));
        assert!(out.contains("token            saved (hidden)\n"));
        assert!(out.contains("wifi_password    saved (hidden)\n"));
        assert!(out.contains("rssi_offset      -4.5\n"));
        assert!(out.contains("led              off\n"));
        assert!(!out.contains("sekrit"));
    }

    #[test]
    fn erased_and_foreign_flash() {
        assert_eq!(describe(&[0xff; 4096]).matches("not saved").count(), 7);
        assert!(describe(&[0x42; 4096]).contains("not readable"));
        assert!(describe(&[]).contains("not readable"));
    }

    #[test]
    fn reads_the_older_room_record() {
        let mut rec = [0xff; 4096];
        let old = nanoc6_beacon_tests::room::encode("Office");
        rec[..old.len()].copy_from_slice(&old);
        assert!(describe(&rec).contains("room             Office\n"));
    }
}
