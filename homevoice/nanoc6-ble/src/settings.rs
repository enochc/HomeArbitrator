//! Settings that can be changed over Wi-Fi without a reflash, and the record
//! that keeps them in flash.
//!
//! Every setting starts from the value built in from `nanoc6.env`. A value
//! saved here replaces it; saving an empty value goes back to the built-in one.
//!
//! Plain `core` only, tested on the host in `beacon-tests/`.

use crate::room::{self, RoomName};

pub type Url = heapless::String<96>;
pub type Token = heapless::String<96>;
pub type Ssid = heapless::String<32>;
pub type Password = heapless::String<64>;

/// Saved values. `None` means "use the built-in one".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub room: Option<RoomName>,
    pub meathandler_url: Option<Url>,
    pub token: Option<Token>,
    pub rssi_offset: Option<f32>,
    pub wifi_ssid: Option<Ssid>,
    pub wifi_password: Option<Password>,
    /// Whether the blue LED blinks on each report.
    pub led: Option<bool>,
}

/// Record layout at the start of the NVS partition: magic, then one entry per
/// saved value (key byte, length byte, bytes), then `END`, zero padded to a
/// whole number of 4-byte words. Older firmware kept only the room, in the
/// `room` module's record; [`decode`] still reads that.
const MAGIC: [u8; 4] = *b"HVS1";
const END: u8 = 0xff;
pub const RECORD_LEN: usize = 512;

const K_ROOM: u8 = 1;
const K_URL: u8 = 2;
const K_TOKEN: u8 = 3;
const K_OFFSET: u8 = 4;
const K_SSID: u8 = 5;
const K_PASSWORD: u8 = 6;
const K_LED: u8 = 7;

pub fn encode(s: &Settings) -> [u8; RECORD_LEN] {
    let mut rec = [0u8; RECORD_LEN];
    rec[..4].copy_from_slice(&MAGIC);
    let mut at = 4;
    let mut put = |key: u8, v: &str| {
        let b = v.as_bytes();
        // Fields are bounded well below the record's size, so this always fits.
        rec[at] = key;
        rec[at + 1] = b.len() as u8;
        rec[at + 2..at + 2 + b.len()].copy_from_slice(b);
        at += 2 + b.len();
    };
    if let Some(v) = &s.room {
        put(K_ROOM, v);
    }
    if let Some(v) = &s.meathandler_url {
        put(K_URL, v);
    }
    if let Some(v) = &s.token {
        put(K_TOKEN, v);
    }
    let mut offset: heapless::String<16> = heapless::String::new();
    if let Some(v) = s.rssi_offset {
        let _ = core::fmt::Write::write_fmt(&mut offset, format_args!("{v}"));
        put(K_OFFSET, &offset);
    }
    if let Some(v) = &s.wifi_ssid {
        put(K_SSID, v);
    }
    if let Some(v) = &s.wifi_password {
        put(K_PASSWORD, v);
    }
    if let Some(v) = s.led {
        put(K_LED, on_off(v));
    }
    rec[at] = END;
    rec
}

/// Read a record. Erased flash reads as no saved values; an older room-only
/// record reads as just the room. Entries that no longer validate are dropped.
pub fn decode(rec: &[u8]) -> Settings {
    let mut s = Settings::default();
    if rec.len() < RECORD_LEN || rec[..4] != MAGIC {
        s.room = room::decode(rec);
        return s;
    }
    let mut at = 4;
    while at + 2 <= rec.len() && rec[at] != END {
        let (key, len) = (rec[at], rec[at + 1] as usize);
        let Some(bytes) = rec.get(at + 2..at + 2 + len) else { break };
        at += 2 + len;
        let Ok(v) = core::str::from_utf8(bytes) else { continue };
        let _ = apply(&mut s, key_name(key), v);
    }
    s
}

fn key_name(k: u8) -> &'static str {
    match k {
        K_ROOM => "room",
        K_URL => "meathandler_url",
        K_TOKEN => "token",
        K_OFFSET => "rssi_offset",
        K_SSID => "wifi_ssid",
        K_PASSWORD => "wifi_password",
        K_LED => "led",
        _ => "",
    }
}

/// Why a change was refused, as a machine code for the JSON answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalid {
    UnknownKey,
    Room,
    Url,
    Token,
    Offset,
    Ssid,
    Password,
    Led,
}

impl Invalid {
    pub fn code(self) -> &'static str {
        match self {
            Invalid::UnknownKey => "unknown_setting",
            Invalid::Room => "invalid_room",
            Invalid::Url => "invalid_meathandler_url",
            Invalid::Token => "invalid_token",
            Invalid::Offset => "invalid_rssi_offset",
            Invalid::Ssid => "invalid_wifi_ssid",
            Invalid::Password => "invalid_wifi_password",
            Invalid::Led => "invalid_led",
        }
    }
}

/// Set one value by name. An empty value clears it (back to the built-in one).
pub fn apply(s: &mut Settings, key: &str, raw: &str) -> Result<(), Invalid> {
    let v = raw.trim();
    let clear = v.is_empty();
    match key {
        "room" => s.room = if clear { None } else { Some(room::validate(v).ok_or(Invalid::Room)?) },
        "meathandler_url" => s.meathandler_url = if clear { None } else { Some(valid_url(v).ok_or(Invalid::Url)?) },
        "token" => {
            s.token = if clear {
                None
            } else {
                let ok = v.bytes().all(|b| b.is_ascii_graphic());
                Some(Token::try_from(v).ok().filter(|_| ok).ok_or(Invalid::Token)?)
            }
        }
        "rssi_offset" => {
            s.rssi_offset = if clear {
                None
            } else {
                let o: f32 = v.parse().map_err(|_| Invalid::Offset)?;
                if !(-40.0..=40.0).contains(&o) {
                    return Err(Invalid::Offset);
                }
                Some(o)
            }
        }
        "wifi_ssid" => s.wifi_ssid = if clear { None } else { Some(Ssid::try_from(v).map_err(|_| Invalid::Ssid)?) },
        "wifi_password" => {
            // Not trimmed: a password may start or end with a space.
            s.wifi_password = if raw.is_empty() {
                None
            } else if (8..=63).contains(&raw.len()) {
                Some(Password::try_from(raw).map_err(|_| Invalid::Password)?)
            } else {
                return Err(Invalid::Password);
            }
        }
        "led" => {
            s.led = match v {
                "" => None,
                "on" => Some(true),
                "off" => Some(false),
                _ => return Err(Invalid::Led),
            }
        }
        _ => return Err(Invalid::UnknownKey),
    }
    Ok(())
}

/// What the server last said about the LED, in its answer to a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerLed {
    /// No answer since this board started.
    Unheard,
    /// It answered, and nobody chose: the board's own setting counts.
    NoChoice,
    Set(bool),
}

/// Whether to light the LED. It stays dark until the server has answered
/// once, so a board that restarts at night doesn't blink before it knows.
pub fn led_on(server: ServerLed, saved: Option<bool>) -> bool {
    match server {
        ServerLed::Unheard => false,
        ServerLed::NoChoice => saved.unwrap_or(true),
        ServerLed::Set(on) => on,
    }
}

/// The LED choice in the start of a report's JSON answer. Quotes inside names
/// are escaped there, so only the real field matches.
pub fn led_in_reply(body: &[u8]) -> ServerLed {
    const KEY: &[u8] = b"\"led\":";
    let Some(at) = body.windows(KEY.len()).position(|w| w == KEY) else { return ServerLed::NoChoice };
    let value = body[at + KEY.len()..].trim_ascii_start();
    if value.starts_with(b"true") {
        ServerLed::Set(true)
    } else if value.starts_with(b"false") {
        ServerLed::Set(false)
    } else {
        ServerLed::NoChoice
    }
}

/// How an on/off setting is written, in requests, answers and the record.
pub fn on_off(v: bool) -> &'static str {
    if v { "on" } else { "off" }
}

/// `http://host[:port]`, no path, no https (the firmware speaks plain HTTP).
pub fn valid_url(v: &str) -> Option<Url> {
    let host = v.strip_prefix("http://")?.trim_end_matches('/');
    if host.is_empty() || host.contains('/') || !host.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let mut u = Url::new();
    u.push_str("http://").ok()?;
    u.push_str(host).ok()?;
    Some(u)
}

/// Apply a `PUT /settings` body: one `key=value` per line. All or nothing:
/// the first bad line refuses the whole change. Returns which groups changed.
pub fn apply_body(s: &mut Settings, body: &str) -> Result<Changed, Invalid> {
    let mut next = s.clone();
    let mut changed = Changed::default();
    for line in body.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or(Invalid::UnknownKey)?;
        let key = key.trim();
        apply(&mut next, key, value)?;
        if key.starts_with("wifi_") {
            changed.wifi = true;
        } else {
            changed.other = true;
        }
    }
    *s = next;
    Ok(changed)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Changed {
    /// Wi-Fi settings: these need a restart to take effect.
    pub wifi: bool,
    /// Everything else, used from the next report.
    pub other: bool,
}
