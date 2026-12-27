//! Saved signal marks: what every scanner hears of a phone in a room.
//!
//! The loudest scanner isn't always the one in the room: a doorway, a wall or
//! the way someone holds their phone can put the next room's ahead. The whole
//! set of readings says more. Someone marks a room as they walk in, the engine
//! averages what each scanner hears for the next [LISTEN_FOR], and the room can
//! be recognised by how close the readings are to its marks. That only decides
//! the room when a recording is tried that way (see
//! [super::tracker::Presence::decide_by_marks]).
//!
//! Only marked rooms are compared this way. While the loudest scanner's room
//! has no mark, the loudest one wins.

use std::{
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};

use arbitrator_api::room_key;
use arbitrator_core::room_marks::RoomMark;

/// How long the scanners are listened to after a mark. A NanoC6 can take 5 to
/// 10 s to report a phone it hardly hears.
pub const LISTEN_FOR: Duration = Duration::from_secs(15);
/// The reading that stands for "this scanner doesn't hear the phone".
const SILENT_DBM: f64 = -96.0;
/// Marks kept per room; the oldest makes way. A few, because the readings
/// differ from one end of a room to the other.
const PER_ROOM: usize = 5;
const MAX_ROOMS: usize = 32;
/// Fewer scanner reports than this in [LISTEN_FOR] say more about luck than
/// about the room.
const MIN_REPORTS: u32 = 4;

/// Readings by [room_key] of the scanner's room.
type Levels = HashMap<String, f64>;

#[derive(Debug, Clone)]
struct Mark {
    key: String,
    saved: RoomMark,
    levels: Levels,
}

/// Every saved mark, oldest first.
#[derive(Debug, Clone, Default)]
pub struct Marks(Vec<Mark>);

/// How well a room fits the readings now.
#[derive(Debug, Clone, PartialEq)]
pub struct Fit {
    pub room: String,
    /// How far off the closest mark is, in dB. 0 is a perfect match.
    pub off_db: f64,
}

static NONE: Marks = Marks(Vec::new());

impl Marks {
    /// The marks that decide the room: none unless `on`.
    pub fn deciding(&self, on: bool) -> &Marks {
        if on {
            self
        } else {
            &NONE
        }
    }

    pub fn new(saved: impl IntoIterator<Item = RoomMark>) -> Self {
        let mut out = Marks::default();
        for m in saved {
            out.add(m);
        }
        out
    }

    /// Add a mark. False when it says nothing, or there are too many rooms.
    pub fn add(&mut self, saved: RoomMark) -> bool {
        let key = room_key(&saved.room);
        let known = self.has(&saved.room);
        if key.is_empty() || saved.levels.is_empty() || (!known && self.rooms().len() >= MAX_ROOMS) {
            return false;
        }
        if self.0.iter().filter(|m| m.key == key).count() >= PER_ROOM {
            if let Some(i) = self.0.iter().position(|m| m.key == key) {
                self.0.remove(i);
            }
        }
        let levels = by_key(&saved.levels);
        self.0.push(Mark { key, saved, levels });
        true
    }

    /// Drop a room's marks. False when it had none.
    pub fn forget(&mut self, room: &str) -> bool {
        let (key, before) = (room_key(room), self.0.len());
        self.0.retain(|m| m.key != key);
        self.0.len() != before
    }

    /// Call the room what its scanner calls it from now on, so one room
    /// doesn't show up under two spellings.
    pub fn spell(&mut self, room: &str) {
        let key = room_key(room);
        for m in self.0.iter_mut().filter(|m| m.key == key) {
            m.saved.room = room.to_string();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn has(&self, room: &str) -> bool {
        let key = room_key(room);
        self.0.iter().any(|m| m.key == key)
    }

    pub fn saved(&self) -> Vec<RoomMark> {
        self.0.iter().map(|m| m.saved.clone()).collect()
    }

    /// Each marked room and how many marks it has, by name.
    pub fn rooms(&self) -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for m in &self.0 {
            *out.entry(m.saved.room.clone()).or_default() += 1;
        }
        out
    }

    /// Every marked room by how well it fits `heard`, best first.
    pub fn fits(&self, heard: &HashMap<String, f64>) -> Vec<Fit> {
        let heard = by_key(heard);
        let mut out: Vec<Fit> = Vec::new();
        for m in &self.0 {
            let off_db = distance(&heard, &m.levels);
            match out.iter_mut().find(|f| f.room == m.saved.room) {
                Some(f) => f.off_db = f.off_db.min(off_db),
                None => out.push(Fit { room: m.saved.room.clone(), off_db }),
            }
        }
        out.sort_by(|a, b| a.off_db.total_cmp(&b.off_db).then_with(|| a.room.cmp(&b.room)));
        out
    }

    /// How different two rooms' marks are at their closest, in dB. Nothing
    /// can fit one room better than another by more than this.
    pub fn apart(&self, a: &str, b: &str) -> f64 {
        let (a, b) = (room_key(a), room_key(b));
        let of = |key: String| self.0.iter().filter(move |m| m.key == key);
        of(a).flat_map(|x| of(b.clone()).map(move |y| distance(&x.levels, &y.levels))).fold(f64::INFINITY, f64::min)
    }
}

fn by_key<'a>(levels: impl IntoIterator<Item = (&'a String, &'a f64)>) -> Levels {
    levels.into_iter().map(|(s, r)| (room_key(s), r.max(SILENT_DBM))).collect()
}

/// How far apart two sets of readings are, in dB. A phone that is louder or
/// quieter for every scanner alike (another phone, or one in a pocket) counts
/// that difference once, not once per scanner.
fn distance(a: &Levels, b: &Levels) -> f64 {
    let both: Vec<f64> = a.iter().filter_map(|(s, x)| Some(x - b.get(s)?)).collect();
    let shift = if both.is_empty() { 0.0 } else { both.iter().sum::<f64>() / both.len() as f64 };
    let alone = |x: &Levels, y: &Levels| x.iter().filter(|(s, _)| !y.contains_key(*s)).map(|(_, r)| (r - SILENT_DBM).powi(2)).sum::<f64>();
    (both.iter().map(|d| (d - shift).powi(2)).sum::<f64>() + shift.powi(2) + alone(a, b) + alone(b, a)).sqrt()
}

/// A mark being made: what the scanners hear of one phone since the tap.
#[derive(Debug, Clone)]
pub struct Listening {
    pub room: String,
    since: Instant,
    heard: BTreeMap<String, (f64, u32)>,
}

impl Listening {
    pub fn new(room: String, now: Instant) -> Self {
        Listening { room, since: now, heard: BTreeMap::new() }
    }

    pub fn hear(&mut self, scanner: &str, rssi: f64, now: Instant) {
        if !self.done(now) {
            let (sum, n) = self.heard.entry(scanner.to_string()).or_default();
            *sum += rssi;
            *n += 1;
        }
    }

    pub fn done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= LISTEN_FOR
    }

    /// The averages, to a tenth of a dB. `None` when the scanners hardly heard
    /// the phone ([MIN_REPORTS]).
    pub fn finish(self) -> Option<RoomMark> {
        if self.heard.values().map(|(_, n)| n).sum::<u32>() < MIN_REPORTS {
            return None;
        }
        let levels: BTreeMap<String, f64> =
            self.heard.into_iter().map(|(s, (sum, n))| (s, (sum / n as f64 * 10.0).round() / 10.0)).collect();
        Some(RoomMark { room: self.room, levels })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(levels: &[(&str, f64)]) -> HashMap<String, f64> {
        levels.iter().map(|(s, r)| (s.to_string(), *r)).collect()
    }

    fn mark(room: &str, levels: &[(&str, f64)]) -> RoomMark {
        RoomMark { room: room.into(), levels: levels.iter().map(|(s, r)| (s.to_string(), *r)).collect() }
    }

    #[test]
    fn the_closest_set_wins_over_the_loudest_scanner() {
        // In the bedroom the View Room scanner is the louder one.
        let m = Marks::new([
            mark("Master Bedroom", &[("Master Bedroom", -66.0), ("View Room", -62.0)]),
            mark("View Room", &[("Master Bedroom", -84.0), ("View Room", -50.0)]),
        ]);
        let f = m.fits(&heard(&[("MasterBedroom", -67.0), ("View Room", -61.0)]));
        assert_eq!(f[0].room, "Master Bedroom");
        assert!(f[0].off_db < 3.0 && f[1].off_db > 12.0, "{f:?}");
    }

    #[test]
    fn a_quieter_phone_still_fits_and_silence_counts() {
        let m = Marks::new([
            mark("A", &[("A", -50.0), ("B", -70.0), ("C", -80.0)]),
            mark("B", &[("A", -62.0), ("B", -58.0)]),
        ]);
        let f = m.fits(&heard(&[("A", -58.0), ("B", -78.0), ("C", -88.0)]));
        assert_eq!(f[0].room, "A");
        assert!((f[0].off_db - 8.0).abs() < 1e-6, "one shift, counted once: {f:?}");
        assert_eq!(m.fits(&heard(&[("A", -61.0), ("B", -59.0)]))[0].room, "B");
    }

    #[test]
    fn keeps_the_newest_marks_of_each_room() {
        let mut m = Marks::default();
        assert!(!m.add(mark("A", &[])));
        for i in 0..7 {
            assert!(m.add(mark("A", &[("A", -50.0 - i as f64)])));
        }
        m.add(mark("B", &[("B", -50.0)]));
        assert_eq!(m.rooms(), BTreeMap::from([("A".into(), PER_ROOM), ("B".into(), 1)]));
        assert_eq!(m.saved()[0].levels["A"], -52.0);
        assert!(m.forget("a") && !m.forget("a"));
        assert_eq!(m.rooms().len(), 1);
    }

    #[test]
    fn listening_averages_and_stops() {
        let t0 = Instant::now();
        let mut l = Listening::new("A".into(), t0);
        l.hear("A", -50.0, t0);
        l.hear("A", -56.0, t0 + Duration::from_secs(5));
        assert_eq!(l.clone().finish(), None, "too little to go by");
        l.hear("A", -53.0, t0 + Duration::from_secs(6));
        l.hear("A", -53.0, t0 + Duration::from_secs(7));
        l.hear("A", -90.0, t0 + LISTEN_FOR);
        assert!(l.done(t0 + LISTEN_FOR));
        assert_eq!(l.finish(), Some(mark("A", &[("A", -53.0)])));
        assert_eq!(Listening::new("A".into(), t0).finish(), None);
    }
}
