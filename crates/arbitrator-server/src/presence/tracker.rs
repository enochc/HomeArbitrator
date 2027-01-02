//! The room presence engine: which room each phone is in, from what the BLE
//! room scanners hear. Moved here from MeatHandler, which built it first.
//!
//! Every phone running the app broadcasts the shared iBeacon UUID with its
//! own `(major, minor)` ID (`beacon`, e.g. `"7a3f-19b2"`). Scanners report
//! every such beacon they hear, with its signal strength.
//!
//! Nightstand rule: once a person enters a room, they stay in that room
//! until another room's scanner hears them, Home Assistant's `person.*`
//! entity says they left home, or their phone reports leaving home Wi-Fi.
//!
//! Motion gate: the phone reports whether it is moving (steps or significant
//! motion). "Still" is a hint, as step sensors miss a short walk or even a
//! flight of stairs: a room on the same floor then needs a clearer, longer lead
//! ([STILL_DB], [STILL_FOR]), so small signal swings between two nearby
//! scanners can't flip it back and forth, and other floors need the stairs.
//! Once it has said so for [STILL_SURE] without a break, it is believed.
//! While it is moving, the usual quick switch applies. A phone that never
//! reports motion keeps the plain signal strength behaviour.
//!
//! Shortest stay: a room is kept for at least [MIN_STAY], so walking past or
//! between two scanners can't flip rooms (and their lights) back and forth. A
//! room that is still louder when that time is up is taken then.
//!
//! For [SETTLE_FOR] after a walk it still counts as moving: people stop just
//! inside a room, and its signal only settles after that.
//!
//! Floor gate: phones with a barometer also report how far they have climbed
//! (`climb_m`) since they started walking. With each room's floor known (the
//! rooms and floors in the database), a walking phone that hasn't taken the
//! stairs only moves between rooms on its floor, and one that has only moves
//! to a room on another floor: above it after climbing, below it after going
//! down, when the floors' levels are known. The climb also has to be enough
//! for the number of floors: one flight never skips the floor in between.
//! Each floor's height to the next comes from the database (measured with a
//! phone's barometer, or typed in); a floor without one counts as [STOREY_M].
//! Stairs still count when the "still" report is what tells of them, and they
//! change the room once the climb has lasted [FLIGHT_FOR]: to the only one with a scanner on the new floor even
//! before that scanner hears the phone, else to the one heard best. A phone no
//! scanner has heard for [OUT_OF_EARSHOT] may be out, where hills look like
//! stairs, so its room then waits for a scanner.
//!
//! Air pressure also moves without stairs: a phone picked up or squeezed can
//! look like one. So the phone says when it counted no steps on a climb, and
//! again when it is back at the height from before it. That puts it back on the
//! floor it was on ([Presence::height_back_at]).
//!
//! After a restart a saved phone's motion is unknown until it next reports.
//! Until then a room needs a clear, lasting lead ([UNSURE_DB], [UNSURE_FOR]).
//!
//! Neither gate can trap a phone in the wrong room: a room that beats the
//! current one by [OVERRIDE_DB] (or is heard while the current room isn't) for
//! [OVERRIDE_FOR] ([OVERRIDE_NEAR_FOR] on the same floor, [OVERRIDE_SKIP_FOR]
//! when that skips a floor) wins anyway, and [Presence::set_room_at] ("I'm here") sets
//! the room by hand and restarts the stairs count from there.
//!
//! The scanners themselves also show a phone being carried: what they hear
//! together changes by more than noise ([SHIFT_SIGMA]). Then a room on the same
//! floor changes as if walking, whatever the phone says.
//!
//! An edge set by hand (see [edges](super::edges)) adds dB to one of two rooms on
//! the same floor when they are compared, in every lead above.
//!
//! Marks (see [marks]) are the answers to compare with on a recorded walk. They
//! don't decide the room, as people don't tap in normal use and a mark no
//! longer fits once its scanner is moved. [Presence::decide_by_marks] makes them
//! decide, to try that on a recording: a marked room is then picked by how close
//! all the readings are to its marks, with the lead in dB being how much better
//! one room fits than the other. The gates and holds above stay the same.
//!
//! Only phone names and marks are saved (the `phones` and `room_marks`
//! tables), and a mark doesn't say whose phone it was. This module queues a
//! write when a name is added, changed or forgotten, and the caller saves it
//! ([Presence::take_writes]). Rooms, signal readings and when a phone was last
//! heard live in memory, so a restart lists the named phones with no room
//! until scanners hear them again.
//!
//! Nothing here knows about scanner or phone hardware: a report is a room
//! name, a beacon id and a signal strength.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

use arbitrator_api::{room_key, Home, RoomChoice, RoomEdge, RoomLead};
use arbitrator_core::{phones::Phone, room_marks::RoomMark};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    edges::Edges,
    marks::{Listening, Marks},
};

/// Ignore a scanner reading older than this when comparing live signal strength
/// against a newly heard room; if no other room hears the phone, the person
/// stays in their last room until they enter another room or leave home.
const STALE_AFTER: Duration = Duration::from_secs(30);
/// A challenger room must beat the current room by at least this many dB while
/// the current room is still hearing the beacon.
const HYSTERESIS_DB: f64 = 4.0;
/// Challenger must stay ahead for at least this long before switching rooms.
const HOLD_FOR: Duration = Duration::from_secs(2);
/// A room is kept at least this long before the next change.
pub const MIN_STAY: Duration = Duration::from_secs(5);
/// Ignore ultra-faint readings below this (dBm).
const MIN_RSSI: f64 = -96.0;
/// Smoothing factor for per-room RSSI EWMA (0..1; higher reacts faster).
const ALPHA: f64 = 0.45;
/// Cap tracked beacons in memory so stray public beacons never grow unbounded.
const MAX_BEACONS: usize = 64;
/// Scanners (by room name) whose last report is kept for `?all=1`.
const MAX_SCANNERS: usize = 32;
/// Recent room changes kept for `?all=1`.
const MAX_CHANGES: usize = 30;
/// A "moving" report counts for this long. The app repeats it about once a
/// minute while the person keeps walking and sends "still" when they stop, so
/// this only matters when that "still" report is lost.
const MOVING_EXPIRES: Duration = Duration::from_secs(150);
/// Climbing at least this far (in metres, either way) counts as taking a
/// flight of [STOREY_M]. The phone may miss the first steps.
const FLOOR_CHANGE_M: f64 = 1.8;
/// One storey's climb, for a floor whose height isn't known.
const STOREY_M: f64 = 2.8;
/// The share of a flight's height that counts as taking it (1.8 m of 2.8 m).
const FLIGHT_SHARE: f64 = FLOOR_CHANGE_M / STOREY_M;
/// A room this much louder than the current one (or heard at all while the
/// current room isn't) for [OVERRIDE_FOR] wins even past the motion and floor
/// gates, so a wrong room or floor corrects itself. Far above the few dB of
/// noise that used to flip rooms.
const OVERRIDE_DB: f64 = 12.0;
const OVERRIDE_FOR: Duration = Duration::from_secs(20);
/// The same, for a room on the same floor, which must also be heard again in
/// that time. A few steps to the next room often don't register as walking,
/// so this is what puts the light on there.
const OVERRIDE_NEAR_FOR: Duration = Duration::from_secs(4);
/// The same, for a room two or more floors away: nobody gets there without
/// passing the floor in between, so it takes longer to believe.
const OVERRIDE_SKIP_FOR: Duration = Duration::from_secs(60);
/// While a phone walks, a room that stops hearing it fades: after this long
/// its last reading loses [FADE_DB_PER_S]. Otherwise the loud room someone
/// just left holds on to them until [STALE_AFTER].
const FADE_AFTER: Duration = Duration::from_secs(3);
const FADE_DB_PER_S: f64 = 5.0;
/// After a walk ends, the room can still change this long as if walking. People
/// stop just inside a room, and its signal settles only after that.
const SETTLE_FOR: Duration = Duration::from_secs(60);
/// The lead a room needs, and for how long, while a saved phone hasn't said
/// since the restart whether it is moving.
const UNSURE_DB: f64 = 8.0;
const UNSURE_FOR: Duration = Duration::from_secs(20);
/// The same, while a phone says it is still. Its step sensor can miss a walk
/// next door, so this may not lock the room, but readings of a phone on a table
/// swing by several dB. Between two rooms that sound exactly alike, this gives
/// about one wrong change an hour at worst; 4 dB for 2 s gave hundreds a day.
const STILL_DB: f64 = 8.0;
const STILL_FOR: Duration = Duration::from_secs(15);
/// After saying "still" this long without a break, the phone really is: its room
/// then only changes by stairs or [OVERRIDE_DB].
const STILL_SURE: Duration = Duration::from_secs(5 * 60);
/// A phone carried off changes what several scanners hear at once, by more than
/// the noise of one lying still. When the last [SHIFT_NEW] differs that much
/// ([SHIFT_SIGMA]) from what was heard in [SHIFT_OLD] before, the phone moves
/// whatever it says itself, for [SHIFT_FOR].
const SHIFT_NEW: Duration = Duration::from_secs(6);
const SHIFT_OLD: (Duration, Duration) = (Duration::from_secs(8), Duration::from_secs(24));
const SHIFT_SIGMA: f64 = 5.0;
/// What readings of a phone lying still spread by, at least.
const NOISE_DB: f64 = 4.0;
const SHIFT_FOR: Duration = Duration::from_secs(15);
/// Reports in each of the two for a scanner to count.
const SHIFT_REPORTS: usize = 3;
/// A climb counts as stairs once it has stayed that far for this long. A phone
/// that is squeezed or pocketed reports metres up and down within a second.
pub const FLIGHT_FOR: Duration = Duration::from_secs(2);
/// After this long without any scanner hearing the phone, a climb alone doesn't
/// change its room. In the house a walking phone is soon heard again.
const OUT_OF_EARSHOT: Duration = Duration::from_secs(10 * 60);
/// A phone back at the height from before a climb without steps returns to that
/// floor this long after the climb. The phone itself stops comparing after 15
/// minutes, as weather moves the pressure too.
const HEIGHT_BACK_WITHIN: Duration = Duration::from_secs(16 * 60);
/// A climb of this much, reported within [ON_STAIRS_FOR], means the phone is on
/// the stairs: every signal shifts there, so the room waits for the floor.
const ON_STAIRS_M: f64 = 0.9;
const ON_STAIRS_FOR: Duration = Duration::from_secs(5);
/// Rooms whose floor is remembered (room names plus their aliases).
const MAX_FLOOR_ROOMS: usize = 128;

/// The floor a room is on: an id to compare, and its level (0 ground, 1 up,
/// -1 basement) when the source knows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FloorInfo {
    pub id: String,
    pub level: Option<i64>,
}

/// Each floor's height up to the next one, by level (0 ground, -1 basement).
/// A level not listed is [STOREY_M] high.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Storeys(HashMap<i64, f64>);

impl Storeys {
    /// From (level, height up to the next level) pairs; bad heights are dropped.
    pub fn new(heights: impl IntoIterator<Item = (i64, f64)>) -> Self {
        Storeys(heights.into_iter().filter(|(_, h)| arbitrator_api::FLOOR_HEIGHT_M.contains(h)).collect())
    }

    /// How high the floor at `level` is, up to the next one.
    fn height(&self, level: i64) -> f64 {
        self.0.get(&level).copied().unwrap_or(STOREY_M)
    }

    /// The climb from level `from` to level `to` (negative going down).
    fn between(&self, from: i64, to: i64) -> f64 {
        if to >= from {
            (from..to).map(|l| self.height(l)).sum()
        } else {
            -(to..from).map(|l| self.height(l)).sum::<f64>()
        }
    }

    /// The climb that counts as getting from `from` to `to`: every flight on
    /// the way in full, but only [FLIGHT_SHARE] of the last one.
    fn needed(&self, from: i64, to: i64) -> f64 {
        let last = if to > from { self.height(to - 1) } else { self.height(to) };
        self.between(from, to).abs() - last * (1.0 - FLIGHT_SHARE)
    }

    /// The climb that counts as one flight from `level`, up or down. With the
    /// level unknown, the shortest flight in the house.
    fn one_flight(&self, level: Option<i64>, up: bool) -> f64 {
        match level {
            Some(l) => self.needed(l, if up { l + 1 } else { l - 1 }),
            None => self.shortest_flight(),
        }
    }

    /// What is left of a climb from level `from` that no room change has used:
    /// nothing if no floor in `levels` is that way and near enough, and never
    /// more than it takes to get to the last one.
    fn leftover(&self, from: i64, levels: impl Iterator<Item = i64>, climb: f64) -> f64 {
        let there = levels.filter(|&l| l != from && (l > from) == (climb > 0.0) && climb.abs() >= self.needed(from, l));
        let most = there.map(|l| self.between(from, l).abs()).fold(0.0, f64::max);
        climb.clamp(-most, most)
    }

    fn shortest_flight(&self) -> f64 {
        self.0.values().fold(STOREY_M, |a, &b| a.min(b)) * FLIGHT_SHARE
    }
}

/// Which floor each room is on, and how high the floors are.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Floors {
    /// Room name (or alias) -> its floor.
    pub rooms: HashMap<String, FloorInfo>,
    pub storeys: Storeys,
}

impl From<HashMap<String, FloorInfo>> for Floors {
    fn from(rooms: HashMap<String, FloorInfo>) -> Self {
        Floors { rooms, storeys: Storeys::default() }
    }
}

/// What the phone last said about its own motion.
#[derive(Debug, Clone, Copy)]
struct Motion {
    moving: bool,
    at: Instant,
    /// Metres climbed since the phone started walking (barometer), if it has one.
    climb: Option<f64>,
}

impl Motion {
    /// The room may change: the phone is moving, or said so recently enough.
    fn allows_switch(&self, now: Instant) -> bool {
        self.moving && now.saturating_duration_since(self.at) <= MOVING_EXPIRES
    }
}

/// The last report one scanner sent, so a scanner that never reports stands out.
#[derive(Debug, Clone)]
struct ScannerStat {
    last: Instant,
    reports: u64,
    beacon: String,
    rssi: f64,
}

/// One room change, newest kept last.
#[derive(Debug, Clone)]
struct Change {
    at: Instant,
    beacon: String,
    from: Option<String>,
    to: Option<String>,
}

#[derive(Debug, Clone)]
struct RoomReading {
    rssi: f64,
    seen: Instant,
}

/// After a phone turned its beacon off, scanner reports of it are ignored this
/// long: one still on its way would put it straight back in the room.
const OFF_QUIET: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
struct BeaconTracker {
    rooms: HashMap<String, RoomReading>,
    current: Option<String>,
    pending: Option<(String, Instant)>,
    /// When `current` was last set (see [MIN_STAY]).
    entered: Option<Instant>,
    last_any: Option<Instant>,
    /// `None` until the phone reports motion.
    motion: Option<Motion>,
    /// Since when it has said "still" without a break.
    still_since: Option<Instant>,
    /// When the current (or last) walk started.
    walk_from: Option<Instant>,
    /// When it ended, by the phone's own word.
    walk_end: Option<Instant>,
    /// Until when the room may still change after that walk (see
    /// [SETTLE_FOR]).
    settle_until: Option<Instant>,
    /// The room was set with "I'm here" and no walk has started since.
    by_hand: bool,
    /// The phone's climb when it entered its current room (0 at walk start), so
    /// stairs are measured from the floor it is on now.
    climb_at_room: f64,
    /// How much of the climb was left over from the walk before this one.
    carried: f64,
    /// The room when a climb without steps began, and when.
    before_climb: Option<(String, Instant)>,
    /// What each scanner heard in the last [SHIFT_OLD], to notice a move.
    heard: HashMap<String, VecDeque<(Instant, f64)>>,
    /// Until when the scanners say the phone is being carried.
    shifted_until: Option<Instant>,
    /// The climb since `climb_at_room` is a flight up (or down), since when
    /// (see [FLIGHT_FOR]).
    flight: Option<(bool, Instant)>,
    /// A room far louder than the current one, and since when (see [OVERRIDE_DB]).
    overriding: Option<(String, Instant)>,
    /// The room last handed out as a change. `current` can move ahead of it
    /// when something only reads presence (another phone's report, the People
    /// screen); comparing with this one keeps that move from going unannounced.
    announced: Option<String>,
    /// A saved phone that hasn't reported motion since the restart.
    unsure: bool,
    /// When the phone said its beacon went off. Cleared once it is heard again
    /// or put in a room by hand.
    off: Option<Instant>,
    /// What would decide a room change now.
    why: &'static str,
    /// What decided the last one, for the log.
    changed_why: &'static str,
    /// The lead another room needs right now and for how long; `None` while no
    /// lead but [OVERRIDE_DB] changes the room.
    needs: Option<(f64, Duration)>,
    /// What the phone is taken to be doing, for [PhoneNow].
    phone: PhoneNow,
    /// A mark being made with this phone.
    marking: Option<Listening>,
    /// The last one heard too little to be saved.
    mark_failed: bool,
}

/// What a phone is taken to be doing, which decides how far ahead another room
/// has to be.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum PhoneNow {
    /// It hasn't said.
    #[default]
    Unknown,
    Walking,
    /// See [SETTLE_FOR].
    JustStopped,
    /// It says still, but the scanners hear it move (see [SHIFT_SIGMA]).
    Carried,
    Still,
    /// See [STILL_SURE].
    StillForLong,
    Stairs,
}

impl PhoneNow {
    /// Its machine word in [RoomChoice].
    fn word(self) -> &'static str {
        match self {
            PhoneNow::Unknown => "unknown",
            PhoneNow::Walking => "walking",
            PhoneNow::JustStopped => "just_stopped",
            PhoneNow::Carried => "carried",
            PhoneNow::Still => "still",
            PhoneNow::StillForLong => "still_long",
            PhoneNow::Stairs => "stairs",
        }
    }
}

/// How long a far louder room has to stay ahead (see [OVERRIDE_DB]).
fn override_hold(same_floor: bool, skips_a_floor: bool, by_hand: bool) -> Duration {
    match (same_floor, skips_a_floor) {
        (true, _) if !by_hand => OVERRIDE_NEAR_FOR,
        (_, true) => OVERRIDE_SKIP_FOR,
        _ => OVERRIDE_FOR,
    }
}

impl BeaconTracker {
    /// Remember a reading, and whether the readings together now differ from
    /// those before (see [SHIFT_NEW]).
    fn note_shift(&mut self, room: &str, rssi: f64, now: Instant) {
        let age = |at: Instant| now.saturating_duration_since(at);
        self.heard.entry(room.to_string()).or_default().push_back((now, rssi));
        self.heard.retain(|_, h| {
            while h.front().is_some_and(|(at, _)| age(*at) > SHIFT_OLD.1) {
                h.pop_front();
            }
            !h.is_empty()
        });
        let shift: f64 = self
            .heard
            .values()
            .filter_map(|h| {
                let part = |keep: &dyn Fn(Duration) -> bool| {
                    let of: Vec<f64> = h.iter().filter(|(at, _)| keep(age(*at))).map(|(_, r)| *r).collect();
                    let n = of.len() as f64;
                    let mean = of.iter().sum::<f64>() / n;
                    let spread = (of.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / n).sqrt();
                    (of.len() >= SHIFT_REPORTS).then_some((mean, spread, n))
                };
                let (new, _, n_new) = part(&|a| a <= SHIFT_NEW)?;
                let (old, spread, n_old) = part(&|a| a >= SHIFT_OLD.0)?;
                // The noisier and the fewer the reports, the more of the
                // difference can be luck.
                Some((new - old).powi(2) / (spread.max(NOISE_DB).powi(2) * (1.0 / n_new + 1.0 / n_old)))
            })
            .sum();
        if shift.sqrt() >= SHIFT_SIGMA {
            self.shifted_until = Some(now + SHIFT_FOR);
        }
    }

    /// Metres climbed since entering the current room.
    fn climbed(&self) -> Option<f64> {
        Some(self.motion?.climb? - self.climb_at_room)
    }
}

#[derive(Debug, Default)]
struct StateInner {
    beacons: HashMap<String, BeaconTracker>,
    /// beacon_id -> friendly person name (e.g. "7a3f-19b2" -> "Enoch").
    names: HashMap<String, String>,
    /// Phones whose name was set by hand (People panel). The phone's own
    /// registration no longer changes it.
    custom: HashSet<String>,
    /// scanner room -> its last report.
    scanners: HashMap<String, ScannerStat>,
    /// Lower-case room name -> its floor, and the floors' heights.
    floors: Floors,
    /// Where a room ends and the next one begins, when not in the middle.
    edges: Edges,
    /// What the scanners hear in each marked room.
    marks: Marks,
    /// See [Presence::decide_by_marks].
    by_marks: bool,
    /// Name changes not saved yet (see [Presence::take_writes]).
    writes: Vec<PhoneWrite>,
    /// Recent room changes, oldest first.
    changes: VecDeque<Change>,
}

/// A phone name to save or forget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhoneWrite {
    Save(Phone),
    Remove(String),
}

/// Thread-safe multi-person BLE room presence tracker.
pub struct Presence {
    /// The house-wide Home Assistant sensor ("Current Room").
    entity_id: String,
    state: Mutex<StateInner>,
}

#[derive(Debug, PartialEq)]
pub struct Update {
    pub beacon: String,
    pub person: Option<String>,
    pub room: Option<String>,
    pub changed: bool,
    pub scanners: HashMap<String, f64>,
    pub occupants: HashMap<String, String>,
    /// Other tracked phones/people already in `room` (excluding `beacon`).
    pub others_in_room: Vec<String>,
}

impl Presence {
    /// Start with the saved phone names. Each named phone is listed (not in a
    /// room, never heard) so an old one can be found and removed.
    pub fn new(entity_id: String, phones: Vec<Phone>) -> Self {
        let mut st = StateInner::default();
        for p in phones.into_iter().take(MAX_BEACONS) {
            let b = norm_beacon(&p.beacon);
            st.beacons.insert(b.clone(), BeaconTracker { unsure: true, ..Default::default() });
            if p.custom {
                st.custom.insert(b.clone());
            }
            st.names.insert(b, p.name);
        }
        Self { entity_id, state: Mutex::new(st) }
    }

    #[cfg(test)]
    pub fn new_for_test() -> Self {
        Self::new("sensor.homevoice_room".into(), Vec::new())
    }

    /// Name changes since the last call, to save in the `phones` table.
    pub fn take_writes(&self) -> Vec<PhoneWrite> {
        std::mem::take(&mut self.state.lock().unwrap_or_else(|p| p.into_inner()).writes)
    }

    /// Associate a `beacon` ID with a person's display name (saved across restarts).
    pub fn register_person(&self, beacon: &str, person: &str) -> Option<Update> {
        let b = norm_beacon(beacon);
        let p = person.trim();
        if b.is_empty() {
            return None;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let st = &mut *st;
        let prev_name = st.names.get(&b).cloned();
        if st.custom.contains(&b) {
            // A name set by hand wins over the one the phone registers.
        } else if p.is_empty() {
            st.names.remove(&b);
        } else {
            st.names.insert(b.clone(), p.chars().take(40).collect());
        }
        if st.names.get(&b) != prev_name.as_ref() {
            Self::queue_write(st, &b);
        }
        let now = Instant::now();
        let t = st.beacons.entry(b.clone()).or_default();
        let (room, _, scanners) = Self::resolve_beacon(t, &st.floors, &st.edges, st.marks.deciding(st.by_marks), &st.scanners, now);
        t.announced = room.clone();
        let person_opt = st.names.get(&b).cloned();
        let others_in_room = Self::others_in_room(st, &b, room.as_deref(), now);
        let occupants = Self::occupants(st, now);
        Some(Update {
            beacon: b,
            person: person_opt,
            room,
            changed: true,
            scanners,
            occupants,
            others_in_room,
        })
    }

    /// Record one scanner report for `beacon` at `now`.
    pub fn record_at(&self, beacon: &str, room: &str, rssi: f64, offset: f64, now: Instant) -> Update {
        let b = norm_beacon(beacon);
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        let adjusted = rssi + offset;
        if adjusted < MIN_RSSI && !st.beacons.contains_key(&b) {
            let person = st.names.get(&b).cloned();
            let occupants = Self::occupants(st, now);
            return Update {
                beacon: b,
                person,
                room: None,
                changed: false,
                scanners: HashMap::new(),
                occupants,
                others_in_room: Vec::new(),
            };
        }
        if !st.beacons.contains_key(&b) && st.beacons.len() >= MAX_BEACONS {
            if let Some(evict) = st
                .beacons
                .iter()
                .filter(|(k, _)| !st.names.contains_key(*k))
                .min_by_key(|(_, t)| t.last_any)
                .map(|(k, _)| k.clone())
            {
                st.beacons.remove(&evict);
            }
        }
        if !st.scanners.contains_key(room) && st.scanners.len() >= MAX_SCANNERS {
            if let Some(evict) = st.scanners.iter().min_by_key(|(_, s)| s.last).map(|(k, _)| k.clone()) {
                st.scanners.remove(&evict);
            }
        }
        if !st.scanners.contains_key(room) {
            st.marks.spell(room);
        }
        let stat = st
            .scanners
            .entry(room.to_string())
            .or_insert(ScannerStat { last: now, reports: 0, beacon: String::new(), rssi: adjusted });
        stat.last = now;
        stat.reports += 1;
        stat.beacon = b.clone();
        stat.rssi = adjusted;
        let tracker = st.beacons.entry(b.clone()).or_default();
        let late = tracker.off.is_some_and(|off| now.saturating_duration_since(off) < OFF_QUIET);
        if adjusted >= MIN_RSSI && !late {
            tracker.off = None;
            let entry = tracker.rooms.entry(room.to_string()).or_insert(RoomReading { rssi: adjusted, seen: now });
            if now.saturating_duration_since(entry.seen) > STALE_AFTER {
                entry.rssi = adjusted;
            } else {
                entry.rssi = entry.rssi * (1.0 - ALPHA) + adjusted * ALPHA;
            }
            entry.seen = now;
            tracker.last_any = Some(now);
            tracker.note_shift(room, adjusted, now);
            if let Some(m) = &mut tracker.marking {
                m.hear(room, adjusted, now);
            }
        }
        Self::update(st, b, now)
    }

    /// Look at `beacon` again with no new report: a change [MIN_STAY] held
    /// back may be due. `None` for an unknown phone.
    pub fn recheck_at(&self, beacon: &str, now: Instant) -> Option<Update> {
        let b = norm_beacon(beacon);
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.beacons.contains_key(&b).then(|| Self::update(&mut st, b, now))
    }

    /// Resolve `b`'s room and compare it with the one last announced.
    fn update(st: &mut StateInner, b: String, now: Instant) -> Update {
        let tracker = st.beacons.entry(b.clone()).or_default();
        let before = tracker.announced.clone();
        let (resolved_room, _, scanners) = Self::resolve_beacon(tracker, &st.floors, &st.edges, st.marks.deciding(st.by_marks), &st.scanners, now);
        tracker.announced = resolved_room.clone();
        let changed = resolved_room != before;
        if changed {
            Self::log_change(st, now, &b, before, resolved_room.clone());
        }
        let person = st.names.get(&b).cloned();
        let others_in_room = Self::others_in_room(st, &b, resolved_room.as_deref(), now);
        let occupants = Self::occupants(st, now);
        Update {
            beacon: b,
            person,
            room: resolved_room,
            changed,
            scanners,
            occupants,
            others_in_room,
        }
    }

    /// Record whether `beacon`'s phone is moving. `None` means the phone can't
    /// tell (no step sensor or no permission): back to signal strength alone.
    /// Returns true when that is a change from what it last said.
    pub fn set_motion_at(&self, beacon: &str, moving: Option<bool>, climb: Option<f64>, now: Instant) -> bool {
        let b = norm_beacon(beacon);
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !st.beacons.contains_key(&b) && st.beacons.len() >= MAX_BEACONS {
            // Only phones the scanners already hear (or named ones) are tracked.
            if !st.names.contains_key(&b) {
                return false;
            }
        }
        let st = &mut *st;
        let floors = &st.floors;
        let t = st.beacons.entry(b).or_default();
        let before = t.motion.map(|m| m.moving);
        let was_moving = t.motion.is_some_and(|m| m.allows_switch(now));
        let climb = climb.filter(|c| c.is_finite() && c.abs() < 100.0);
        // Stairs taken on the last walk that no room change has used yet. What
        // that walk had left over itself is dropped, or false climbs add up.
        let level = t.current.as_deref().and_then(|room| floors.rooms.get(&room.to_lowercase())).and_then(|f| f.level);
        let own = t.climbed().map(|d| d - t.carried).filter(|d| d.abs() >= floors.storeys.shortest_flight());
        let unused = own.map_or(0.0, |d| match level {
            Some(l) => floors.storeys.leftover(l, floors.rooms.values().filter_map(|f| f.level), d),
            None => d,
        });
        t.unsure = false;
        t.motion = moving.map(|moving| Motion { moving, at: now, climb });
        t.still_since = (moving == Some(false)).then(|| t.still_since.unwrap_or(now));
        if moving == Some(true) && !was_moving {
            t.walk_from = Some(now);
            t.walk_end = None;
            t.settle_until = None;
            t.by_hand = false;
            // A new walk: the phone measures its climb from here. After a
            // "still" that is always 0, even if the first report got lost.
            let start = if before == Some(false) { 0.0 } else { climb.unwrap_or(0.0) };
            t.climb_at_room = start - unused;
            t.carried = unused;
        }
        if moving == Some(false) && was_moving {
            t.walk_end = Some(now);
            t.settle_until = Some(now + SETTLE_FOR);
        }
        before != moving
    }

    /// `beacon`'s phone measures a climb but counted no steps. Called with each
    /// report of that walk, after [Presence::set_motion_at]; `first` when the
    /// walk has just begun.
    pub fn climb_without_steps_at(&self, beacon: &str, first: bool, now: Instant) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(t) = st.beacons.get_mut(&norm_beacon(beacon)) else { return };
        if first || t.before_climb.is_none() {
            t.before_climb = t.current.clone().map(|room| (room, now));
        }
    }

    /// The phone is back at the height it had before a climb without steps, so
    /// it is on the floor it was on then: in the room heard best there, or the
    /// one it was in. `None` when there is no such climb to undo.
    pub fn height_back_at(&self, beacon: &str, now: Instant) -> Option<Update> {
        let b = norm_beacon(beacon);
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        let floor_of = |room: &str| st.floors.rooms.get(&room.to_lowercase()).map(|f| &f.id);
        let t = st.beacons.get_mut(&b)?;
        let (room, at) = t.before_climb.clone()?;
        // No room now: left home, or the beacon is off.
        let cur = t.current.clone()?;
        if now.saturating_duration_since(at) > HEIGHT_BACK_WITHIN {
            return None;
        }
        // Nothing climbed, whichever floor it is taken to be on.
        t.climb_at_room = t.motion.and_then(|m| m.climb).unwrap_or(0.0);
        t.carried = 0.0;
        t.flight = None;
        let was = floor_of(&room)?;
        if floor_of(&cur) != Some(was) {
            let there = t.rooms.iter().filter(|(r, heard)| {
                floor_of(r) == Some(was) && now.saturating_duration_since(heard.seen) <= STALE_AFTER && heard.rssi >= MIN_RSSI
            });
            let loudest = there.max_by(|a, b| a.1.rssi.total_cmp(&b.1.rssi)).map(|(r, _)| r.clone());
            t.current = Some(loudest.unwrap_or(room));
            t.entered = Some(now);
            t.pending = None;
            t.overriding = None;
            t.changed_why = "back at the height from before a climb without steps";
        }
        Some(Self::update(st, b, now))
    }

    /// Whether `beacon` being in `room` only takes back a climb without steps:
    /// it was there just before, so nobody walked in.
    pub fn takes_back_climb(&self, beacon: &str, room: &str, now: Instant) -> bool {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let before = st.beacons.get(&norm_beacon(beacon)).and_then(|t| t.before_climb.as_ref());
        before.is_some_and(|(was, at)| same_room(was, room) && now.saturating_duration_since(*at) <= HEIGHT_BACK_WITHIN)
    }

    /// Replace the room -> floor map (names matched without case) and the
    /// floors' heights.
    pub fn set_floors(&self, floors: impl Into<Floors>) {
        let Floors { rooms, storeys } = floors.into();
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.floors.storeys = storeys;
        st.floors.rooms = rooms
            .into_iter()
            .filter(|(r, f)| !r.trim().is_empty() && !f.id.trim().is_empty())
            .take(MAX_FLOOR_ROOMS)
            .map(|(r, f)| (r.trim().to_lowercase(), f))
            .collect();
    }

    /// Mark `beacon` as away (called when Home Assistant `person.*` leaves home
    /// or the phone disconnects from home Wi-Fi).
    pub fn mark_away(&self, beacon: &str) -> Update {
        let b = norm_beacon(beacon);
        let now = Instant::now();
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let left = st.beacons.get_mut(&b).and_then(|t| {
            t.pending = None;
            t.rooms.clear();
            t.entered = None;
            let current = t.current.take();
            t.announced.take().or(current)
        });
        let changed = left.is_some();
        if changed {
            Self::log_change(&mut st, now, &b, left, None);
        }
        let person = st.names.get(&b).cloned();
        let occupants = Self::occupants(&mut st, now);
        Update {
            beacon: b,
            person,
            room: None,
            changed,
            scanners: HashMap::new(),
            occupants,
            others_in_room: Vec::new(),
        }
    }

    /// The phone turned its beacon (or Bluetooth) off: it is in no room we know
    /// of, though its person may not have moved.
    pub fn beacon_off_at(&self, beacon: &str, now: Instant) -> Update {
        let b = norm_beacon(beacon);
        if let Some(t) = self.state.lock().unwrap_or_else(|p| p.into_inner()).beacons.get_mut(&b) {
            t.off = Some(now);
        }
        self.mark_away(&b)
    }

    /// Whether `beacon` is in no room because it was turned off.
    pub fn is_off(&self, beacon: &str) -> bool {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.beacons.get(&norm_beacon(beacon)).is_some_and(|t| t.off.is_some())
    }

    /// Every name a phone goes by, sorted, each once.
    pub fn names(&self) -> Vec<String> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut names: Vec<String> = st.names.values().cloned().collect();
        names.sort_by_key(|n| n.to_lowercase());
        names.dedup();
        names
    }

    pub fn name_of(&self, beacon: &str) -> Option<String> {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).names.get(&norm_beacon(beacon)).cloned()
    }

    /// A scanner hears this phone, or did a moment ago.
    pub fn heard_at(&self, beacon: &str, now: Instant) -> bool {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let last = st.beacons.get(&norm_beacon(beacon)).and_then(|t| t.last_any);
        last.is_some_and(|seen| now.saturating_duration_since(seen) <= STALE_AFTER)
    }

    /// The people `who` picks by name have left home: take each out of their
    /// room, once no scanner hears their phone. The flag says that one still
    /// does, so it's worth asking again.
    pub fn left_home_at(&self, who: impl Fn(&str) -> bool, now: Instant) -> (Vec<Update>, bool) {
        let mut heard = false;
        let gone: Vec<String> = {
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let placed = st.beacons.iter().filter(|(b, t)| t.current.is_some() && st.names.get(*b).is_some_and(|n| who(n)));
            placed
                .filter(|(_, t)| {
                    let quiet = t.last_any.is_none_or(|seen| now.saturating_duration_since(seen) > STALE_AFTER);
                    heard |= !quiet;
                    quiet
                })
                .map(|(b, _)| b.clone())
                .collect()
        };
        (gone.into_iter().map(|b| self.mark_away(&b)).filter(|u| u.changed).collect(), heard)
    }

    /// Current resolved room for a specific `beacon` (or most recently seen beacon when `None`).
    pub fn room_for_at(&self, beacon: Option<&str>, now: Instant) -> Option<String> {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        if let Some(b) = beacon.map(norm_beacon).filter(|s| !s.is_empty()) {
            let t = st.beacons.get_mut(&b)?;
            return Self::resolve_beacon(t, &st.floors, &st.edges, st.marks.deciding(st.by_marks), &st.scanners, now).0;
        }
        let latest_key = st
            .beacons
            .iter()
            .filter_map(|(k, t)| t.last_any.map(|ts| (k.clone(), ts)).or_else(|| t.current.as_ref().map(|_| (k.clone(), now))))
            .max_by_key(|(_, ts)| *ts)
            .map(|(k, _)| k)?;
        let t = st.beacons.get_mut(&latest_key)?;
        Self::resolve_beacon(t, &st.floors, &st.edges, st.marks.deciding(st.by_marks), &st.scanners, now).0
    }

    pub fn room_for(&self, beacon: Option<&str>) -> Option<String> {
        self.room_for_at(beacon, Instant::now())
    }

    /// JSON snapshot for `GET /api/voice/presence?beacon=...`.
    pub fn snapshot(&self, beacon: Option<&str>) -> Value {
        let now = Instant::now();
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        let occupants = Self::occupants(st, now);
        let target_key = beacon
            .map(norm_beacon)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                st.beacons
                    .iter()
                    .filter_map(|(k, t)| t.last_any.map(|ts| (k.clone(), ts)).or_else(|| t.current.as_ref().map(|_| (k.clone(), now))))
                    .max_by_key(|(_, ts)| *ts)
                    .map(|(k, _)| k)
            });

        let (room, scanners, person, motion) = match target_key.as_ref().and_then(|k| st.beacons.get_mut(k).map(|t| (k.clone(), t))) {
            Some((k, t)) => {
                let (rm, _, _) = Self::resolve_beacon(t, &st.floors, &st.edges, st.marks.deciding(st.by_marks), &st.scanners, now);
                let sc: serde_json::Map<String, Value> = t
                    .rooms
                    .iter()
                    .map(|(name, r)| {
                        let age_s = now.saturating_duration_since(r.seen).as_secs();
                        (
                            name.clone(),
                            json!({
                                "rssi": (r.rssi * 10.0).round() / 10.0,
                                "age_s": age_s,
                                "fresh": now.saturating_duration_since(r.seen) <= STALE_AFTER,
                            }),
                        )
                    })
                    .collect();
                let motion = motion_json(t.motion, now);
                (rm, sc, st.names.get(&k).cloned(), motion)
            }
            None => (None, serde_json::Map::new(), target_key.as_ref().and_then(|k| st.names.get(k).cloned()), Value::Null),
        };

        json!({
            "room": room,
            "beacon": target_key,
            "person": person,
            "entity_id": person.as_deref().map(person_entity_id).unwrap_or_else(|| self.entity_id.clone()),
            "scanners": scanners,
            "occupants": occupants,
            "motion": motion,
        })
    }

    /// JSON for `GET /api/voice/presence?all=1`: every tracked phone with its
    /// room and what each scanner last heard from it, so a person can check
    /// that every scanner is reporting. Bounded by [`MAX_BEACONS`].
    pub fn people(&self) -> Value {
        self.people_at(Instant::now())
    }

    fn people_at(&self, now: Instant) -> Value {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        let mut keys: Vec<String> = st.beacons.keys().cloned().collect();
        keys.sort();
        let mut people = Vec::with_capacity(keys.len());
        for k in keys {
            let person = st.names.get(&k).cloned();
            let Some(t) = st.beacons.get_mut(&k) else { continue };
            let room = Self::resolve_beacon(t, &st.floors, &st.edges, st.marks.deciding(st.by_marks), &st.scanners, now).0;
            let heard: HashMap<String, f64> = t
                .rooms
                .iter()
                .filter(|(_, r)| now.saturating_duration_since(r.seen) <= STALE_AFTER)
                .map(|(name, r)| (name.clone(), r.rssi))
                .collect();
            let fits = if heard.is_empty() { Vec::new() } else { st.marks.fits(&heard) };
            let mut scanners: Vec<(String, f64, u64)> = t
                .rooms
                .iter()
                .map(|(name, r)| (name.clone(), (r.rssi * 10.0).round() / 10.0, now.saturating_duration_since(r.seen).as_secs()))
                .collect();
            scanners.sort_by(|a, b| b.1.total_cmp(&a.1));
            people.push(json!({
                "beacon": k,
                "person": person,
                "custom_name": st.custom.contains(&k),
                "room": room,
                "last_heard_s": t.last_any.map(|ts| now.saturating_duration_since(ts).as_secs()),
                "motion": motion_json(t.motion, now),
                "marking": t.marking.as_ref().map(|m| m.room.clone()),
                "mark_failed": t.mark_failed,
                "fits": fits
                    .into_iter()
                    .map(|f| json!({ "room": f.room, "off_db": (f.off_db * 10.0).round() / 10.0 }))
                    .collect::<Vec<_>>(),
                "scanners": scanners
                    .into_iter()
                    .map(|(room, rssi, age_s)| json!({
                        "room": room,
                        "rssi": rssi,
                        "age_s": age_s,
                        "fresh": age_s <= STALE_AFTER.as_secs(),
                    }))
                    .collect::<Vec<_>>(),
            }));
        }
        let mut scanners: Vec<(&String, &ScannerStat)> = st.scanners.iter().collect();
        scanners.sort_by_key(|(room, _)| room.to_lowercase());
        let scanners: Vec<Value> = scanners
            .into_iter()
            .map(|(room, s)| {
                json!({
                    "room": room,
                    "last_report_s": now.saturating_duration_since(s.last).as_secs(),
                    "reports": s.reports,
                    "beacon": s.beacon,
                    "person": st.names.get(&s.beacon),
                    "rssi": (s.rssi * 10.0).round() / 10.0,
                })
            })
            .collect();
        let changes: Vec<Value> = st
            .changes
            .iter()
            .rev()
            .map(|c| {
                json!({
                    "ago_s": now.saturating_duration_since(c.at).as_secs(),
                    "beacon": c.beacon,
                    "person": st.names.get(&c.beacon),
                    "from": c.from,
                    "to": c.to,
                })
            })
            .collect();
        let marks: Vec<Value> = st.marks.rooms().into_iter().map(|(room, n)| json!({ "room": room, "saved": n })).collect();
        json!({ "people": people, "scanners": scanners, "changes": changes, "marks": marks, "floors": st.floors.rooms, "storeys": st.floors.storeys })
    }

    /// The numbers the room of `beacon` is being decided by right now, for
    /// showing them. `None` for a phone nobody knows.
    pub fn choice_at(&self, beacon: &str, now: Instant) -> Option<RoomChoice> {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        let t = st.beacons.get_mut(&norm_beacon(beacon))?;
        let (current, _, heard) =
            Self::resolve_beacon(t, &st.floors, &st.edges, st.marks.deciding(st.by_marks), &st.scanners, now);
        let floor_of = |room: &str| st.floors.rooms.get(&room.to_lowercase());
        let since = |s: &Option<(String, Instant)>, room: &str| {
            s.as_ref().filter(|(r, _)| r == room).map(|(_, at)| now.saturating_duration_since(*at).as_secs())
        };
        let cur = current.as_deref().unwrap_or_default();
        let level = heard.get(cur).copied().unwrap_or(MIN_RSSI);
        let mut rooms: Vec<RoomLead> = heard
            .iter()
            .filter(|(room, _)| current.is_some() && !same_room(room, cur))
            .map(|(room, rssi)| {
                let (a, b) = (floor_of(room), floor_of(cur));
                let same_floor = matches!((a, b), (Some(a), Some(b)) if a.id == b.id);
                let skips = matches!((a.and_then(|f| f.level), b.and_then(|f| f.level)), (Some(a), Some(b)) if (a - b).abs() > 1);
                let edge_db = if same_floor { st.edges.between(room, cur) } else { 0.0 };
                RoomLead {
                    room: room.clone(),
                    lead_db: ((rssi + edge_db - level) * 10.0).round() / 10.0,
                    edge_db,
                    same_floor,
                    ahead_s: since(&t.pending, room),
                    far_ahead_s: since(&t.overriding, room),
                    far_hold_s: override_hold(same_floor, skips, t.by_hand).as_secs(),
                }
            })
            .collect();
        rooms.sort_by(|a, b| b.lead_db.total_cmp(&a.lead_db));
        Some(RoomChoice {
            phone: t.phone.word().into(),
            need_db: t.needs.map(|n| n.0),
            hold_s: t.needs.map(|n| n.1.as_secs()),
            far_db: OVERRIDE_DB,
            weakest_db: MIN_RSSI,
            rooms,
            why: t.why.into(),
        })
    }

    /// Set where one room ends and the next begins.
    pub fn set_edge(&self, edge: &RoomEdge) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).edges.set(edge);
    }

    pub fn set_edges(&self, edges: Edges) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).edges = edges;
    }

    /// The edges set by hand.
    pub fn edges(&self) -> Edges {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).edges.clone()
    }

    /// Every two rooms that can have an edge: both with a scanner that has
    /// reported, on the same floor. In the middle is 0 dB.
    pub fn room_edges(&self) -> Vec<RoomEdge> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut rooms: Vec<(&String, &str)> = st
            .scanners
            .keys()
            .filter_map(|r| Some((r, st.floors.rooms.get(&r.to_lowercase())?.id.as_str())))
            .collect();
        rooms.sort_by_key(|(r, _)| r.to_lowercase());
        let pairs = rooms.iter().enumerate().flat_map(|(i, a)| rooms[i + 1..].iter().map(move |b| (a, b)));
        pairs
            .filter(|(a, b)| a.1 == b.1 && !same_room(a.0, b.0))
            .map(|(a, b)| RoomEdge { room: a.0.clone(), next_to: b.0.clone(), db: st.edges.between(a.0, b.0) })
            .collect()
    }

    fn log_change(st: &mut StateInner, at: Instant, beacon: &str, from: Option<String>, to: Option<String>) {
        if st.changes.len() >= MAX_CHANGES {
            st.changes.pop_front();
        }
        st.changes.push_back(Change { at, beacon: beacon.to_string(), from, to });
    }

    fn occupants(st: &mut StateInner, now: Instant) -> HashMap<String, String> {
        let keys: Vec<String> = st.beacons.keys().cloned().collect();
        let mut out = HashMap::new();
        for k in keys {
            if let Some(t) = st.beacons.get_mut(&k) {
                if let Some(rm) = Self::resolve_beacon(t, &st.floors, &st.edges, st.marks.deciding(st.by_marks), &st.scanners, now).0 {
                    let label = st.names.get(&k).cloned().unwrap_or_else(|| k.clone());
                    out.insert(label, rm);
                }
            }
        }
        out
    }

    fn others_in_room(st: &mut StateInner, self_beacon: &str, room: Option<&str>, now: Instant) -> Vec<String> {
        let Some(target_room) = room else { return Vec::new() };
        let keys: Vec<String> = st.beacons.keys().filter(|k| k.as_str() != self_beacon).cloned().collect();
        let mut others = Vec::new();
        for k in keys {
            if let Some(t) = st.beacons.get_mut(&k) {
                if Self::resolve_beacon(t, &st.floors, &st.edges, st.marks.deciding(st.by_marks), &st.scanners, now).0.as_deref() == Some(target_room) {
                    others.push(st.names.get(&k).cloned().unwrap_or_else(|| k.clone()));
                }
            }
        }
        others.sort();
        others
    }

    fn resolve_beacon(
        st: &mut BeaconTracker,
        floors: &Floors,
        edges: &Edges,
        marks: &Marks,
        scanners: &HashMap<String, ScannerStat>,
        now: Instant,
    ) -> (Option<String>, bool, HashMap<String, f64>) {
        let prev = st.current.clone();
        st.needs = None;
        let storeys = &floors.storeys;
        let floor_of = |room: &str| floors.rooms.get(&room.to_lowercase());
        // Floors up (or down, negative) from one room to another, if known.
        let levels_between = |from: &str, to: &str| Some(floor_of(to)?.level? - floor_of(from)?.level?);
        // Only the walk counts, as a still phone is heard less often. What had
        // faded by the end of it stays so, or the room left would come back.
        let walking = st.motion.is_some_and(|m| m.allows_switch(now));
        let walk = st.walk_from.zip(st.walk_end.or(walking.then_some(now)));
        let faded = |r: &RoomReading| {
            let quiet = walk.map_or(Duration::ZERO, |(from, end)| end.saturating_duration_since(r.seen.max(from)));
            r.rssi - quiet.saturating_sub(FADE_AFTER).as_secs_f64() * FADE_DB_PER_S
        };
        let fresh: HashMap<String, f64> = st
            .rooms
            .iter()
            .filter(|(_, r)| now.saturating_duration_since(r.seen) <= STALE_AFTER)
            .map(|(k, r)| (k.clone(), (faded(r) * 10.0).round() / 10.0))
            .filter(|(_, rssi)| *rssi >= MIN_RSSI)
            .collect();

        // Way out of a wrong room: overwhelming, lasting evidence for another
        // room wins whatever the gates below say.
        let fits = if marks.is_empty() || fresh.is_empty() { Vec::new() } else { marks.fits(&fresh) };
        let fit = |room: &str| fits.iter().find(|f| same_room(&f.room, room)).map(|f| f.off_db);
        // What an edge set by hand adds to `room` when compared with `other`.
        let edge = |room: &str, other: &str| match (floor_of(room), floor_of(other)) {
            (Some(a), Some(b)) if a.id == b.id => edges.between(room, other),
            _ => 0.0,
        };
        // Compared with the current room while that is heard, else pick the
        // winner using challenger-to-challenger edges and compute its strength
        // against the current room (or raw RSSI when silent).
        let loudest = |rooms: &HashMap<String, f64>| {
            let max = |from: Option<&str>| {
                let with = rooms.iter().map(|(k, v)| (k, v + from.map_or(0.0, |f| edge(k, f))));
                with.max_by(|a, b| a.1.total_cmp(&b.1)).map(|(k, v)| (k.clone(), v))
            };
            match prev.as_deref().filter(|c| rooms.contains_key(*c)) {
                Some(cur) => max(Some(cur)),
                None => max(None).and_then(|(room, _)| max(Some(&room))).map(|(room, _)| {
                    let raw = rooms[&room];
                    let adj = prev.as_deref().map_or(0.0, |cur| edge(&room, cur));
                    (room, raw + adj)
                }),
            }
        };
        let top = loudest(&fresh).map(|(room, rssi)| {
            let cur = st.current.as_deref();
            let best = fits.first().filter(|_| fit(&room).is_some());
            match (best, cur.and_then(fit)) {
                (Some(best), Some(cur_off)) => (best.room.clone(), cur_off - best.off_db),
                (best, _) => {
                    let lead = rssi - cur.and_then(|c| fresh.get(c)).copied().unwrap_or(MIN_RSSI);
                    (best.map_or(room, |b| b.room.clone()), lead)
                }
            }
        });
        match (st.current.clone(), top) {
            (Some(cur), Some((room, lead))) if !same_room(&room, &cur) => {
                let skips_a_floor = levels_between(&cur, &room).is_some_and(|n| n.abs() > 1);
                let same_floor = matches!((floor_of(&cur), floor_of(&room)), (Some(a), Some(b)) if a.id == b.id);
                let hold = override_hold(same_floor, skips_a_floor, st.by_hand);
                // A marked room can fit without its own scanner hearing the phone.
                let heard = st.rooms.get(&room).map(|r| r.seen).or(st.last_any);
                if lead >= OVERRIDE_DB {
                    match &st.overriding {
                        Some((r, since)) if r == &room && now.saturating_duration_since(*since) >= hold && heard > Some(*since) => {
                            st.current = Some(room);
                            st.pending = None;
                            st.why = if fits.is_empty() { "much louder for a while" } else { "much better match for a while" };
                            return Self::settle(st, prev, None, fresh, now);
                        }
                        Some((r, _)) if r == &room => {}
                        _ => st.overriding = Some((room, now)),
                    }
                } else {
                    st.overriding = None;
                }
            }
            _ => st.overriding = None,
        }

        // Floor gate: rooms this phone can't have reached without (or with)
        // the stairs drop out of the running. After the stairs that includes
        // the current room, so the switch to the new floor needs no margin.
        // `fresh` itself is returned unfiltered so every reading still shows.
        let moving = walking || st.settle_until.is_some_and(|t| now < t);
        let cur_floor = st.current.as_deref().and_then(floor_of);
        let cur_level = cur_floor.and_then(|f| f.level);
        // A climb this big is a flight of stairs from the current floor.
        let a_flight = |d: f64| d.abs() >= storeys.one_flight(cur_level, d > 0.0);
        let flight = st.climbed().filter(|d| cur_floor.is_some() && a_flight(*d)).map(|d| d > 0.0);
        let reported = st.motion.map_or(now, |m| m.at);
        st.flight = flight.map(|up| st.flight.filter(|(was_up, _)| *was_up == up).unwrap_or((up, reported)));
        let took_stairs = st.flight.is_some_and(|(_, since)| now.saturating_duration_since(since) >= FLIGHT_FOR);
        // Metres climbed since entering the current room. Stairs count even
        // once the phone is still: its last report may be the one with them.
        let climbed = st.climbed().filter(|_| cur_floor.is_some() && (moving || took_stairs));
        // The phone says it hasn't moved. It can be wrong (see [STILL_DB]).
        let still = st.motion.is_some() && !moving && !took_stairs;
        let carried = st.shifted_until.is_some_and(|t| now < t);
        let sure = st.still_since.is_some_and(|t| now.saturating_duration_since(t) >= STILL_SURE);
        let settled = still && !carried;
        st.phone = match () {
            _ if st.motion.is_none() => PhoneNow::Unknown,
            _ if took_stairs => PhoneNow::Stairs,
            _ if walking => PhoneNow::Walking,
            _ if moving => PhoneNow::JustStopped,
            _ if carried => PhoneNow::Carried,
            _ if sure => PhoneNow::StillForLong,
            _ => PhoneNow::Still,
        };
        let (margin, hold) = match (st.unsure, settled) {
            (true, _) => (UNSURE_DB, UNSURE_FOR),
            (_, true) => (STILL_DB, STILL_FOR),
            _ => (HYSTERESIS_DB, HOLD_FOR),
        };
        let reachable = |room: &str| match (climbed, cur_floor, floor_of(room)) {
            (_, Some(cf), Some(rf)) if still => rf.id == cf.id,
            (Some(_), Some(cf), Some(rf)) if !took_stairs => rf.id == cf.id,
            (Some(d), Some(cf), Some(rf)) => {
                rf.id != cf.id
                    && match (cf.level, rf.level) {
                        (Some(a), Some(b)) => (b > a) == (d > 0.0) && d.abs() >= storeys.needed(a, b),
                        _ => true,
                    }
            }
            // A phone that stopped doesn't go from a known floor to an unknown
            // one, and after stairs only to a known one.
            (_, _, rf) => walking || !took_stairs && (cur_floor.is_none() || rf.is_some()),
        };
        let candidates: HashMap<String, f64> =
            fresh.iter().filter(|(k, _)| reachable(k)).map(|(k, v)| (k.clone(), *v)).collect();
        // The marked room that fits best, unless the loudest scanner is in a
        // room nobody marked.
        let loud = loudest(&candidates);
        let closest = fits
            .iter()
            .find(|f| reachable(&f.room))
            .filter(|_| loud.as_ref().is_none_or(|(room, _)| fit(room).is_some()));
        // After the stairs, the only room with a scanner that they can lead to
        // is where the phone is, whether or not it has been heard there yet.
        let in_house = st.last_any.is_some_and(|seen| now.saturating_duration_since(seen) < OUT_OF_EARSHOT);
        let only_one = || {
            let mut there = scanners.keys().filter(|room| took_stairs && in_house && floor_of(room).is_some() && reachable(room));
            there.next().cloned().filter(|_| there.next().is_none())
        };
        let best_room =
            closest.map(|f| f.room.clone()).or_else(|| loud.as_ref().map(|(room, _)| room.clone())).or_else(only_one);
        let Some(best_room) = best_room else {
            // Nightstand rule: stay in the last room entered until another room
            // hears this phone or Home Assistant / Wi-Fi marks them away.
            st.pending = None;
            return (st.current.clone(), st.current != prev, fresh);
        };

        // Halfway up or down a flight, the room next door can sound best for a
        // moment. The phone reports every half metre, so this ends by itself.
        let on_stairs = !took_stairs
            && walking
            && climbed.is_some_and(|d| d.abs() >= ON_STAIRS_M)
            && st.motion.is_some_and(|m| now.saturating_duration_since(m.at) <= ON_STAIRS_FOR);
        if on_stairs && st.current.is_some() {
            st.pending = None;
            return (st.current.clone(), st.current != prev, fresh);
        }

        // A phone that has been still for long keeps its room. So does one whose
        // own room can't hear it right now, as a nightstand can be a bad spot.
        // Only the override gets past that.
        let unheard = |cur: &str| !candidates.keys().any(|r| same_room(r, cur));
        if still && st.current.as_deref().is_some_and(|cur| settled && sure || unheard(cur)) {
            st.pending = None;
            return (st.current.clone(), st.current != prev, fresh);
        }
        st.needs = Some((margin, hold));

        st.why = if took_stairs {
            "stairs"
        } else if settled {
            "clearly ahead for a while, phone says still"
        } else if closest.is_some() {
            "closest match"
        } else if st.unsure {
            "louder, motion unknown"
        } else {
            "louder"
        };
        // While unsure, a room that went quiet is only given up like a faint one.
        let quiet = st.unsure.then_some(MIN_RSSI);
        // How far `best_room` is ahead of the current one: in how well it fits
        // when both are marked, else in loudness. `None`: the current room is
        // out of the running.
        let lead_over = |cur: &str| match (closest, fit(cur)) {
            // Rooms that sound alike can't get far ahead of each other.
            (Some(c), Some(off)) => reachable(cur).then(|| (off - c.off_db, margin.min(marks.apart(cur, &c.room) * margin / 16.0))),
            _ => {
                let best = loud.as_ref().map_or(MIN_RSSI, |(_, rssi)| *rssi);
                candidates.get(cur).copied().or(quiet).map(|rssi| (best - rssi, margin))
            }
        };
        let too_soon = st.entered.is_some_and(|t| now.saturating_duration_since(t) < MIN_STAY);
        match st.current.clone() {
            None => {
                st.current = Some(best_room);
                st.pending = None;
            }
            Some(ref cur) if same_room(cur, &best_room) => {
                st.pending = None;
            }
            Some(ref cur) => match lead_over(cur) {
                None if too_soon => {}
                None => {
                    st.current = Some(best_room);
                    st.pending = None;
                }
                Some((lead, margin)) if lead >= margin => match &st.pending {
                    Some((p, since)) if p == &best_room && !too_soon && now.saturating_duration_since(*since) >= hold => {
                        st.current = Some(best_room);
                        st.pending = None;
                    }
                    Some((p, _)) if p == &best_room => {}
                    _ => st.pending = Some((best_room, now)),
                },
                Some(_) => {
                    st.pending = None;
                }
            },
        }

        let level = |room: Option<&str>| floor_of(room?)?.level;
        let moved = match (level(prev.as_deref()), level(st.current.as_deref())) {
            (Some(a), Some(b)) => Some(storeys.between(a, b)),
            _ => None,
        };
        Self::settle(st, prev, moved, fresh, now)
    }

    /// After a room change, measure stairs from the new room's floor. The
    /// change usually comes partway up a flight, so with the climb between the
    /// two floors known (`moved`, metres) that is used, not the height the
    /// phone is at now.
    fn settle(
        st: &mut BeaconTracker,
        prev: Option<String>,
        moved: Option<f64>,
        fresh: HashMap<String, f64>,
        now: Instant,
    ) -> (Option<String>, bool, HashMap<String, f64>) {
        if st.current != prev {
            st.entered = Some(now);
            st.overriding = None;
            st.carried = 0.0;
            st.changed_why = st.why;
            if let Some(climb) = st.motion.and_then(|m| m.climb) {
                st.climb_at_room = match moved {
                    Some(m) => st.climb_at_room + m,
                    None => climb,
                };
            }
        }
        (st.current.clone(), st.current != prev, fresh)
    }

    /// "I'm here": put `beacon` in `room` now, whatever the scanners say, and
    /// count stairs from here. Returns `None` for an empty room name.
    pub fn set_room_at(&self, beacon: &str, room: &str, now: Instant) -> Option<Update> {
        let b = norm_beacon(beacon);
        let room = room.trim();
        if room.is_empty() || room.len() > 60 {
            return None;
        }
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        let t = st.beacons.entry(b.clone()).or_default();
        t.current = Some(room.to_string());
        t.off = None;
        t.entered = Some(now);
        t.settle_until = None;
        t.by_hand = true;
        let before = t.announced.replace(room.to_string());
        t.pending = None;
        t.overriding = None;
        t.climb_at_room = t.motion.and_then(|m| m.climb).unwrap_or(0.0);
        t.carried = 0.0;
        t.before_climb = None;
        t.changed_why = "by hand";
        let changed = before.as_deref() != Some(room);
        if changed {
            Self::log_change(st, now, &b, before, Some(room.to_string()));
        }
        let scanners = st.beacons.get(&b).map(|t| {
            t.rooms
                .iter()
                .filter(|(_, r)| now.saturating_duration_since(r.seen) <= STALE_AFTER)
                .map(|(k, r)| (k.clone(), (r.rssi * 10.0).round() / 10.0))
                .collect()
        });
        let person = st.names.get(&b).cloned();
        let others_in_room = Self::others_in_room(st, &b, Some(room), now);
        let occupants = Self::occupants(st, now);
        Some(Update {
            beacon: b,
            person,
            room: Some(room.to_string()),
            changed,
            scanners: scanners.unwrap_or_default(),
            occupants,
            others_in_room,
        })
    }

    /// Take `beacon` to be in `room` already, for running a recording again.
    pub fn start_in_at(&self, beacon: &str, room: &str, now: Instant) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let t = st.beacons.entry(norm_beacon(beacon)).or_default();
        t.current = Some(room.to_string());
        t.announced = t.current.clone();
        t.entered = Some(now);
    }

    /// Whether `beacon`'s phone last said that it moves.
    pub fn is_moving(&self, beacon: &str) -> bool {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.beacons.get(&norm_beacon(beacon)).and_then(|t| t.motion).is_some_and(|m| m.moving)
    }

    /// Whether `beacon`'s phone has said if it moves.
    pub fn knows_motion(&self, beacon: &str) -> bool {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.beacons.get(&norm_beacon(beacon)).is_some_and(|t| t.motion.is_some())
    }

    /// "I just walked into `room`": start listening to what the scanners hear
    /// of `beacon`, for [marks::LISTEN_FOR]. A mark still being made with this
    /// phone is dropped, as its readings may be from another room by now.
    /// False when no scanner has heard the phone.
    ///
    /// [marks::LISTEN_FOR]: super::marks::LISTEN_FOR
    pub fn start_mark_at(&self, beacon: &str, room: &str, now: Instant) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        // The scanner's own spelling, when it has one.
        let room = st.scanners.keys().find(|s| same_room(s, room)).cloned().unwrap_or_else(|| room.trim().to_string());
        let Some(t) = st.beacons.get_mut(&norm_beacon(beacon)).filter(|t| t.last_any.is_some()) else { return false };
        t.marking = Some(Listening::new(room, now));
        t.mark_failed = false;
        true
    }

    /// Keep the mark made with `beacon`, once it has listened long enough.
    pub fn finish_mark_at(&self, beacon: &str, now: Instant) -> Option<RoomMark> {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        let t = st.beacons.get_mut(&norm_beacon(beacon))?;
        let mark = t.marking.take_if(|m| m.done(now))?.finish().filter(|m| st.marks.add(m.clone()));
        t.mark_failed = mark.is_none();
        mark
    }

    /// Forget what was saved for `room`. False when nothing was.
    pub fn forget_marks(&self, room: &str) -> bool {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).marks.forget(room)
    }

    /// Pick marked rooms by their marks instead of the loudest scanner.
    pub fn decide_by_marks(&self, on: bool) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).by_marks = on;
    }

    pub fn set_marks(&self, marks: impl IntoIterator<Item = RoomMark>) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).marks = Marks::new(marks);
    }

    /// Every saved mark, oldest first.
    pub fn marks(&self) -> Vec<RoomMark> {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).marks.saved()
    }

    /// Set a phone's name by hand, from the People panel. It sticks: the
    /// phone registering its own name no longer changes it. An empty `name`
    /// hands naming back to the phone (the name stays until it registers).
    /// Returns false for an unknown phone or a name over 40 characters.
    pub fn set_name(&self, beacon: &str, name: &str) -> bool {
        let b = norm_beacon(beacon);
        let name = name.trim();
        if b.is_empty() || name.chars().count() > 40 {
            return false;
        }
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        if !st.beacons.contains_key(&b) && !st.names.contains_key(&b) {
            return false;
        }
        if name.is_empty() {
            st.custom.remove(&b);
        } else {
            st.names.insert(b.clone(), name.to_string());
            st.custom.insert(b.clone());
        }
        Self::queue_write(st, &b);
        true
    }

    /// Forget a phone: its saved name, room and recent moves. A
    /// phone that is still around shows up again the next time a scanner
    /// hears it, without its name until it registers again. Returns false
    /// when the phone wasn't known.
    pub fn forget(&self, beacon: &str) -> bool {
        let b = norm_beacon(beacon);
        if b.is_empty() {
            return false;
        }
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        st.custom.remove(&b);
        let named = st.names.remove(&b).is_some();
        let known = st.beacons.remove(&b).is_some() | named;
        st.changes.retain(|c| c.beacon != b);
        if named {
            st.writes.push(PhoneWrite::Remove(b));
        }
        known
    }

    /// Queue `beacon`'s name as it is now for saving.
    fn queue_write(st: &mut StateInner, beacon: &str) {
        st.writes.retain(|w| !matches!(w, PhoneWrite::Save(p) if p.beacon == beacon) && w != &PhoneWrite::Remove(beacon.to_string()));
        st.writes.push(match st.names.get(beacon) {
            Some(name) => PhoneWrite::Save(Phone {
                beacon: beacon.to_string(),
                name: name.clone(),
                custom: st.custom.contains(beacon),
            }),
            None => PhoneWrite::Remove(beacon.to_string()),
        });
    }

    /// The room last announced for `beacon` (`None` when away).
    pub fn announced_room(&self, beacon: &str) -> Option<String> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.beacons.get(&norm_beacon(beacon)).and_then(|t| t.announced.clone())
    }

    /// Why `beacon` last changed room and what its phone said, for the log.
    pub fn why(&self, beacon: &str) -> String {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(t) = st.beacons.get(&norm_beacon(beacon)) else { return String::new() };
        let phone = match t.motion {
            None => "motion unknown".to_string(),
            Some(m) => {
                let now = Instant::now();
                let state = if m.allows_switch(now) {
                    "moving"
                } else if t.settle_until.is_some_and(|t| now < t) {
                    "just stopped"
                } else {
                    "still"
                };
                m.climb.map_or(state.to_string(), |c| format!("{state}, climb {c:+.1} m"))
            }
        };
        format!("{} ({phone})", t.changed_why)
    }

    /// Who is where right now: name (or beacon) to room.
    pub fn occupants_now(&self) -> HashMap<String, String> {
        Self::occupants(&mut self.state.lock().unwrap_or_else(|p| p.into_inner()), Instant::now())
    }

    /// Every room name the scanners have sent, spelled their way.
    pub fn reported_rooms(&self) -> Vec<String> {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).scanners.keys().cloned().collect()
    }

    /// The floors in use, for a recording.
    pub fn floors(&self) -> Floors {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).floors.clone()
    }

    pub fn entity_id(&self) -> &str {
        &self.entity_id
    }
}

#[cfg(test)]
fn parse_room_floors(s: &str) -> Option<HashMap<String, FloorInfo>> {
    let map: HashMap<String, FloorInfo> = s
        .split(',')
        .filter_map(|pair| {
            let (room, floor) = pair.split_once('=')?;
            let (room, floor) = (room.trim(), floor.trim());
            let info = FloorInfo { id: floor.to_string(), level: floor.parse().ok() };
            (!room.is_empty() && !floor.is_empty()).then(|| (room.to_string(), info))
        })
        .collect();
    (!map.is_empty()).then_some(map)
}

/// Rooms (by name and alias) on a floor, and the floors' heights, from the
/// house in the database.
pub fn floors_from_home(home: &Home) -> Floors {
    let levels: HashMap<i64, Option<i64>> = home.floors.iter().map(|f| (f.id, f.level)).collect();
    let mut out = HashMap::new();
    for r in &home.rooms {
        let Some(fid) = r.floor_id else { continue };
        let Some(level) = levels.get(&fid) else { continue };
        let info = FloorInfo { id: fid.to_string(), level: *level };
        for n in std::iter::once(&r.name).chain(&r.aliases) {
            out.insert(n.clone(), info.clone());
        }
    }
    let storeys = Storeys::new(home.floors.iter().filter_map(|f| Some((f.level?, f.height_m?))));
    Floors { rooms: out, storeys }
}

/// `"moving"`, `"still"` (a stale "moving" counts as still) or `null` when the
/// phone never reported motion, plus how long ago it last reported.
fn motion_json(m: Option<Motion>, now: Instant) -> Value {
    match m {
        None => Value::Null,
        Some(m) => json!({
            "state": if m.allows_switch(now) { "moving" } else { "still" },
            "age_s": now.saturating_duration_since(m.at).as_secs(),
            "climb_m": m.climb.map(|c| (c * 10.0).round() / 10.0),
        }),
    }
}

pub(crate) fn norm_beacon(s: &str) -> String {
    let t = s.trim().to_lowercase();
    if t.is_empty() { "default".to_string() } else { t.chars().take(48).collect() }
}

/// Whether two names mean the same room (see [room_key]).
fn same_room(a: &str, b: &str) -> bool {
    a == b || room_key(a) == room_key(b)
}

pub(super) fn slugify(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>()
        .split('_')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("_")
}

/// `"Enoch Carter"` -> `"sensor.homevoice_room_enoch_carter"`.
pub fn person_entity_id(person: &str) -> String {
    let slug = slugify(person);
    if slug.is_empty() {
        "sensor.homevoice_room".to_string()
    } else {
        format!("sensor.homevoice_room_{slug}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_first_room_and_requires_hysteresis_plus_hold_to_switch() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();

        let u1 = p.record_at("7a3f-19b2", "Office", -58.0, 0.0, t0);
        assert_eq!(u1.room.as_deref(), Some("Office"));
        assert!(u1.changed);

        let u2 = p.record_at("7a3f-19b2", "Family Room", -56.0, 0.0, t0 + Duration::from_secs(1));
        assert_eq!(u2.room.as_deref(), Some("Office"));
        assert!(!u2.changed);

        let u3 = p.record_at("7a3f-19b2", "Family Room", -48.0, 0.0, t0 + Duration::from_secs(2));
        assert_eq!(u3.room.as_deref(), Some("Office"));
        assert!(!u3.changed);

        let u4 = p.record_at("7a3f-19b2", "Family Room", -48.0, 0.0, t0 + Duration::from_secs(5));
        assert_eq!(u4.room.as_deref(), Some("Family Room"));
        assert!(u4.changed);
    }

    /// Looking at presence (another phone's report, the People screen) can be
    /// what notices a move. The move still has to be announced, or Home
    /// Assistant never hears that the person left the old room.
    #[test]
    fn a_move_first_seen_by_a_read_is_still_announced() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        p.record_at("1111-2222", "Office", -58.0, 0.0, t0);
        p.record_at("1111-2222", "Kitchen", -40.0, 0.0, at(1));
        // Another phone reports after the shortest stay: this settles the move.
        let other = p.record_at("3333-4444", "Den", -50.0, 0.0, at(5));
        assert_eq!(other.occupants.get("1111-2222").map(String::as_str), Some("Kitchen"));
        let u = p.record_at("1111-2222", "Kitchen", -40.0, 0.0, at(6));
        assert_eq!(u.room.as_deref(), Some("Kitchen"));
        assert!(u.changed, "the move was never announced");
        assert!(!p.record_at("1111-2222", "Kitchen", -40.0, 0.0, at(7)).changed, "announced once");
    }

    /// Two bedrooms side by side: a room is kept for 5 s, then the one still
    /// louder is taken without waiting for another report.
    #[test]
    fn a_room_is_kept_for_the_shortest_stay() {
        let p = Presence::new_for_test();
        let b = "1111-2222";
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        p.set_motion_at(b, Some(true), None, t0);
        p.record_at(b, "View Room", -80.0, 0.0, t0);
        p.record_at(b, "Master Bedroom", -50.0, 0.0, at(5_000));
        assert!(p.record_at(b, "Master Bedroom", -50.0, 0.0, at(7_000)).changed, "in at 7 s");
        // Straight back: louder for over 2 s, but only 4 s after the last change.
        for ms in [7_500, 8_500, 9_500, 10_500, 11_000] {
            let u = p.record_at(b, "View Room", -30.0, 0.0, at(ms));
            assert_eq!(u.room.as_deref(), Some("Master Bedroom"));
        }
        assert!(!p.recheck_at(b, at(11_900)).unwrap().changed);
        let u = p.recheck_at(b, at(12_000)).unwrap();
        assert!(u.changed);
        assert_eq!(u.room.as_deref(), Some("View Room"));
        assert!(p.recheck_at("9999-9999", at(12_000)).is_none());
    }

    /// Heard briefly by the next room on the way past: no change at all.
    #[test]
    fn a_room_that_fades_during_the_stay_is_not_taken() {
        let p = Presence::new_for_test();
        let b = "1111-2222";
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        p.set_motion_at(b, Some(true), None, t0);
        p.record_at(b, "Master Bedroom", -60.0, 0.0, t0);
        p.record_at(b, "View Room", -50.0, 0.0, at(500));
        p.record_at(b, "View Room", -50.0, 0.0, at(3_000));
        for ms in [3_500, 4_000, 4_500] {
            p.record_at(b, "Master Bedroom", -40.0, 0.0, at(ms));
        }
        let u = p.recheck_at(b, at(5_050)).unwrap();
        assert_eq!((u.room.as_deref(), u.changed), (Some("Master Bedroom"), false));
    }

    #[test]
    fn tracks_multiple_family_members_independently() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        p.register_person("1111-2222", "Enoch");
        p.register_person("3333-4444", "Sarah");

        p.record_at("1111-2222", "Office", -54.0, 0.0, t0);
        let u_sarah = p.record_at("3333-4444", "Kitchen", -52.0, 0.0, t0);

        assert_eq!(p.room_for_at(Some("1111-2222"), t0).as_deref(), Some("Office"));
        assert_eq!(p.room_for_at(Some("3333-4444"), t0).as_deref(), Some("Kitchen"));
        assert_eq!(u_sarah.occupants.get("Enoch").map(String::as_str), Some("Office"));
        assert_eq!(u_sarah.occupants.get("Sarah").map(String::as_str), Some("Kitchen"));
        assert_eq!(person_entity_id("Enoch"), "sensor.homevoice_room_enoch");
    }

    #[test]
    fn entering_occupied_bedroom_flags_others_in_room_even_hours_later() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        p.register_person("1111-2222", "Enoch");
        p.register_person("3333-4444", "Sarah");

        // Sarah goes to bed at 10 PM; phone sits quiet on nightstand for 2 hours.
        let u_sarah = p.record_at("3333-4444", "Master Bedroom", -55.0, 0.0, t0);
        assert!(u_sarah.others_in_room.is_empty());

        // Enoch walks in 2 hours later: Sarah is still in Master Bedroom!
        let u_enoch = p.record_at("1111-2222", "Master Bedroom", -52.0, 0.0, t0 + Duration::from_secs(7200));
        assert_eq!(u_enoch.room.as_deref(), Some("Master Bedroom"));
        assert_eq!(u_enoch.others_in_room, vec!["Sarah".to_string()]);
    }

    #[test]
    fn leaving_home_clears_a_room_once_the_phone_is_quiet() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        p.register_person("1111-2222", "Enoch");
        p.register_person("3333-4444", "Sarah");
        p.record_at("1111-2222", "Office", -54.0, 0.0, t0);
        p.record_at("3333-4444", "Kitchen", -52.0, 0.0, t0);
        assert_eq!(p.names(), ["Enoch", "Sarah"]);

        // Still heard, such as on the driveway.
        let (gone, heard) = p.left_home_at(|n| n == "Sarah", t0 + Duration::from_secs(5));
        assert!(gone.is_empty() && heard);

        let later = t0 + Duration::from_secs(60);
        let (gone, heard) = p.left_home_at(|n| n == "Sarah", later);
        assert_eq!(gone.iter().map(|u| u.person.as_deref()).collect::<Vec<_>>(), [Some("Sarah")]);
        assert!(!heard);
        assert_eq!(p.room_for_at(Some("3333-4444"), later), None);
        assert_eq!(p.room_for_at(Some("1111-2222"), later).as_deref(), Some("Office"));

        // Hills on the way don't put her back; a scanner that hears her does.
        p.set_motion_at("3333-4444", Some(true), Some(30.0), later);
        assert_eq!(p.recheck_at("3333-4444", later + Duration::from_secs(20)).unwrap().room, None);
        let back = p.record_at("3333-4444", "Office", -50.0, 0.0, later + Duration::from_secs(900));
        assert_eq!(back.room.as_deref(), Some("Office"));
    }

    #[test]
    fn only_names_are_saved_and_forget_removes_the_phone() {
        let saved = vec![Phone { beacon: "1111-2222".into(), name: "Enoch".into(), custom: false }];
        let p = Presence::new("sensor.x".into(), saved);
        let v = p.people();
        assert_eq!(v["people"][0]["person"], "Enoch");
        assert!(v["people"][0]["room"].is_null(), "rooms are not restored");
        assert!(v["people"][0]["last_heard_s"].is_null());

        let t0 = Instant::now();
        p.register_person("3333-4444", "Old phone");
        p.record_at("3333-4444", "Loft", -60.0, 0.0, t0);
        assert_eq!(
            p.take_writes(),
            vec![PhoneWrite::Save(Phone { beacon: "3333-4444".into(), name: "Old phone".into(), custom: false })]
        );
        p.record_at("3333-4444", "Office", -50.0, 0.0, t0);
        p.register_person("3333-4444", "Old phone");
        assert!(p.take_writes().is_empty(), "rooms and repeats write nothing");

        p.register_person("1111-2222", "Enoch C");
        // A name set by hand sticks over the phone's own.
        assert!(p.set_name("1111-2222", "Dad"));
        p.register_person("1111-2222", "Pixel 9");
        assert!(!p.set_name("9999-0000", "Nobody"));
        assert_eq!(
            p.take_writes(),
            vec![PhoneWrite::Save(Phone { beacon: "1111-2222".into(), name: "Dad".into(), custom: true })],
            "only the latest name for a phone is queued"
        );
        assert_eq!(p.people()["people"][0]["custom_name"], true);

        assert!(p.forget("3333-4444"));
        assert!(!p.forget("3333-4444"));
        assert_eq!(p.take_writes(), vec![PhoneWrite::Remove("3333-4444".into())]);
        assert_eq!(p.people()["people"].as_array().unwrap().len(), 1);
        assert!(p.people()["changes"].as_array().unwrap().iter().all(|c| c["beacon"] != "3333-4444"));

        // Handing naming back: the phone's next registration wins again.
        assert!(p.set_name("1111-2222", ""));
        assert_eq!(
            p.take_writes(),
            vec![PhoneWrite::Save(Phone { beacon: "1111-2222".into(), name: "Dad".into(), custom: false })]
        );
        p.register_person("1111-2222", "Enoch");
        assert_eq!(p.people()["people"][0]["person"], "Enoch");
    }

    #[test]
    fn people_lists_every_phone_with_its_scanners() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        p.register_person("1111-2222", "Enoch");
        p.record_at("1111-2222", "Office", -54.0, 0.0, t0);
        p.record_at("1111-2222", "Loft", -80.0, 0.0, t0);
        p.record_at("3333-4444", "Kitchen", -60.0, 0.0, t0);

        let v = p.people_at(t0 + Duration::from_secs(40));
        let people = v["people"].as_array().unwrap();
        assert_eq!(people.len(), 2);
        assert_eq!(people[0]["person"], "Enoch");
        assert_eq!(people[0]["room"], "Office");
        assert_eq!(people[0]["scanners"][0]["room"], "Office");
        assert_eq!(people[0]["scanners"][1]["room"], "Loft");
        assert_eq!(people[0]["scanners"][0]["fresh"], false);
        assert_eq!(people[0]["last_heard_s"], 40);
        assert!(people[1]["person"].is_null());
        assert_eq!(people[1]["room"], "Kitchen");

        let scanners = v["scanners"].as_array().unwrap();
        let rooms: Vec<&str> = scanners.iter().map(|s| s["room"].as_str().unwrap()).collect();
        assert_eq!(rooms, ["Kitchen", "Loft", "Office"]);
        assert_eq!(scanners[1]["person"], "Enoch");
        assert_eq!(scanners[1]["last_report_s"], 40);
        assert_eq!(scanners[1]["reports"], 1);

        // Newest first: Kitchen's phone arrived after Enoch reached the Office.
        let changes = v["changes"].as_array().unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0]["to"], "Kitchen");
        assert_eq!(changes[1]["person"], "Enoch");
        assert!(changes[1]["from"].is_null());

        p.mark_away("1111-2222");
        let v = p.people_at(t0 + Duration::from_secs(41));
        assert_eq!(v["changes"][0]["from"], "Office");
        assert!(v["changes"][0]["to"].is_null());
    }

    #[test]
    fn a_beacon_turned_off_leaves_its_room_until_it_is_heard_again() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let b = "1111-2222";
        p.record_at(b, "Office", -50.0, 0.0, t0);
        let u = p.beacon_off_at(b, at(1));
        assert!(u.changed && u.room.is_none() && u.occupants.is_empty());
        assert!(p.is_off(b));
        // A report that was still on its way doesn't put it back.
        let u = p.record_at(b, "Office", -50.0, 0.0, at(3));
        assert!(!u.changed && u.room.is_none() && p.is_off(b));
        // Said twice: nothing new to tell.
        assert!(!p.beacon_off_at(b, at(4)).changed);
        // Back on.
        let u = p.record_at(b, "Office", -50.0, 0.0, at(20));
        assert_eq!((u.changed, u.room.as_deref()), (true, Some("Office")));
        assert!(!p.is_off(b));
        // "I'm here" counts with the beacon off too.
        p.beacon_off_at(b, at(21));
        p.set_room_at(b, "Kitchen", at(22));
        assert!(!p.is_off(b));
        // A phone nobody has heard of isn't added.
        assert!(!p.beacon_off_at("9999-9999", at(23)).changed);
        assert_eq!(p.people_at(at(23))["people"].as_array().unwrap().len(), 1);
    }

    /// Reports from both rooms every second for `secs`, and the room after that.
    fn hear_both(p: &Presence, b: &str, cur: (&str, f64), other: (&str, f64), from: Instant, secs: u64) -> Option<String> {
        let mut room = None;
        for s in 0..=secs {
            p.record_at(b, cur.0, cur.1, 0.0, from + Duration::from_secs(s));
            room = p.record_at(b, other.0, other.1, 0.0, from + Duration::from_secs(s)).room;
        }
        room
    }

    #[test]
    fn a_still_phone_keeps_its_room_on_a_small_or_short_lead() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let b = "1111-2222";
        p.record_at(b, "Master Bedroom", -70.0, 0.0, t0);
        assert!(p.set_motion_at(b, Some(false), None, t0));
        let (cur, at) = (("Master Bedroom", -70.0), |s| t0 + Duration::from_secs(s));
        // 7 dB is within what a phone on a table swings by, however long it lasts.
        assert_eq!(hear_both(&p, b, cur, ("Loft", -63.0), t0, 200).as_deref(), Some("Master Bedroom"));
        assert_eq!(p.people_at(at(200))["people"][0]["motion"]["state"], "still");
        // 10 dB, but not for long, twice.
        for from in [201, 241] {
            assert_eq!(hear_both(&p, b, cur, ("Loft", -60.0), at(from), 12).as_deref(), Some("Master Bedroom"));
            assert_eq!(hear_both(&p, b, cur, ("Loft", -66.0), at(from + 13), 20).as_deref(), Some("Master Bedroom"));
        }
    }

    #[test]
    fn a_phone_that_missed_the_steps_next_door_still_gets_there() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        house(&p);
        let b = "1111-2222";
        p.record_at(b, "Loft", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(false), Some(0.0), t0);
        let next_door = hear_both(&p, b, ("Loft", -80.0), ("Master Bedroom", -68.0), t0 + Duration::from_secs(60), 30);
        assert_eq!(next_door.as_deref(), Some("Master Bedroom"));
        // The room below comes through the floor just as loud: that takes stairs.
        let below = hear_both(&p, b, ("Master Bedroom", -80.0), ("Family Room", -70.0), t0 + Duration::from_secs(120), 120);
        assert_eq!(below.as_deref(), Some("Master Bedroom"));
    }

    /// Going back and forth between the View Room and the bedroom next door, as
    /// recorded: 20 s in each, and the phone in the hand said "still".
    #[test]
    fn the_scanners_notice_a_phone_that_says_still_being_carried() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        p.set_floors(parse_room_floors("View Room=2,Master Bedroom=2,Family Room=1,Office=0").unwrap());
        let b = "1111-2222";
        p.record_at(b, "View Room", -70.0, 0.0, t0);
        p.set_motion_at(b, Some(false), Some(0.0), t0);
        // Even when it has been still for long.
        let start = t0 + STILL_SURE;
        let noise = [3.0, -4.0, 0.0, 5.0, -2.0, -3.0, 1.0];
        let mut wrong = Vec::new();
        for s in 0..200u64 {
            let bedroom = s >= 40 && (s / 20) % 2 == 0;
            let levels = if bedroom {
                [("View Room", -80.0), ("Master Bedroom", -72.0), ("Family Room", -85.0)]
            } else {
                [("View Room", -70.0), ("Master Bedroom", -85.0), ("Family Room", -71.0)]
            };
            let mut room = None;
            for (i, (scanner, level)) in levels.into_iter().enumerate() {
                let at = start + Duration::from_millis(s * 1000 + i as u64 * 100);
                room = p.record_at(b, scanner, level + noise[(s as usize + 2 * i) % 7], 0.0, at).room;
            }
            let want = if bedroom { "Master Bedroom" } else { "View Room" };
            if room.as_deref() != Some(want) {
                wrong.push(s);
            }
        }
        // Up to 10 s after each of the 8 changes, and never in between.
        assert!(wrong.iter().all(|s| *s >= 40 && s % 20 < 10), "{wrong:?}");
    }

    /// Two scanners that hear a phone on a table equally well, for an hour.
    #[test]
    fn noise_is_not_a_phone_being_carried() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        p.set_floors(parse_room_floors("View Room=2,Master Bedroom=2").unwrap());
        let b = "1111-2222";
        p.record_at(b, "Master Bedroom", -78.0, 0.0, t0);
        p.set_motion_at(b, Some(false), None, t0);
        // A plain pseudo-random walk through -8..=8 dB.
        let mut x = 7u32;
        for s in 0..3600u64 {
            for room in ["Master Bedroom", "View Room"] {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let off = f64::from((x >> 16) % 17) - 8.0;
                let u = p.record_at(b, room, -78.0 + off, 0.0, t0 + Duration::from_secs(s));
                assert_eq!(u.room.as_deref(), Some("Master Bedroom"), "{s} s");
            }
        }
    }

    #[test]
    fn five_minutes_of_still_is_believed_until_the_next_steps() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let b = "1111-2222";
        p.record_at(b, "Loft", -70.0, 0.0, t0);
        // "Still" said again doesn't start the five minutes over.
        p.set_motion_at(b, Some(false), None, t0);
        p.set_motion_at(b, Some(false), None, at(200));
        let (cur, other) = (("Loft", -70.0), ("Master Bedroom", -60.0));
        assert_eq!(hear_both(&p, b, cur, other, at(301), 120).as_deref(), Some("Loft"));
        p.set_motion_at(b, Some(true), None, at(430));
        assert_eq!(hear_both(&p, b, cur, other, at(431), 5).as_deref(), Some("Master Bedroom"));
    }

    #[test]
    fn stairs_change_the_room_before_a_scanner_there_hears_the_phone() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        p.set_floors(parse_room_floors("View Room=2,Master Bedroom=2,Family Room=1,Kitchen=1,Office=0").unwrap());
        // Every scanner has heard someone at some time. The Kitchen has none.
        for room in ["Master Bedroom", "Family Room", "Office"] {
            p.record_at("9999-9999", room, -60.0, 0.0, t0);
        }
        let b = "1111-2222";
        p.record_at(b, "View Room", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(false), None, t0);
        let climbed = |s, m| {
            p.set_motion_at(b, Some(true), Some(m), at(s));
            p.recheck_at(b, at(s));
            p.recheck_at(b, at(s) + FLIGHT_FOR).unwrap().room
        };
        assert_eq!(climbed(400, -1.5).as_deref(), Some("View Room"));
        assert_eq!(climbed(403, -2.0).as_deref(), Some("Family Room"));
        assert_eq!(climbed(420, -4.8).as_deref(), Some("Office"));
        // Two rooms upstairs: that takes a scanner to tell.
        p.set_motion_at(b, Some(false), Some(-5.6), at(450));
        assert_eq!(climbed(600, 5.6).as_deref(), Some("Office"));
        assert_eq!(p.record_at(b, "Master Bedroom", -80.0, 0.0, at(603)).room.as_deref(), Some("Master Bedroom"));
    }

    /// Recorded on a drive, with the phone still reporting its climb: the room
    /// went back and forth between floors in an empty house.
    #[test]
    fn hills_on_a_drive_are_not_stairs() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        p.set_floors(parse_room_floors("View Room=2,Family Room=1,Office=0").unwrap());
        for room in ["View Room", "Family Room", "Office"] {
            p.record_at("9999-9999", room, -60.0, 0.0, t0);
        }
        let b = "1111-2222";
        p.record_at(b, "Office", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(false), None, t0);
        for (s, m) in [(2000, 0.0), (2010, 2.5), (2100, 11.8), (2200, -59.7)] {
            p.set_motion_at(b, Some(true), Some(m), at(s));
            p.recheck_at(b, at(s));
            assert_eq!(p.recheck_at(b, at(s) + FLIGHT_FOR).unwrap().room.as_deref(), Some("Office"));
        }
        // Back home the hills still count, but the scanner there wins as from any
        // wrong room.
        let home = (0..=OVERRIDE_FOR.as_secs() + 1).map(|i| p.record_at(b, "Family Room", -60.0, 0.0, at(3000 + i)).room);
        assert_eq!(home.last().flatten().as_deref(), Some("Family Room"));
    }

    /// Recorded going down from the View Room: halfway, the readings looked most
    /// like the Master Bedroom's.
    #[test]
    fn the_room_next_door_is_not_taken_on_the_stairs() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        p.set_floors(parse_room_floors("View Room=2,Master Bedroom=2,Family Room=1").unwrap());
        let b = "1111-2222";
        p.record_at(b, "View Room", -75.0, 0.0, t0);
        p.set_motion_at(b, Some(true), Some(0.0), at(1));
        for (s, m) in [(2, -1.0), (5, -1.5)] {
            p.set_motion_at(b, Some(true), Some(m), at(s));
            for s in s..s + 3 {
                p.record_at(b, "View Room", -90.0, 0.0, at(s));
                assert_eq!(p.record_at(b, "Master Bedroom", -80.0, 0.0, at(s)).room.as_deref(), Some("View Room"), "{s} s");
            }
        }
        // Not stairs after all: the climb stays there, and the room may change.
        for s in 8..16 {
            p.record_at(b, "View Room", -90.0, 0.0, at(s));
            p.record_at(b, "Master Bedroom", -80.0, 0.0, at(s));
        }
        assert_eq!(p.room_for_at(Some(b), at(16)).as_deref(), Some("Master Bedroom"));
    }

    /// Climbs as recorded from a phone in someone's hand on one floor.
    #[test]
    fn a_jumpy_barometer_is_not_stairs() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        p.set_floors(parse_room_floors("Family Room=1,Office=0").unwrap());
        let b = "1111-2222";
        p.record_at(b, "Family Room", -85.0, 0.0, t0);
        p.record_at(b, "Office", -92.0, 0.0, t0);
        for (ms, m) in [(700, -0.5), (1500, -1.85), (1600, -3.19), (2000, -1.79), (2100, -0.66), (2500, -3.97), (2800, -0.99), (2900, 1.82), (3100, 2.95), (3300, 2.02), (3900, 1.02), (12_700, -2.5), (12_800, -0.96)] {
            let at = t0 + Duration::from_millis(ms);
            p.set_motion_at(b, Some(true), Some(m), at);
            for later in [0, 90] {
                assert_eq!(p.recheck_at(b, at + Duration::from_millis(later)).unwrap().room.as_deref(), Some("Family Room"), "{ms} ms");
            }
        }
    }

    #[test]
    fn a_still_phone_nobody_hears_well_stays_in_its_room() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        house(&p);
        let b = "1111-2222";
        p.record_at(b, "Master Bedroom", -80.0, 0.0, t0);
        p.set_motion_at(b, Some(false), None, t0);
        // On the nightstand its own scanner doesn't hear it; the next one barely.
        for s in 40..280 {
            let u = p.record_at(b, "Loft", -86.0, 0.0, t0 + Duration::from_secs(s));
            assert_eq!(u.room.as_deref(), Some("Master Bedroom"), "{s} s");
        }
    }

    #[test]
    fn a_phone_without_step_permission_goes_by_signal_alone() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let b = "1111-2222";
        p.record_at(b, "Family Room", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(false), None, t0);
        assert!(p.set_motion_at(b, None, None, t0 + Duration::from_secs(1)));
        assert_eq!(hear_both(&p, b, ("Family Room", -60.0), ("Loft", -50.0), t0 + Duration::from_secs(2), 5).as_deref(), Some("Loft"));
    }

    #[test]
    fn moving_phone_switches_as_fast_as_before() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let b = "1111-2222";
        p.record_at(b, "Family Room", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(false), None, t0);
        assert!(p.set_motion_at(b, Some(true), None, t0 + Duration::from_secs(10)));
        assert!(!p.set_motion_at(b, Some(true), None, t0 + Duration::from_secs(10)), "repeat is not a change");
        let u = p.record_at(b, "Loft", -45.0, 0.0, t0 + Duration::from_secs(11));
        assert_eq!(u.room.as_deref(), Some("Family Room"), "hold time still applies");
        let u = p.record_at(b, "Loft", -45.0, 0.0, t0 + Duration::from_secs(13));
        assert_eq!(u.room.as_deref(), Some("Loft"));
        assert!(u.changed);
    }

    #[test]
    fn lost_still_report_expires_moving() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let b = "1111-2222";
        p.record_at(b, "Family Room", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(true), None, t0);
        let later = t0 + MOVING_EXPIRES + Duration::from_secs(1);
        p.record_at(b, "Loft", -45.0, 0.0, later);
        let u = p.record_at(b, "Loft", -45.0, 0.0, later + Duration::from_secs(5));
        assert_eq!(u.room.as_deref(), Some("Family Room"));
    }

    #[test]
    fn still_phone_with_no_room_yet_still_gets_one() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        p.set_motion_at("1111-2222", Some(false), None, t0);
        let u = p.record_at("1111-2222", "Office", -60.0, 0.0, t0);
        assert_eq!(u.room.as_deref(), Some("Office"));
    }

    fn house(p: &Presence) {
        // No levels, as Home Assistant gives them.
        let floors = [("Loft", "top"), ("Master Bedroom", "top"), ("family room", "main"), ("Office", "basement")];
        let rooms: HashMap<String, FloorInfo> =
            floors.iter().map(|(r, f)| (r.to_string(), FloorInfo { id: f.to_string(), level: None })).collect();
        p.set_floors(rooms);
    }

    #[test]
    fn walking_without_stairs_stays_on_the_same_floor() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        house(&p);
        let b = "1111-2222";
        p.record_at(b, "Loft", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(true), Some(0.0), t0);
        // Family Room (a floor down) is much louder, but the phone hasn't climbed.
        for s in 1..6 {
            let u = p.record_at(b, "Family Room", -45.0, 0.0, t0 + Duration::from_secs(s));
            assert_eq!(u.room.as_deref(), Some("Loft"));
        }
        // Master Bedroom is on the same floor, so it can win.
        p.record_at(b, "Master Bedroom", -50.0, 0.0, t0 + Duration::from_secs(6));
        let u = p.record_at(b, "Master Bedroom", -50.0, 0.0, t0 + Duration::from_secs(9));
        assert_eq!(u.room.as_deref(), Some("Master Bedroom"));
    }

    #[test]
    fn taking_the_stairs_allows_only_another_floor() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        house(&p);
        let b = "1111-2222";
        p.record_at(b, "Loft", -55.0, 0.0, t0);
        p.set_motion_at(b, Some(true), Some(0.0), t0);
        // Down the stairs: about 3 m lower.
        p.set_motion_at(b, Some(true), Some(-3.1), t0 + Duration::from_secs(4));
        p.record_at(b, "Master Bedroom", -50.0, 0.0, t0 + Duration::from_secs(5));
        p.record_at(b, "Family Room", -52.0, 0.0, t0 + Duration::from_secs(5));
        let u = p.record_at(b, "Family Room", -52.0, 0.0, t0 + Duration::from_secs(8));
        assert_eq!(u.room.as_deref(), Some("Family Room"), "Master Bedroom is louder but upstairs");
        // Now on the main floor: walking on without stairs keeps it there.
        p.record_at(b, "Loft", -40.0, 0.0, t0 + Duration::from_secs(9));
        let u = p.record_at(b, "Loft", -40.0, 0.0, t0 + Duration::from_secs(12));
        assert_eq!(u.room.as_deref(), Some("Family Room"));
        let v = p.people_at(t0 + Duration::from_secs(12));
        assert_eq!(v["people"][0]["motion"]["climb_m"], -3.1);
        assert_eq!(v["floors"]["office"]["id"], "basement");
    }

    #[test]
    fn rooms_without_a_floor_or_phones_without_a_barometer_are_not_gated() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        house(&p);
        p.record_at("1111-2222", "Loft", -60.0, 0.0, t0);
        p.set_motion_at("1111-2222", Some(true), None, t0);
        p.record_at("1111-2222", "Family Room", -45.0, 0.0, t0 + Duration::from_secs(1));
        let u = p.record_at("1111-2222", "Family Room", -45.0, 0.0, t0 + Duration::from_secs(5));
        assert_eq!(u.room.as_deref(), Some("Family Room"));

        p.record_at("3333-4444", "Loft", -60.0, 0.0, t0);
        p.set_motion_at("3333-4444", Some(true), Some(0.0), t0);
        p.record_at("3333-4444", "Garage", -45.0, 0.0, t0 + Duration::from_secs(1));
        let u = p.record_at("3333-4444", "Garage", -45.0, 0.0, t0 + Duration::from_secs(5));
        assert_eq!(u.room.as_deref(), Some("Garage"));
    }

    #[test]
    fn room_floors_env_parses() {
        let m = parse_room_floors(" Loft = 2 ,Office=basement,bad, =x").unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m["Loft"], FloorInfo { id: "2".into(), level: Some(2) });
        assert_eq!(m["Office"].level, None);
        assert!(parse_room_floors("").is_none());
    }

    #[test]
    fn known_levels_tell_up_from_down() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        p.set_floors(parse_room_floors("Loft=2,Master Bedroom=2,Family Room=1,Office=0").unwrap());
        let b = "1111-2222";
        p.record_at(b, "Family Room", -55.0, 0.0, t0);
        p.set_motion_at(b, Some(true), Some(0.0), t0);
        // Up the stairs: the basement Office can't be it, even if it is loudest.
        p.set_motion_at(b, Some(true), Some(3.0), t0 + Duration::from_secs(4));
        p.record_at(b, "Office", -45.0, 0.0, t0 + Duration::from_secs(6));
        let u = p.record_at(b, "Loft", -60.0, 0.0, t0 + Duration::from_secs(6));
        assert_eq!(u.room.as_deref(), Some("Loft"));
    }

    #[test]
    fn floors_come_from_the_house() {
        let home: Home = serde_json::from_value(json!({
            "floors": [
                { "id": 1, "house_id": 1, "name": "Main", "level": 0, "height_m": 2.5 },
                { "id": 2, "house_id": 1, "name": "Up", "level": 1 },
                { "id": 3, "house_id": 1, "name": "Attic", "level": 2, "height_m": 40.0 },
            ],
            "rooms": [
                { "id": 1, "name": "Family Room", "floor_id": 1, "floor": "Main", "aliases": ["den"] },
                { "id": 2, "name": "Loft", "floor_id": 2, "floor": "Up", "aliases": [] },
                { "id": 3, "name": "Garage", "floor_id": null, "floor": null },
            ],
            "devices": [],
            "synced_at": null
        }))
        .unwrap();
        let m = floors_from_home(&home);
        assert_eq!(m.rooms.len(), 3);
        assert_eq!(m.rooms["den"], FloorInfo { id: "1".into(), level: Some(0) });
        assert_eq!(m.rooms["Loft"].level, Some(1));
        // Only known, sensible heights.
        assert_eq!(m.storeys, Storeys::new([(0, 2.5)]));
    }

    #[test]
    fn default_storeys_need_what_the_fixed_rule_did() {
        let s = Storeys::default();
        assert!((s.needed(0, 1) - 1.8).abs() < 1e-9);
        assert!((s.needed(0, 2) - 4.6).abs() < 1e-9);
        assert!((s.needed(2, 0) - 4.6).abs() < 1e-9);
        assert!((s.one_flight(None, true) - 1.8).abs() < 1e-9);
        let s = Storeys::new([(0, 2.4), (1, 2.6)]);
        assert!((s.between(0, 2) - 5.0).abs() < 1e-9);
        assert!((s.between(2, 1) + 2.6).abs() < 1e-9);
        // Basement flight: 2.4 m, of which 1.8 / 2.8 counts.
        assert!((s.needed(1, 0) - 2.4 * FLIGHT_SHARE).abs() < 1e-9);
        assert!((s.one_flight(None, false) - 2.4 * FLIGHT_SHARE).abs() < 1e-9);
    }

    /// Basement, main floor, upstairs, with short measured storeys like the
    /// 2.4 m flight the phone logged.
    fn measured_floors(p: &Presence) {
        let rooms = parse_room_floors("Office=0,Family Room=1,Kitchen=1,Loft=2").unwrap();
        p.set_floors(Floors { rooms, storeys: Storeys::new([(0, 2.4), (1, 2.5)]) });
    }

    #[test]
    fn measured_heights_let_two_short_flights_through() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        measured_floors(&p);
        let b = "1111-2222";
        p.record_at(b, "Office", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(true), Some(0.0), t0);
        // 4.2 m: short of the 4.6 m two 2.8 m storeys would need.
        p.set_motion_at(b, Some(true), Some(4.2), t0 + Duration::from_secs(20));
        let u = p.record_at(b, "Loft", -60.0, 0.0, t0 + Duration::from_secs(22));
        assert_eq!(u.room.as_deref(), Some("Loft"));
    }

    #[test]
    fn measured_heights_still_stop_one_flight_skipping_a_floor() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        measured_floors(&p);
        let b = "1111-2222";
        p.record_at(b, "Office", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(true), Some(0.0), at(1));
        p.set_motion_at(b, Some(true), Some(2.5), at(10));
        assert_ne!(p.record_at(b, "Loft", -55.0, 0.0, at(12)).room.as_deref(), Some("Loft"));
        assert_eq!(p.record_at(b, "Family Room", -75.0, 0.0, at(12)).room.as_deref(), Some("Family Room"));
        // From the main floor, the measured 2.5 m flight up counts at 1.6 m.
        p.set_motion_at(b, Some(true), Some(2.5 + 1.65), at(30));
        assert_eq!(p.record_at(b, "Loft", -70.0, 0.0, at(32)).room.as_deref(), Some("Loft"));
    }

    #[test]
    fn a_wrong_room_corrects_itself_past_the_gates() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        p.set_floors(parse_room_floors("Loft=2,Family Room=1").unwrap());
        let b = "1111-2222";
        // Wrongly placed in the Loft while actually sitting in the Family Room.
        p.record_at(b, "Loft", -70.0, 0.0, t0);
        p.set_motion_at(b, Some(false), Some(0.0), t0);
        let mut room = None;
        for s in 1..=25 {
            let at = t0 + Duration::from_secs(s);
            p.record_at(b, "Loft", -85.0, 0.0, at);
            room = p.record_at(b, "Family Room", -55.0, 0.0, at).room;
            if s < 20 {
                assert_eq!(room.as_deref(), Some("Loft"), "not before {OVERRIDE_FOR:?} at {s}s");
            }
        }
        assert_eq!(room.as_deref(), Some("Family Room"));
    }

    /// Between two rooms on one floor in a few steps, too few for the phone to
    /// notice: 2026-12-22, when it took over 20 s.
    #[test]
    fn the_room_next_door_is_taken_soon_even_when_the_phone_says_still() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        p.set_floors(parse_room_floors("View Room=2,Master Bedroom=2,Office=0").unwrap());
        let b = "1111-2222";
        p.record_at(b, "View Room", -74.0, 0.0, t0);
        p.set_motion_at(b, Some(false), Some(0.0), t0);
        assert_eq!(p.record_at(b, "Master Bedroom", -60.0, 0.0, at(10_000)).room.as_deref(), Some("View Room"));
        // One loud report isn't enough, however long ago.
        assert_eq!(p.record_at(b, "View Room", -76.0, 0.0, at(15_000)).room.as_deref(), Some("View Room"));
        assert_eq!(p.record_at(b, "Master Bedroom", -60.0, 0.0, at(15_500)).room.as_deref(), Some("Master Bedroom"));
    }

    /// The room someone just walked out of stops hearing them. Its last loud
    /// reading must not hold them there for 30 s.
    #[test]
    fn a_loud_room_left_behind_fades_while_walking() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let b = "1111-2222";
        p.set_motion_at(b, Some(true), None, t0);
        p.record_at(b, "Office", -62.0, 0.0, t0);
        let mut taken = None;
        for s in 1..30 {
            let u = p.record_at(b, "Hall", -80.0, 0.0, at(s));
            if u.changed {
                taken = Some(s);
                break;
            }
        }
        assert!(taken.is_some_and(|s| s <= 11), "{taken:?}");
        // Sitting still, a quiet spell changes nothing.
        let p = Presence::new_for_test();
        p.record_at(b, "Office", -62.0, 0.0, t0);
        p.set_motion_at(b, Some(false), None, t0);
        for s in 1..28 {
            assert_eq!(p.record_at(b, "Hall", -72.0, 0.0, at(s)).room.as_deref(), Some("Office"));
        }
    }

    /// Walk in, stop, and only then does the new room's signal rise.
    #[test]
    fn a_room_that_gets_louder_after_stopping_is_taken() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let b = "1111-2222";
        let walked = |p: &Presence| {
            p.set_floors(parse_room_floors("View Room=2,Master Bedroom=2,Family Room=1").unwrap());
            p.record_at(b, "View Room", -75.0, 0.0, t0);
            p.set_motion_at(b, Some(true), Some(0.0), at(1));
            p.set_motion_at(b, Some(false), Some(0.0), at(20));
        };
        // 7 dB louder: too little to get past a still phone's gate.
        let room = |p: &Presence, name: &str, from: u64| {
            for s in from..from + 6 {
                p.record_at(b, "View Room", -75.0, 0.0, at(s));
                p.record_at(b, name, -68.0, 0.0, at(s));
            }
            p.room_for_at(Some(b), at(from + 6))
        };
        let p = Presence::new_for_test();
        walked(&p);
        assert_eq!(room(&p, "Master Bedroom", 25).as_deref(), Some("Master Bedroom"));
        // No stairs were climbed, so another floor is still out.
        let p = Presence::new_for_test();
        walked(&p);
        assert_eq!(room(&p, "Family Room", 25).as_deref(), Some("View Room"));
        // Later the phone keeps its room, and a repeated "still" adds no time.
        let p = Presence::new_for_test();
        walked(&p);
        p.set_motion_at(b, Some(false), Some(0.0), at(70));
        assert_eq!(room(&p, "Master Bedroom", 85).as_deref(), Some("View Room"));
        // "I'm here" ends it: that room stays.
        let p = Presence::new_for_test();
        walked(&p);
        p.set_room_at(b, "View Room", at(22));
        assert_eq!(room(&p, "Master Bedroom", 25).as_deref(), Some("View Room"));
    }

    /// The faded reading of the room left must not come back on stopping.
    #[test]
    fn stopping_does_not_bring_back_the_room_left() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let b = "1111-2222";
        p.record_at(b, "Office", -62.0, 0.0, t0);
        p.set_motion_at(b, Some(true), None, t0);
        for s in 1..12 {
            p.record_at(b, "Hall", -80.0, 0.0, at(s));
        }
        p.set_motion_at(b, Some(false), None, at(12));
        for s in 12..28 {
            assert_eq!(p.record_at(b, "Hall", -80.0, 0.0, at(s)).room.as_deref(), Some("Hall"), "{s}");
        }
    }

    #[test]
    fn im_here_sets_the_room_and_restarts_the_stairs_count() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        p.set_floors(parse_room_floors("Loft=2,Master Bedroom=2,Family Room=1").unwrap());
        let b = "1111-2222";
        p.record_at(b, "Loft", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(true), Some(0.0), t0);
        p.set_motion_at(b, Some(true), Some(-3.0), t0 + Duration::from_secs(3));
        let u = p.set_room_at(b, "Family Room", t0 + Duration::from_secs(4)).unwrap();
        assert!(u.changed);
        assert_eq!(u.room.as_deref(), Some("Family Room"));
        // Walking on with no more stairs: only Family Room's floor counts.
        p.record_at(b, "Master Bedroom", -50.0, 0.0, t0 + Duration::from_secs(5));
        let u = p.record_at(b, "Master Bedroom", -50.0, 0.0, t0 + Duration::from_secs(8));
        assert_eq!(u.room.as_deref(), Some("Family Room"));
        assert!(p.set_room_at(b, " ", t0).is_none());
        assert_eq!(p.people_at(t0 + Duration::from_secs(8))["changes"][0]["to"], "Family Room");
    }

    #[test]
    fn faint_report_for_unknown_beacon_does_not_create_phantom_entry() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let u = p.record_at("aaaa-bbbb", "Office", -99.0, 0.0, t0);
        assert!(!u.changed);
        assert_eq!(u.room, None);
        let v = p.people_at(t0);
        assert!(v["people"].as_array().unwrap().is_empty());
        assert!(v["scanners"].as_array().unwrap().is_empty());
    }

    /// Basement, main floor, upstairs.
    fn three_floors(p: &Presence) {
        p.set_floors(parse_room_floors("Office=0,Family Room=1,Kitchen=1,Loft=2").unwrap());
    }

    /// The walk of 2026-12-20: up one flight from the Office, with the Loft's
    /// scanner louder than the Family Room's at the top of the stairs.
    #[test]
    fn one_flight_never_skips_a_floor() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        three_floors(&p);
        let b = "1111-2222";
        p.record_at(b, "Office", -69.0, 0.0, t0);
        p.set_motion_at(b, Some(false), Some(0.0), t0);
        p.set_motion_at(b, Some(true), Some(0.0), at(1));
        p.set_motion_at(b, Some(true), Some(2.0), at(8));
        p.record_at(b, "Office", -83.1, 0.0, at(9));
        assert_ne!(p.record_at(b, "Loft", -75.9, 0.0, at(10)).room.as_deref(), Some("Loft"));
        assert_eq!(p.record_at(b, "Family Room", -84.7, 0.0, at(10)).room.as_deref(), Some("Family Room"));
        // The top of the same flight doesn't count as a second one.
        p.set_motion_at(b, Some(true), Some(3.1), at(12));
        for s in 12..18 {
            assert_eq!(p.record_at(b, "Loft", -75.9, 0.0, at(s)).room.as_deref(), Some("Family Room"));
        }
        // A second flight does.
        p.set_motion_at(b, Some(true), Some(5.0), at(20));
        assert_eq!(p.record_at(b, "Loft", -70.0, 0.0, at(22)).room.as_deref(), Some("Loft"));
        // And back down, a floor at a time.
        p.set_motion_at(b, Some(true), Some(3.0), at(30));
        p.record_at(b, "Office", -60.0, 0.0, at(32));
        assert_eq!(p.record_at(b, "Family Room", -80.0, 0.0, at(32)).room.as_deref(), Some("Family Room"));
    }

    #[test]
    fn two_flights_reach_two_floors_up() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        three_floors(&p);
        let b = "1111-2222";
        p.record_at(b, "Office", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(true), Some(0.0), t0);
        p.set_motion_at(b, Some(true), Some(5.2), t0 + Duration::from_secs(20));
        let u = p.record_at(b, "Loft", -60.0, 0.0, t0 + Duration::from_secs(22));
        assert_eq!(u.room.as_deref(), Some("Loft"));
    }

    /// The walk's last report can be the first to show the stairs.
    #[test]
    fn stairs_in_the_last_report_still_count() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        three_floors(&p);
        let b = "1111-2222";
        p.record_at(b, "Family Room", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(false), Some(0.0), t0);
        p.set_motion_at(b, Some(true), Some(0.0), at(1));
        p.set_motion_at(b, Some(true), Some(-1.6), at(8));
        p.set_motion_at(b, Some(false), Some(-2.4), at(30));
        p.record_at(b, "Garage", -50.0, 0.0, at(31));
        assert_eq!(p.room_for_at(Some(b), at(31)).as_deref(), Some("Family Room"), "no known floor");
        assert_eq!(p.record_at(b, "Office", -70.0, 0.0, at(32)).room.as_deref(), Some("Office"));
        // Used up: still again means the room stays.
        for s in 33..40 {
            assert_eq!(p.record_at(b, "Family Room", -62.0, 0.0, at(s)).room.as_deref(), Some("Office"));
        }
    }

    #[test]
    fn unused_stairs_carry_into_the_next_walk() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        three_floors(&p);
        let b = "1111-2222";
        p.record_at(b, "Office", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(false), Some(0.0), t0);
        p.set_motion_at(b, Some(true), Some(0.0), at(1));
        // Upstairs before any scanner there heard the phone, a pause, and on.
        p.set_motion_at(b, Some(false), Some(2.7), at(30));
        p.set_motion_at(b, Some(true), Some(0.0), at(31));
        assert_eq!(p.record_at(b, "Kitchen", -75.0, 0.0, at(33)).room.as_deref(), Some("Kitchen"));
    }

    /// A phone in the Family Room that went "upstairs" in the hand.
    fn false_climb() -> (Presence, Instant) {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        three_floors(&p);
        let b = "1111-2222";
        p.record_at(b, "Family Room", -69.0, 0.0, t0);
        p.record_at(b, "Loft", -75.0, 0.0, t0);
        p.set_motion_at(b, Some(false), Some(0.0), t0);
        p.set_motion_at(b, Some(true), Some(1.5), at(10));
        p.climb_without_steps_at(b, true, at(10));
        p.set_motion_at(b, Some(true), Some(2.0), at(12));
        p.climb_without_steps_at(b, false, at(12));
        assert_eq!(p.recheck_at(b, at(15)).unwrap().room.as_deref(), Some("Loft"));
        assert!(p.why(b).starts_with("stairs"), "the log has the real reason: {}", p.why(b));
        (p, t0)
    }

    /// The evening of 2027-01-01: each false climb was added to the next, until
    /// the phone was metres above the roof and going down didn't count.
    #[test]
    fn false_climbs_do_not_add_up() {
        let (p, t0) = false_climb();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let b = "1111-2222";
        for n in 1..4 {
            p.set_motion_at(b, Some(false), Some(4.9), at(n * 100));
            p.set_motion_at(b, Some(true), Some(0.0), at(n * 100 + 50));
        }
        p.set_motion_at(b, Some(true), Some(-1.9), at(360));
        p.record_at(b, "Family Room", -69.0, 0.0, at(363));
        assert_eq!(p.room_for_at(Some(b), at(363)).as_deref(), Some("Family Room"));
    }

    #[test]
    fn a_leftover_climb_is_carried_once() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        three_floors(&p);
        let b = "1111-2222";
        p.record_at(b, "Office", -60.0, 0.0, t0);
        p.set_motion_at(b, Some(false), Some(0.0), t0);
        p.set_motion_at(b, Some(true), Some(0.0), at(1));
        p.set_motion_at(b, Some(false), Some(2.7), at(30));
        p.set_motion_at(b, Some(true), Some(0.0), at(31));
        p.set_motion_at(b, Some(false), Some(0.0), at(60));
        p.set_motion_at(b, Some(true), Some(0.0), at(61));
        assert_eq!(p.record_at(b, "Kitchen", -58.0, 0.0, at(64)).room.as_deref(), Some("Office"));
    }

    #[test]
    fn a_phone_back_at_its_height_never_left() {
        let (p, t0) = false_climb();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let b = "1111-2222";
        p.set_motion_at(b, Some(false), Some(1.3), at(40));
        let u = p.height_back_at(b, at(120)).unwrap();
        assert_eq!((u.room.as_deref(), u.changed), (Some("Family Room"), true));
        assert!(p.takes_back_climb(b, "Family Room", at(120)) && !p.takes_back_climb(b, "Loft", at(120)));
        // And it stays there.
        for s in 121..140 {
            assert_eq!(p.record_at(b, "Loft", -75.0, 0.0, at(s)).room.as_deref(), Some("Family Room"), "at {s}s");
            p.record_at(b, "Family Room", -69.0, 0.0, at(s));
        }
    }

    #[test]
    fn a_height_from_long_ago_changes_nothing() {
        let (p, t0) = false_climb();
        let b = "1111-2222";
        let late = t0 + HEIGHT_BACK_WITHIN + Duration::from_secs(20);
        assert!(p.height_back_at(b, late).is_none());
        assert_eq!(p.room_for_at(Some(b), late).as_deref(), Some("Loft"));
        assert!(!p.takes_back_climb(b, "Family Room", late));
        assert!(p.height_back_at("9999-9999", late).is_none(), "an unknown phone");
    }

    #[test]
    fn a_room_two_floors_away_takes_longer_to_override() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        three_floors(&p);
        let b = "1111-2222";
        p.record_at(b, "Office", -70.0, 0.0, t0);
        p.set_motion_at(b, Some(false), Some(0.0), t0);
        let mut room = None;
        for s in 1..=100 {
            room = p.record_at(b, "Loft", -55.0, 0.0, t0 + Duration::from_secs(s)).room;
            if s < 60 {
                assert_eq!(room.as_deref(), Some("Office"), "at {s}s");
            }
        }
        assert_eq!(room.as_deref(), Some("Loft"), "a wrong room still corrects itself");
    }

    /// The evening of 2026-12-20: after a restart the resting phone went
    /// between the Loft and the Family Room on leads of 5 to 8 dB.
    #[test]
    fn a_restart_does_not_make_a_resting_phone_wander() {
        let b = "1111-2222";
        let saved = vec![Phone { beacon: b.into(), name: "Enoch".into(), custom: false }];
        let p = Presence::new("sensor.x".into(), saved);
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        three_floors(&p);
        p.record_at(b, "Loft", -80.0, 0.0, t0);
        for s in 1..60 {
            p.record_at(b, "Loft", -88.0, 0.0, at(s));
            assert_eq!(p.record_at(b, "Family Room", -80.6, 0.0, at(s)).room.as_deref(), Some("Loft"));
        }
        // A clear, lasting lead still fixes a wrong first guess.
        for s in 60..90 {
            p.record_at(b, "Family Room", -70.0, 0.0, at(s));
        }
        assert_eq!(p.room_for_at(Some(b), at(90)).as_deref(), Some("Family Room"));
        // Once the phone reports, the usual quick switch is back.
        p.set_motion_at(b, Some(true), None, at(91));
        p.record_at(b, "Kitchen", -50.0, 0.0, at(92));
        assert_eq!(p.record_at(b, "Kitchen", -50.0, 0.0, at(95)).room.as_deref(), Some("Kitchen"));
    }

    /// Walking between the two rooms upstairs, `off` dB added to the bedroom.
    fn walk_with_edge(off: f64, from: &str, bedroom: f64, view: f64) -> Option<String> {
        let p = Presence::new_for_test();
        house(&p);
        p.set_edge(&RoomEdge { room: "Loft".into(), next_to: "Master Bedroom".into(), db: -off });
        let t0 = Instant::now();
        p.set_room_at("1111-2222", from, t0);
        p.set_motion_at("1111-2222", Some(true), Some(0.0), t0);
        hear_both(&p, "1111-2222", ("Master Bedroom", bedroom), ("Loft", view), t0, 20)
    }

    #[test]
    fn an_edge_lets_the_quieter_room_win() {
        // The loft is 5 dB louder in the bedroom's doorway.
        assert_eq!(walk_with_edge(0.0, "Loft", -70.0, -65.0).as_deref(), Some("Loft"));
        assert_eq!(walk_with_edge(8.0, "Loft", -70.0, -65.0).as_deref(), Some("Loft"), "only 3 dB ahead");
        assert_eq!(walk_with_edge(9.0, "Loft", -70.0, -65.0).as_deref(), Some("Master Bedroom"));
        // Across the loft the bedroom is fainter, and it stays the loft.
        assert_eq!(walk_with_edge(9.0, "Loft", -85.0, -65.0).as_deref(), Some("Loft"));
        // Leaving needs the same 4 dB the other way.
        assert_eq!(walk_with_edge(9.0, "Master Bedroom", -70.0, -58.0).as_deref(), Some("Master Bedroom"));
        assert_eq!(walk_with_edge(9.0, "Master Bedroom", -70.0, -57.0).as_deref(), Some("Loft"));
        // Far ahead counts the edge as well.
        assert_eq!(walk_with_edge(20.0, "Master Bedroom", -75.0, -60.0).as_deref(), Some("Master Bedroom"));
    }

    #[test]
    fn an_edge_picks_the_first_room_and_leaves_other_floors_alone() {
        let p = Presence::new_for_test();
        house(&p);
        p.set_edge(&RoomEdge { room: "Master Bedroom".into(), next_to: "Loft".into(), db: 10.0 });
        p.set_edge(&RoomEdge { room: "Master Bedroom".into(), next_to: "Family Room".into(), db: 20.0 });
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        for (room, rssi) in [("Loft", -65.0), ("Family Room", -60.0), ("Master Bedroom", -72.0)] {
            p.record_at("1111-2222", room, rssi, 0.0, t0);
        }
        p.beacon_off_at("1111-2222", at(1));
        let hear = |s| {
            for (room, rssi) in [("Family Room", -60.0), ("Master Bedroom", -72.0)] {
                p.record_at("1111-2222", room, rssi, 0.0, at(s));
            }
        };
        hear(60);
        hear(61);
        assert_eq!(p.people_at(at(61))["people"][0]["room"], "Family Room", "an edge never crosses floors");
        assert_eq!(p.room_edges(), [RoomEdge { room: "Loft".into(), next_to: "Master Bedroom".into(), db: -10.0 }]);
    }

    #[test]
    fn the_choice_shows_the_limits_in_force() {
        let p = Presence::new_for_test();
        house(&p);
        p.set_edge(&RoomEdge { room: "Loft".into(), next_to: "Master Bedroom".into(), db: 2.0 });
        let (t0, b) = (Instant::now(), "1111-2222");
        let at = |s| t0 + Duration::from_secs(s);
        assert_eq!(p.choice_at(b, t0), None);
        p.set_room_at(b, "Master Bedroom", t0);
        p.set_motion_at(b, Some(true), Some(0.0), t0);
        hear_both(&p, b, ("Master Bedroom", -70.0), ("Loft", -69.0), t0, 3);
        let c = p.choice_at(b, at(3)).unwrap();
        assert_eq!((c.phone.as_str(), c.need_db, c.hold_s, c.far_db), ("walking", Some(4.0), Some(2), 12.0));
        let lead = &c.rooms[0];
        assert_eq!((lead.room.as_str(), lead.lead_db, lead.edge_db, lead.far_hold_s, lead.ahead_s), ("Loft", 3.0, 2.0, 4, None));
        // Still: a clearer lead, and after five minutes only a huge one.
        p.set_motion_at(b, Some(false), Some(0.0), at(3));
        hear_both(&p, b, ("Master Bedroom", -70.0), ("Loft", -69.0), at(90), 3);
        let c = p.choice_at(b, at(93)).unwrap();
        assert_eq!((c.phone.as_str(), c.need_db, c.hold_s), ("still", Some(8.0), Some(15)));
        hear_both(&p, b, ("Master Bedroom", -70.0), ("Loft", -69.0), at(400), 3);
        let c = p.choice_at(b, at(403)).unwrap();
        assert_eq!((c.phone.as_str(), c.need_db), ("still_long", None));
    }

    fn mark(room: &str, levels: &[(&str, f64)]) -> RoomMark {
        RoomMark { room: room.into(), levels: levels.iter().map(|(s, r)| (s.to_string(), *r)).collect() }
    }

    /// Two rooms side by side, where the View Room scanner is the louder one
    /// in both.
    fn upstairs() -> Presence {
        let p = Presence::new_for_test();
        p.set_floors(parse_room_floors("Master Bedroom=2,View Room=2,Family Room=1").unwrap());
        p.decide_by_marks(true);
        p.set_marks([
            mark("Master Bedroom", &[("Master Bedroom", -66.0), ("View Room", -61.0)]),
            mark("View Room", &[("Master Bedroom", -84.0), ("View Room", -50.0)]),
        ]);
        p
    }

    /// Both scanners hear the phone every second for `secs`; the last room.
    fn hear(p: &Presence, from: Instant, secs: u64, bedroom: f64, view: f64) -> Option<String> {
        let mut room = None;
        for i in 0..secs {
            let t = from + Duration::from_secs(i);
            p.record_at("p", "Master Bedroom", bedroom, 0.0, t);
            room = p.record_at("p", "View Room", view, 0.0, t).room;
        }
        room
    }

    #[test]
    fn a_marked_room_wins_over_a_louder_scanner() {
        let p = upstairs();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        p.set_motion_at("p", Some(true), None, at(0));
        assert_eq!(hear(&p, at(0), 10, -83.0, -51.0).as_deref(), Some("View Room"));
        assert_eq!(hear(&p, at(10), 8, -67.0, -62.0).as_deref(), Some("Master Bedroom"));
        assert!(p.why("p").starts_with("closest match"));
        assert_eq!(hear(&p, at(18), 8, -83.0, -51.0).as_deref(), Some("View Room"));

        // The same walk with no marks never leaves the View Room.
        p.set_marks([]);
        assert_eq!(hear(&p, at(26), 8, -67.0, -62.0).as_deref(), Some("View Room"));
    }

    #[test]
    fn marks_keep_the_still_gate_and_the_floor_gate() {
        let p = upstairs();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert_eq!(hear(&p, at(0), 10, -83.0, -51.0).as_deref(), Some("View Room"));
        p.set_motion_at("p", Some(false), Some(0.0), at(10));
        // A little nearer to the next room: a still phone stays.
        assert_eq!(hear(&p, at(11), 30, -79.0, -54.0).as_deref(), Some("View Room"));

        // A mark downstairs that fits exactly doesn't count without stairs.
        p.decide_by_marks(true);
        p.set_marks([
            mark("View Room", &[("Master Bedroom", -84.0), ("View Room", -50.0)]),
            mark("Family Room", &[("Master Bedroom", -78.0), ("View Room", -57.0)]),
        ]);
        p.set_motion_at("p", Some(true), Some(0.0), at(41));
        assert_eq!(hear(&p, at(41), 15, -78.0, -57.0).as_deref(), Some("View Room"));
    }

    #[test]
    fn a_room_without_marks_still_goes_by_loudness() {
        let p = upstairs();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert_eq!(hear(&p, at(0), 6, -83.0, -51.0).as_deref(), Some("View Room"));
        for i in 6..14 {
            p.record_at("p", "View Room", -75.0, 0.0, at(i));
            p.record_at("p", "Family Room", -55.0, 0.0, at(i));
        }
        assert_eq!(p.room_for_at(Some("p"), at(14)).as_deref(), Some("Family Room"));
        // And back into a marked one.
        for i in 14..24 {
            p.record_at("p", "Family Room", -80.0, 0.0, at(i));
            p.record_at("p", "View Room", -51.0, 0.0, at(i));
        }
        assert_eq!(p.room_for_at(Some("p"), at(24)).as_deref(), Some("View Room"));
    }

    #[test]
    fn a_mark_saves_what_every_scanner_hears_after_the_tap() {
        let p = Presence::new_for_test();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert!(!p.start_mark_at("p", "Master Bedroom", at(0)), "no scanner hears it");
        p.record_at("p", "MasterBedroom", -90.0, 0.0, at(0));
        assert!(p.start_mark_at("p", "Master Bedroom", at(1)));
        assert_eq!(p.people_at(at(2))["people"][0]["marking"], "MasterBedroom");
        p.record_at("p", "MasterBedroom", -60.0, 2.0, at(2));
        p.record_at("p", "View Room", -70.0, 0.0, at(3));
        p.record_at("p", "View Room", -74.0, 0.0, at(9));
        p.record_at("p", "View Room", -72.0, 0.0, at(10));
        assert_eq!(p.finish_mark_at("p", at(10)), None, "still listening");
        let want = mark("MasterBedroom", &[("MasterBedroom", -58.0), ("View Room", -72.0)]);
        assert_eq!(p.finish_mark_at("p", at(16)), Some(want.clone()));
        assert_eq!(p.finish_mark_at("p", at(17)), None);
        assert_eq!(p.marks(), [want]);
        let v = p.people_at(at(17));
        assert_eq!(v["marks"], json!([{ "room": "MasterBedroom", "saved": 1 }]));
        assert_eq!(v["people"][0]["fits"][0]["room"], "MasterBedroom");

        // Hardly heard: not saved, and the page is told.
        assert!(p.start_mark_at("p", "View Room", at(20)));
        p.record_at("p", "View Room", -83.0, 0.0, at(21));
        assert_eq!(p.finish_mark_at("p", at(36)), None);
        assert_eq!(p.people_at(at(36))["people"][0]["mark_failed"], true);
        assert_eq!(p.marks().len(), 1);
        assert!(p.forget_marks("master bedroom"));
        assert!(p.marks().is_empty());
    }

    #[test]
    fn challenger_edge_does_not_inflate_lead_when_current_room_is_silent() {
        let p = Presence::new_for_test();
        p.set_floors(Floors {
            storeys: Storeys::default(),
            rooms: HashMap::from([
                ("view room".into(), FloorInfo { id: "up".into(), level: Some(1) }),
                ("master bedroom".into(), FloorInfo { id: "up".into(), level: Some(1) }),
                ("hallway".into(), FloorInfo { id: "up".into(), level: Some(1) }),
            ]),
        });
        p.set_edge(&arbitrator_api::RoomEdge { room: "Hallway".into(), next_to: "Master Bedroom".into(), db: 15.0 });
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        // Start in View Room, then go silent there.
        assert_eq!(p.record_at("p", "View Room", -60.0, 0.0, at(0)).room.as_deref(), Some("View Room"));
        p.set_motion_at("p", Some(false), None, at(1));
        // Over 5 minutes still, View Room is silent; Master Bedroom hears -90, Hallway hears -94.
        // The +15 dB edge between Hallway and Master Bedroom must NOT inflate Hallway's lead over MIN_RSSI (-96).
        for s in (400..=440).step_by(5) {
            p.record_at("p", "Master Bedroom", -90.0, 0.0, at(s));
            let u = p.record_at("p", "Hallway", -94.0, 0.0, at(s));
            assert_eq!(u.room.as_deref(), Some("View Room"), "faint -94 signal must not override via unrelated challenger edge");
        }
    }
}
