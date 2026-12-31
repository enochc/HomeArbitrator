//! Notices a room scanner that stopped reporting, or that keeps dropping out.
//!
//! A scanner reports only while it hears a phone, so silence by itself says
//! nothing: maybe nobody is near. What does say something is the other
//! scanners. This learns how often each scanner hears a phone well while the
//! two others that hear it best do so at a given loudness, as they would from
//! one spot in the house. When a scanner that practically always hears a phone
//! there says nothing for [SILENT_AFTER], something is wrong with it. That
//! needs no word from the scanner, no timer and no extra traffic.
//!
//! It can't tell while no other scanner hears a phone (nobody home, or none
//! of them getting through), nor before a phone has spent [LEARNED] in a spot.
//! A phone lying still sends little, and a scanner a few rooms away can miss
//! it for 5 minutes on an ordinary evening, so only one that hears the phone
//! at [WELL] or better there is expected to.
//!
//! Saved in the `rules` table, so a scanner that was already dead when the
//! server started is still missed: per scanner and combination of readings,
//! two counts. Not whose phone it was, nor when.
//!
//! Nothing here knows about scanner hardware: a scanner is its room name.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

use arbitrator_api::ScannerTrouble;
use arbitrator_core::house;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;

const RULE: &str = "scanner_health";
/// What is compared at a time: who heard one phone in this long.
const SLOT: Duration = Duration::from_secs(120);
/// Reports of a phone in a slot for another scanner's reading to count.
const STEADY: u32 = 2;
/// The average reading (dBm) from which a scanner hears a phone well.
const WELL: f64 = -85.0;
/// Slots needed at a combination of readings before it counts.
const LEARNED: u32 = 40;
/// A scanner is expected where it heard at least this share of phones well.
const ALWAYS: f64 = 0.98;
/// Expected slots in a row without a word before a scanner counts as silent
/// (12 minutes).
const SILENT_AFTER: u32 = 6;
/// This many is a dropout once the scanner is back (6 minutes). Fewer happens
/// to a healthy one, and is learned from instead.
const DROPOUT: u32 = 3;
/// This many dropouts within [UNSTEADY_IN] make a scanner unsteady.
const UNSTEADY_AFTER: usize = 3;
const UNSTEADY_IN: Duration = Duration::from_secs(2 * 3600);
/// Counts are halved at this many slots, so a scanner that hears less than it
/// used to (a still phone, another place) is soon not expected any more.
const MAX_SLOTS: u32 = 200;
const MAX_SCANNERS: usize = 32;
const MAX_PHONES: usize = 64;
/// Combinations of readings kept per scanner.
const MAX_SPOTS: usize = 64;
/// How often what was learned is saved.
const SAVE_EVERY: Duration = Duration::from_secs(3600);

/// Slots in which a scanner heard a phone well, out of all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
struct Shared(u32, u32);

impl Shared {
    fn add(&mut self, heard: bool) {
        self.0 += heard as u32;
        self.1 += 1;
        if self.1 >= MAX_SLOTS {
            self.0 /= 2;
            self.1 /= 2;
        }
    }

    fn always(self) -> bool {
        self.1 >= LEARNED && self.0 as f64 >= ALWAYS * self.1 as f64
    }
}

/// How the two other scanners that hear a phone best hear it, loudest first:
/// room and dBm in steps of 10. Stands for a spot in the house.
type Spot = Vec<(String, i32)>;

#[derive(Debug, Default)]
struct Scanner {
    /// How often it hears a phone well, by spot.
    spots: HashMap<Spot, Shared>,
    last: Option<Instant>,
    /// Expected slots since its last report, and when the last one ended.
    missed: u32,
    missed_at: Option<Instant>,
    /// Those slots' spots while there are few: a short silence is normal, and
    /// is learned from once it is over.
    pending: Vec<Spot>,
    /// When it came back from a dropout, oldest first.
    dropouts: Vec<Instant>,
}

impl Scanner {
    fn expected(&self, spot: &Spot) -> bool {
        self.spots.get(spot).is_some_and(|s| s.always())
    }

    fn learn(&mut self, spot: Spot, heard: bool) {
        if !self.spots.contains_key(&spot) && self.spots.len() >= MAX_SPOTS {
            if let Some(least) = self.spots.iter().min_by_key(|(_, s)| s.1).map(|(k, _)| k.clone()) {
                self.spots.remove(&least);
            }
        }
        self.spots.entry(spot).or_default().add(heard);
    }

    fn drops(&self, now: Instant) -> usize {
        self.dropouts.iter().filter(|t| now.saturating_duration_since(**t) < UNSTEADY_IN).count()
    }

    /// Silent, or else unsteady with this many dropouts.
    fn trouble(&self, now: Instant) -> Option<(bool, u32)> {
        let drops = self.drops(now);
        let silent = self.missed >= SILENT_AFTER;
        (silent || drops >= UNSTEADY_AFTER).then_some((silent, drops as u32))
    }
}

/// Who heard one phone since `from`, and when the last report in this slot arrived.
#[derive(Debug)]
struct Slot {
    from: Instant,
    last: Instant,
    /// Per scanner: the sum of its readings (dBm), and how many.
    heard: HashMap<String, (f64, u32)>,
}

#[derive(Debug, Default)]
struct Inner {
    scanners: BTreeMap<String, Scanner>,
    phones: HashMap<String, Slot>,
    /// What was wrong last time: room and whether it is silent.
    known: Vec<(String, bool)>,
    unsaved: bool,
    saved_at: Option<Instant>,
}

#[derive(Debug, Default)]
pub struct Health(Mutex<Inner>);

/// What the caller has to do after a report.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    /// Something else is wrong than before: tell the apps.
    pub changed: bool,
    pub save: bool,
}

/// As saved, by scanner.
type Saved = BTreeMap<String, Vec<(Spot, Shared)>>;

impl Health {
    pub fn load(conn: &Connection) -> rusqlite::Result<Self> {
        let saved: Saved = house::get_rule(conn, RULE)?
            .and_then(|v| serde_json::from_value(v["scanners"].clone()).ok())
            .unwrap_or_default();
        let scanners = saved
            .into_iter()
            .take(MAX_SCANNERS)
            .map(|(room, spots)| (room, Scanner { spots: spots.into_iter().take(MAX_SPOTS).collect(), ..Default::default() }))
            .collect();
        Ok(Health(Mutex::new(Inner { scanners, ..Default::default() })))
    }

    pub fn save(&self, conn: &Connection, now: i64) -> rusqlite::Result<()> {
        let out: Saved = self
            .inner()
            .scanners
            .iter()
            .map(|(room, s)| (room.clone(), s.spots.iter().map(|(k, v)| (k.clone(), *v)).collect()))
            .collect();
        house::set_rule(conn, RULE, RULE, &json!({ "scanners": out }), now)
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The scanner in `room` heard `beacon` at `dbm`.
    pub fn heard_at(&self, room: &str, beacon: &str, dbm: f64, now: Instant) -> Outcome {
        let st = &mut *self.inner();
        // First what the last slot says, while this scanner still counts as
        // silent in it.
        if let Some(slot) = st.phones.remove(beacon) {
            if now.saturating_duration_since(slot.from) < SLOT {
                st.phones.insert(beacon.to_string(), slot);
            } else {
                st.close(slot, now);
            }
        }
        if st.scanners.contains_key(room) || st.scanners.len() < MAX_SCANNERS {
            let s = st.scanners.entry(room.to_string()).or_default();
            s.last = Some(now);
            let missed = std::mem::take(&mut s.missed);
            let pending = std::mem::take(&mut s.pending);
            if missed >= DROPOUT {
                s.dropouts.retain(|t| now.saturating_duration_since(*t) < UNSTEADY_IN);
                s.dropouts.push(now);
            } else {
                pending.into_iter().for_each(|spot| s.learn(spot, false));
            }
        }
        if !st.phones.contains_key(beacon) && st.phones.len() >= MAX_PHONES {
            st.phones.retain(|_, p| now.saturating_duration_since(p.from) < SLOT);
        }
        if st.phones.contains_key(beacon) || st.phones.len() < MAX_PHONES {
            let slot = st.phones.entry(beacon.to_string()).or_insert_with(|| Slot { from: now, last: now, heard: HashMap::new() });
            slot.last = now;
            if slot.heard.contains_key(room) || slot.heard.len() < MAX_SCANNERS {
                let h = slot.heard.entry(room.to_string()).or_default();
                h.0 += dbm;
                h.1 += 1;
            }
        }
        st.outcome(now)
    }

    /// What is wrong now, by room name.
    pub fn troubles_at(&self, now: Instant) -> Vec<ScannerTrouble> {
        let st = self.inner();
        st.scanners
            .iter()
            .filter_map(|(room, s)| {
                let (silent, dropouts) = s.trouble(now)?;
                let last_report_s = s.last.map(|t| now.saturating_duration_since(t).as_secs());
                Some(ScannerTrouble { room: room.clone(), silent, dropouts, last_report_s })
            })
            .collect()
    }

    /// Someone knows about it: the scanner is forgotten, and learned again
    /// from ordinary use once it reports. False when nothing was wrong there.
    pub fn dismiss_at(&self, room: &str, now: Instant) -> bool {
        let st = &mut *self.inner();
        if st.scanners.get(room).and_then(|s| s.trouble(now)).is_none() {
            return false;
        }
        st.scanners.remove(room);
        st.known = st.wrong(now);
        true
    }
}

impl Inner {
    fn wrong(&self, now: Instant) -> Vec<(String, bool)> {
        self.scanners.iter().filter_map(|(room, s)| Some((room.clone(), s.trouble(now)?.0))).collect()
    }

    fn outcome(&mut self, now: Instant) -> Outcome {
        let wrong = self.wrong(now);
        let changed = wrong != self.known;
        self.known = wrong;
        let due = self.saved_at.is_none_or(|t| now.saturating_duration_since(t) >= SAVE_EVERY);
        let save = self.unsaved && (due || changed);
        if save {
            self.unsaved = false;
            self.saved_at = Some(now);
        }
        Outcome { changed, save }
    }

    /// Learn from a slot that is over, and count who was missing in it.
    fn close(&mut self, slot: Slot, now: Instant) {
        // Ignore truncated departure slots or slots that ended long ago so
        // leaving the house never scores absent scanners as missed.
        if slot.last.saturating_duration_since(slot.from) < SLOT / 2 || now.saturating_duration_since(slot.from) > SLOT * 2 {
            return;
        }
        let mut readings: Vec<(&String, f64)> =
            slot.heard.iter().filter(|(_, (_, n))| *n >= STEADY).map(|(room, (sum, n))| (room, sum / *n as f64)).collect();
        readings.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (room, s) in &mut self.scanners {
            let spot: Spot = readings
                .iter()
                .filter(|(r, _)| *r != room)
                .take(2)
                .map(|(r, dbm)| (r.to_string(), (dbm / 10.0).round() as i32 * 10))
                .collect();
            if spot.is_empty() {
                continue;
            }
            self.unsaved = true;
            // It works if it heard any phone at all since then.
            let alive = s.last.is_some_and(|t| t >= slot.from);
            if alive || !s.expected(&spot) {
                s.learn(spot, slot.heard.get(room).is_some_and(|(sum, n)| sum / *n as f64 >= WELL));
                continue;
            }
            // Two phones at the same time are one missed slot.
            if s.missed_at.is_some_and(|t| now.saturating_duration_since(t) < SLOT) {
                continue;
            }
            s.missed += 1;
            s.missed_at = Some(now);
            if s.missed < DROPOUT {
                s.pending.push(spot);
            } else {
                s.pending.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A phone lying in a house with these scanners, heard every 2 s.
    struct House {
        health: Health,
        now: Instant,
        /// Outcomes with `changed` set.
        news: usize,
    }

    impl House {
        fn new() -> Self {
            House { health: Health::default(), now: Instant::now(), news: 0 }
        }

        fn minutes(&mut self, n: u64, scanners: &[(&str, f64)]) -> &mut Self {
            for _ in 0..n * 30 {
                self.now += Duration::from_secs(2);
                for (room, dbm) in scanners {
                    self.news += self.health.heard_at(room, "1-2", *dbm, self.now).changed as usize;
                }
            }
            self
        }

        fn wrong(&self) -> Vec<(String, bool)> {
            self.health.troubles_at(self.now).into_iter().map(|t| (t.room, t.silent)).collect()
        }
    }

    const NIGHT: &[(&str, f64)] = &[("Bedroom", -55.0), ("View Room", -78.0)];

    #[test]
    fn a_scanner_that_dies_beside_the_phone_is_missed() {
        let mut h = House::new();
        h.minutes(120, NIGHT);
        assert!(h.wrong().is_empty());
        h.minutes(8, &NIGHT[1..]);
        assert!(h.wrong().is_empty(), "not yet");
        h.minutes(8, &NIGHT[1..]);
        assert_eq!(h.wrong(), [("Bedroom".to_string(), true)]);
        let t = h.health.troubles_at(h.now).remove(0);
        assert!((700..1000).contains(&t.last_report_s.unwrap()));
        assert_eq!(h.news, 1, "told once");
        h.minutes(3, NIGHT);
        assert!(h.wrong().is_empty(), "over as soon as it reports");
        assert_eq!(h.news, 2);
    }

    #[test]
    fn a_scanner_that_is_only_out_of_reach_is_fine() {
        let mut h = House::new();
        h.minutes(120, NIGHT);
        // Down in the office, the View Room hears the phone faintly or not.
        h.minutes(300, &[("Office", -50.0), ("View Room", -91.0)]);
        h.minutes(300, &[("Office", -50.0)]);
        assert!(h.wrong().is_empty());
        // Nobody home for a day.
        h.now += Duration::from_secs(86_400);
        h.minutes(2, NIGHT);
        assert!(h.wrong().is_empty());
        assert_eq!(h.news, 0);
    }

    #[test]
    fn another_spot_that_sounds_alike_to_one_scanner_is_told_apart() {
        let mut h = House::new();
        h.minutes(120, NIGHT);
        // The View Room is as loud here, but the Family Room hears it best.
        h.minutes(300, &[("View Room", -78.0), ("Family Room", -60.0)]);
        assert!(h.wrong().is_empty());
        assert_eq!(h.news, 0);
    }

    /// An ordinary evening as measured: the office scanner, two floors away,
    /// hears the still phone faintly, and nothing for minutes on end.
    #[test]
    fn a_far_scanner_that_misses_a_still_phone_is_fine() {
        let mut h = House::new();
        let near = [("Bedroom", -60.0), ("View Room", -75.0)];
        let all = [near[0], near[1], ("Office", -88.0)];
        h.minutes(200, &all);
        for _ in 0..40 {
            h.minutes(3, &all).minutes(5, &near).minutes(2, &all).minutes(3, &near);
        }
        h.minutes(60, &near);
        assert!(h.wrong().is_empty());
        assert_eq!(h.news, 0);
    }

    #[test]
    fn a_scanner_that_keeps_dropping_out_is_unsteady() {
        let mut h = House::new();
        h.minutes(120, NIGHT);
        for n in 1..=3 {
            assert!(h.wrong().is_empty(), "dropout {n}");
            h.minutes(7, &NIGHT[1..]).minutes(10, NIGHT);
        }
        assert_eq!(h.wrong(), [("Bedroom".to_string(), false)]);
        assert_eq!(h.health.troubles_at(h.now)[0].dropouts, 3);
        h.minutes(125, NIGHT);
        assert!(h.wrong().is_empty(), "steady for two hours");
    }

    #[test]
    fn a_few_missed_minutes_now_and_then_are_normal() {
        let mut h = House::new();
        h.minutes(120, NIGHT);
        for _ in 0..20 {
            h.minutes(3, &NIGHT[1..]).minutes(30, NIGHT);
        }
        assert!(h.wrong().is_empty());
        assert_eq!(h.news, 0);
    }

    #[test]
    fn it_is_still_missed_after_a_restart() {
        let c = arbitrator_core::db::open_in_memory().unwrap();
        let mut h = House::new();
        h.minutes(120, NIGHT);
        h.health.save(&c, 1).unwrap();
        let mut h = House { health: Health::load(&c).unwrap(), now: Instant::now(), news: 0 };
        h.minutes(16, &NIGHT[1..]);
        assert_eq!(h.wrong(), [("Bedroom".to_string(), true)]);
        assert_eq!(h.health.troubles_at(h.now)[0].last_report_s, None);
    }

    #[test]
    fn a_dismissed_scanner_stays_quiet_until_it_is_back_and_learned() {
        let mut h = House::new();
        h.minutes(120, NIGHT).minutes(16, &NIGHT[1..]);
        assert!(!h.health.dismiss_at("View Room", h.now), "nothing wrong there");
        assert!(h.health.dismiss_at("Bedroom", h.now));
        h.minutes(600, &NIGHT[1..]);
        assert!(h.wrong().is_empty());
        h.minutes(120, NIGHT).minutes(16, &NIGHT[1..]);
        assert_eq!(h.wrong(), [("Bedroom".to_string(), true)]);
    }

    #[test]
    fn what_was_learned_is_saved_hourly() {
        let mut h = House::new();
        let mut saves = 0;
        for _ in 0..4 * 1800 {
            h.now += Duration::from_secs(2);
            for (room, dbm) in NIGHT {
                saves += h.health.heard_at(room, "1-2", *dbm, h.now).save as usize;
            }
        }
        assert!((3..=5).contains(&saves), "{saves} saves in 4 hours");
    }

    #[test]
    fn truncated_departure_slot_does_not_count_as_missed() {
        let mut h = House::new();
        h.minutes(120, NIGHT);
        // Phone is heard briefly for 4 seconds by View Room, then leaves for hours.
        for _ in 0..3 {
            h.now += Duration::from_secs(2);
            h.health.heard_at("View Room", "1-2", -62.0, h.now);
        }
        h.now += Duration::from_secs(3600);
        h.health.heard_at("View Room", "1-2", -62.0, h.now);
        assert!(h.wrong().is_empty(), "a 4-second departure slot must not penalize silent scanners");
        assert_eq!(h.health.inner().scanners["Bedroom"].missed, 0);
    }
}
