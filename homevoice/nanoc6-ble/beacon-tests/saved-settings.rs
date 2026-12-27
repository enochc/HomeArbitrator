//! Prints a board's firmware version and saved settings, from a copy of its
//! flash starting at the `nvs` partition. `../flash.sh --info` reads that over
//! USB and runs this. The token and Wi-Fi password are never printed, only
//! whether they are saved.

use nanoc6_beacon_tests::settings::{self, Settings};

/// Where the firmware starts in the copy: 0x10000 in flash, the copy at 0x9000.
const APP: usize = 0x7000;
/// In every build since the board recovers when MeatHandler stops answering.
const RECOVERY_TEXT: &[u8] = b"has not answered any report";

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(path), Some(current)) = (args.next(), args.next()) else {
        panic!("usage: saved-settings <file> <version this folder builds>");
    };
    let flash = std::fs::read(&path).expect("read the copy of the board's flash");
    println!("Firmware on the board:");
    print!("{}", firmware(flash.get(APP..).unwrap_or_default(), &current));
    println!("\nSaved on the board (kept when flashing; wins over built-in values):");
    print!("{}", describe(&flash));
}

/// `app` is the start of an ESP image: a 24 byte header, then the first
/// segment's 8 byte header and data, which starts with the app descriptor.
fn firmware(app: &[u8], current: &str) -> String {
    let u32_at = |at: usize| app.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let text = |at: usize| {
        let b = app.get(at..at + 32).unwrap_or_default();
        String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap_or_default()).into_owned()
    };
    if app.first() != Some(&0xe9) || u32_at(0x20) != Some(0xabcd_5432) || text(0x50) != "nanoc6-ble" {
        return "  not the room scanner firmware\n".into();
    }
    let version = text(0x30);
    // Builds before 0.2.0 were all called 0.1.0.
    if version != "0.1.0" {
        let note = if version == current { "up to date".into() } else { format!("this folder would flash {current}") };
        return format!("  version          {version}, {note}\n");
    }
    let end = 0x20 + u32_at(0x1c).unwrap_or(0) as usize;
    let recovery = if app[..end.min(app.len())].windows(RECOVERY_TEXT.len()).any(|w| w == RECOVERY_TEXT) {
        "yes"
    } else if end <= app.len() {
        "no, flash this board again"
    } else {
        "unknown"
    };
    format!("  version          none, built before versions were added\n  recovery fix     {recovery}\n")
}

fn describe(rec: &[u8]) -> String {
    // Current record, older room-only record, or erased flash. The firmware
    // ignores anything else, and replaces it the first time a setting is saved.
    if !matches!(rec.get(..4), Some(b"HVS1" | b"HVR1" | [0xff, 0xff, 0xff, 0xff])) {
        // ESP-IDF's own storage starts with a page state: active, full or freeing.
        let idf = matches!(rec.get(..4), Some([0xfe | 0xfc | 0xf8, 0xff, 0xff, 0xff]));
        let what = if idf { "left by other firmware, such as the factory's" } else { "it doesn't recognize" };
        return format!("  nothing; the board uses its built-in values\n  (this area holds data {what}, which it ignores)\n");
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

    fn image(version: &str, body: &[u8]) -> Vec<u8> {
        let mut v = vec![0u8; 0x120];
        v[0] = 0xe9;
        v[0x1c..0x20].copy_from_slice(&(0x100 + body.len() as u32).to_le_bytes());
        v[0x20..0x24].copy_from_slice(&0xabcd_5432u32.to_le_bytes());
        v[0x30..0x30 + version.len()].copy_from_slice(version.as_bytes());
        v[0x50..0x5a].copy_from_slice(b"nanoc6-ble");
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn tells_firmware_versions_apart() {
        let new = "0.2.0 (1a2b3c4)";
        assert!(firmware(&image(new, b""), new).contains("0.2.0 (1a2b3c4), up to date"));
        assert!(firmware(&image("0.2.0 (0000000)", b""), new).contains("would flash 0.2.0 (1a2b3c4)"));
        assert!(firmware(&image("0.1.0", b"x has not answered any report y"), new).contains("recovery fix     yes"));
        let old = image("0.1.0", b"something else");
        assert!(firmware(&old, new).contains("recovery fix     no"));
        assert!(firmware(&old[..old.len() - 1], new).contains("recovery fix     unknown"));
        assert!(firmware(&[0xff; 4096], new).contains("not the room scanner"));
        assert!(firmware(&[], new).contains("not the room scanner"));
    }

    #[test]
    fn erased_and_foreign_flash() {
        assert_eq!(describe(&[0xff; 4096]).matches("not saved").count(), 7);
        let foreign = describe(&[0x42; 4096]);
        assert!(foreign.contains("nothing;") && foreign.contains("doesn't recognize"));
        let mut idf = [0xff; 4096];
        idf[0] = 0xfe;
        assert!(describe(&idf).contains("left by other firmware"));
        // What --info says must match what the firmware does with such data.
        assert_eq!(settings::decode(&idf), Settings::default());
        assert_eq!(settings::decode(&[0x42; 4096]), Settings::default());
        assert!(describe(&[]).contains("nothing;"));
    }

    #[test]
    fn reads_the_older_room_record() {
        let mut rec = [0xff; 4096];
        let old = nanoc6_beacon_tests::room::encode("Office");
        rec[..old.len()].copy_from_slice(&old);
        assert!(describe(&rec).contains("room             Office\n"));
    }
}
