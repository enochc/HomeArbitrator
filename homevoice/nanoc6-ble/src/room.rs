//! The scanner's room name: validation and the small record kept in flash.
//!
//! Plain `core` only, tested on the host in `beacon-tests/`.

/// Longest room name accepted, matching `pi-ble/ble-set-room.sh`.
pub const MAX_ROOM_LEN: usize = 60;

/// Record layout at the start of the NVS partition: magic, length, name bytes,
/// zero padding to a whole number of 4-byte words.
const MAGIC: [u8; 4] = *b"HVR1";
pub const RECORD_LEN: usize = 4 + 1 + MAX_ROOM_LEN + 3; // 68, a multiple of 4

pub type RoomName = heapless::String<MAX_ROOM_LEN>;

/// Same rule as the Pi script: letters, digits, spaces, `'`, `.` and `-`,
/// starting with a letter or digit, up to 60 characters. Keeps names that HA
/// and the voice assistant can say back. Returns the trimmed name.
pub fn validate(raw: &str) -> Option<RoomName> {
    let name = raw.trim();
    let mut chars = name.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '\'' | '.' | '-')) {
        return None;
    }
    RoomName::try_from(name).ok()
}

/// Encode `room` as a flash record. An empty name means "cleared". Only the
/// host tests write this older format now (to check it still reads).
#[allow(dead_code, reason = "used by the host tests in beacon-tests")]
pub fn encode(room: &str) -> [u8; RECORD_LEN] {
    let mut rec = [0u8; RECORD_LEN];
    let bytes = &room.as_bytes()[..room.len().min(MAX_ROOM_LEN)];
    rec[..4].copy_from_slice(&MAGIC);
    rec[4] = bytes.len() as u8;
    rec[5..5 + bytes.len()].copy_from_slice(bytes);
    rec
}

/// Decode a flash record. Erased flash, a cleared record, or anything that
/// fails validation reads as `None`.
pub fn decode(rec: &[u8]) -> Option<RoomName> {
    if rec.len() < RECORD_LEN || rec[..4] != MAGIC {
        return None;
    }
    let len = rec[4] as usize;
    if len == 0 || len > MAX_ROOM_LEN {
        return None;
    }
    validate(core::str::from_utf8(&rec[5..5 + len]).ok()?)
}
