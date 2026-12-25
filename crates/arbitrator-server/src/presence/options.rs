//! Options of the room scanners themselves, as picked in the app.
//!
//! A scanner is never contacted: it says in its report which options it has,
//! and the answer to that report carries what was picked. So no scanner's
//! address or token is needed, and one that is off catches up by itself. This
//! knows nothing about any kind of scanner; one without options says nothing
//! and gets nothing.
//!
//! Picks are saved by room name in the `rules` table.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};

use arbitrator_core::house;
use rusqlite::Connection;
use serde_json::json;

const RULE: &str = "scanner_options";
/// Scanners whose own setting is remembered, at most (one per room).
const MAX_SCANNERS: usize = 32;

#[derive(Debug, Default)]
struct Leds {
    /// What the app picked, by room (see [`key`]).
    picked: HashMap<String, bool>,
    /// What each scanner with an LED says its own setting is.
    own: HashMap<String, bool>,
}

#[derive(Debug, Default)]
pub struct ScannerOptions {
    leds: Mutex<Leds>,
}

fn key(room: &str) -> String {
    room.trim().to_lowercase()
}

fn read(conn: &Connection) -> rusqlite::Result<HashMap<String, bool>> {
    let saved = house::get_rule(conn, RULE)?;
    Ok(saved.and_then(|v| serde_json::from_value(v["leds"].clone()).ok()).unwrap_or_default())
}

/// Save one pick, keeping the others.
pub fn save_led(conn: &Connection, room: &str, on: bool, now: i64) -> rusqlite::Result<()> {
    let mut leds = read(conn)?;
    leds.insert(key(room), on);
    house::set_rule(conn, RULE, RULE, &json!({ "leds": leds }), now)
}

impl ScannerOptions {
    pub fn load(conn: &Connection) -> rusqlite::Result<Self> {
        Ok(ScannerOptions { leds: Mutex::new(Leds { picked: read(conn)?, own: HashMap::new() }) })
    }

    fn leds(&self) -> MutexGuard<'_, Leds> {
        self.leds.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A scanner reported, with its own LED setting if it has one. Returns
    /// what was picked for it, for the answer.
    pub fn reported(&self, room: &str, own: Option<bool>) -> Option<bool> {
        let mut leds = self.leds();
        let k = key(room);
        match own {
            Some(on) if leds.own.contains_key(&k) || leds.own.len() < MAX_SCANNERS => {
                leds.own.insert(k.clone(), on);
            }
            Some(_) => {}
            None => {
                leds.own.remove(&k);
            }
        }
        leds.picked.get(&k).copied()
    }

    /// Whether the scanner's LED blinks; `None` when it has none to switch.
    pub fn led(&self, room: &str) -> Option<bool> {
        let leds = self.leds();
        let k = key(room);
        let own = leds.own.get(&k)?;
        Some(leds.picked.get(&k).copied().unwrap_or(*own))
    }

    pub fn pick_led(&self, room: &str, on: bool) {
        self.leds().picked.insert(key(room), on);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pick_wins_over_the_scanners_own_setting_and_is_saved() {
        let c = arbitrator_core::db::open_in_memory().unwrap();
        let o = ScannerOptions::load(&c).unwrap();
        assert_eq!(o.reported("Bedroom", None), None);
        assert_eq!(o.led("Bedroom"), None, "no LED to switch");
        assert_eq!(o.reported("Bedroom", Some(true)), None, "nothing picked: its own setting counts");
        assert_eq!(o.led("bedroom"), Some(true));

        save_led(&c, "Bedroom", false, 1).unwrap();
        save_led(&c, "Office", true, 2).unwrap();
        o.pick_led("Bedroom", false);
        assert_eq!(o.reported("Bedroom", Some(true)), Some(false));
        assert_eq!(o.led("Bedroom"), Some(false));

        let again = ScannerOptions::load(&c).unwrap();
        assert_eq!(again.reported("BEDROOM", Some(true)), Some(false));
        assert_eq!(again.reported("Office", Some(false)), Some(true));
    }
}
