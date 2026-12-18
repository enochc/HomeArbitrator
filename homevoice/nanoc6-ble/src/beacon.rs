//! HomeVoice beacon parsing and per-phone RSSI smoothing.
//!
//! Plain `core` only, so the same file runs in the firmware and in the host
//! tests under `beacon-tests/`. Behaviour matches `pi-ble/ble_scanner.py`:
//! every HomeVoice phone advertises an Apple iBeacon with the shared HomeVoice
//! UUID and its own `(major, minor)`, which MeatHandler knows as
//! `"{major:04x}-{minor:04x}"`.

/// Shared proximity UUID advertised by every HomeVoice app install
/// (`484f4d45-564f-4943-4500-000000000001`, "HOMEVOICE" in ASCII).
pub const HOMEVOICE_UUID: [u8; 16] = [
    0x48, 0x4f, 0x4d, 0x45, 0x56, 0x4f, 0x49, 0x43, 0x45, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
];

/// Bluetooth SIG company id for Apple, little-endian on the air.
const APPLE_COMPANY_ID: u16 = 0x004c;
/// AD type for manufacturer specific data.
const AD_MANUFACTURER: u8 = 0xff;

/// One phone, as `(major, minor)` from its iBeacon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeaconId {
    pub major: u16,
    pub minor: u16,
}

impl core::fmt::Display for BeaconId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:04x}-{:04x}", self.major, self.minor)
    }
}

/// Find a HomeVoice iBeacon in raw advertising data (a run of AD structures).
/// Returns `None` for anything else, including malformed data.
pub fn parse_homevoice(adv: &[u8]) -> Option<BeaconId> {
    let mut rest = adv;
    while let [len, tail @ ..] = rest {
        let len = *len as usize;
        if len == 0 || len > tail.len() {
            return None;
        }
        let (field, next) = tail.split_at(len);
        if let Some(id) = parse_manufacturer(field) {
            return Some(id);
        }
        rest = next;
    }
    None
}

/// `field` is one AD structure without its length byte: type, then data.
fn parse_manufacturer(field: &[u8]) -> Option<BeaconId> {
    // type, company (2), 0x02 0x15, uuid (16), major (2), minor (2), tx power (1)
    if field.len() < 26 || field[0] != AD_MANUFACTURER {
        return None;
    }
    if u16::from_le_bytes([field[1], field[2]]) != APPLE_COMPANY_ID {
        return None;
    }
    if field[3] != 0x02 || field[4] != 0x15 || field[5..21] != HOMEVOICE_UUID {
        return None;
    }
    Some(BeaconId {
        major: u16::from_be_bytes([field[21], field[22]]),
        minor: u16::from_be_bytes([field[23], field[24]]),
    })
}

#[derive(Clone, Copy, Debug)]
struct Slot {
    id: BeaconId,
    /// Smoothed RSSI since the last report, or `None` once it has been sent.
    pending: Option<f32>,
    last_heard_ms: u64,
    last_sent_ms: Option<u64>,
    /// Packets heard and best RSSI since the last summary.
    heard: u32,
    best: i8,
}

/// Fixed-size table of phones heard recently. When it is full, the phone heard
/// longest ago makes room, so stray beacons can never grow memory.
pub struct Tracker<const N: usize> {
    slots: [Option<Slot>; N],
}

impl<const N: usize> Default for Tracker<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Tracker<N> {
    pub const fn new() -> Self {
        Self { slots: [None; N] }
    }

    /// Record one advertisement. Readings between reports are smoothed 50/50,
    /// as the Pi scanner does, and the server smooths again across reports.
    pub fn record(&mut self, id: BeaconId, rssi: i8, now_ms: u64) {
        let idx = match self.slots.iter().position(|s| matches!(s, Some(s) if s.id == id)) {
            Some(i) => i,
            None => {
                let free = self.slots.iter().position(Option::is_none);
                let i = free.unwrap_or_else(|| {
                    // Full: reuse the slot heard longest ago.
                    let mut oldest = 0;
                    for (i, s) in self.slots.iter().enumerate() {
                        if let (Some(s), Some(o)) = (s, &self.slots[oldest])
                            && s.last_heard_ms < o.last_heard_ms
                        {
                            oldest = i;
                        }
                    }
                    oldest
                });
                self.slots[i] = Some(Slot {
                    id,
                    pending: None,
                    last_heard_ms: now_ms,
                    last_sent_ms: None,
                    heard: 0,
                    best: i8::MIN,
                });
                i
            }
        };
        let Some(slot) = self.slots[idx].as_mut() else { return };
        let r = rssi as f32;
        slot.pending = Some(match slot.pending {
            Some(prev) => prev * 0.5 + r * 0.5,
            None => r,
        });
        slot.last_heard_ms = now_ms;
        slot.heard = slot.heard.saturating_add(1);
        slot.best = slot.best.max(rssi);
    }

    /// Readings that are due: heard since the last report, and at least
    /// `interval_ms` after it. Each is cleared as it is returned.
    pub fn take_due(&mut self, now_ms: u64, interval_ms: u64, out: &mut [(BeaconId, f32)]) -> usize {
        let mut n = 0;
        for slot in self.slots.iter_mut().flatten() {
            if n == out.len() {
                break;
            }
            let due = slot.last_sent_ms.is_none_or(|t| now_ms.saturating_sub(t) >= interval_ms);
            if let (true, Some(rssi)) = (due, slot.pending) {
                out[n] = (slot.id, rssi);
                n += 1;
                slot.pending = None;
                slot.last_sent_ms = Some(now_ms);
            }
        }
        n
    }

    /// Per-phone `(id, packets heard, best RSSI)` since the last call, then
    /// reset those counters. For the once-a-minute log line.
    pub fn summary(&mut self, mut each: impl FnMut(BeaconId, u32, i8)) {
        for slot in self.slots.iter_mut().flatten() {
            if slot.heard > 0 {
                each(slot.id, slot.heard, slot.best);
            }
            slot.heard = 0;
            slot.best = i8::MIN;
        }
    }
}

/// Write `s` as the inside of a JSON string (quotes and control characters
/// escaped). Room names come from the build, but they are typed by people.
pub fn write_json_str(out: &mut impl core::fmt::Write, s: &str) -> core::fmt::Result {
    for c in s.chars() {
        match c {
            '"' => out.write_str("\\\"")?,
            '\\' => out.write_str("\\\\")?,
            c if (c as u32) < 0x20 => write!(out, "\\u{:04x}", c as u32)?,
            c => out.write_char(c)?,
        }
    }
    Ok(())
}
