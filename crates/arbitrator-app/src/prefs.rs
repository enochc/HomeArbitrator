//! The app's ordinary settings: who you are, how replies sound, and the
//! phone's presence options. None of these are secrets, so they live in a
//! small JSON file in the OS settings folder. The server URL and token are
//! not here: they stay in the OS keychain (secrets.rs).
//!
//! On Android the file is in the app's private files folder, where the
//! Kotlin shell's services read it too (beacon, motion, stairs).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::colors::Color;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Your name, as the room scanners know your phone (e.g. "Enoch"). Voice
    /// commands use your current room when it is set.
    pub person_name: String,
    /// Read replies aloud.
    pub speak_replies: bool,
    /// Start listening as soon as the app opens.
    pub listen_on_open: bool,
    /// Reply volume, 0 to 100.
    pub reply_volume: u8,
    /// The system voice's id; empty means the system default.
    pub voice: String,
    /// Rooms left out of the Room tracking page's mark buttons.
    pub tracking_hidden: Vec<String>,
    /// Light colors picked last, newest first.
    pub recent_colors: Vec<Color>,

    // Phone only. Desktop keeps them so one file works on both.
    /// Send the room presence beacon.
    pub ble_beacon: bool,
    /// Faster room changes (beacon advertises more often).
    pub ble_fast: bool,
    /// Notify when this phone's room changes.
    pub room_alerts: bool,
    /// Tell the server when this phone leaves home and comes back.
    pub home_watch: bool,
    /// Home Wi-Fi name; empty means any Wi-Fi.
    pub home_ssid: String,

    /// This device got a login, but its first launch has steps left. Absent on
    /// devices from before there were steps, which are done.
    pub setup_unfinished: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            person_name: String::new(),
            speak_replies: true,
            // The phone listens on open; on a desktop that would be a surprise.
            listen_on_open: cfg!(target_os = "android"),
            reply_volume: 80,
            voice: String::new(),
            tracking_hidden: Vec::new(),
            recent_colors: Vec::new(),
            ble_beacon: true,
            ble_fast: false,
            room_alerts: false,
            home_watch: false,
            home_ssid: String::new(),
            setup_unfinished: false,
        }
    }
}

impl Prefs {
    /// The saved settings, or the defaults when there are none (or they
    /// don't parse: a bad file never stops the app from opening).
    pub fn load_from(path: &Path) -> Prefs {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                log::warn!("settings file {} doesn't parse, using defaults: {e}", path.display());
                Prefs::default()
            }),
            Err(_) => Prefs::default(),
        }
    }

    /// Write through a temporary file, so a crash mid-write can't leave half
    /// a file behind.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }

    pub fn load() -> Prefs {
        settings_file().map(|p| Prefs::load_from(&p)).unwrap_or_default()
    }

    /// Save to the settings file. The error is a short reason people can
    /// read, shown under the "couldn't save" banner.
    pub fn save(&self) -> Result<(), String> {
        self.save_quietly()?;
        #[cfg(target_os = "android")]
        crate::android::prefs_changed();
        Ok(())
    }

    /// [`save`](Self::save), for what the phone's services don't use: they
    /// aren't told to read the file again.
    pub fn save_quietly(&self) -> Result<(), String> {
        let Some(path) = settings_file() else {
            log::warn!("could not save settings: no settings folder");
            return Err("no settings folder found".into());
        };
        self.save_to(&path).map_err(|e| {
            log::warn!("could not save settings to {}: {e}", path.display());
            format!("{}: {e}", path.display())
        })
    }
}

/// `<OS settings folder>/home-arbitrator/settings.json`.
fn settings_file() -> Option<PathBuf> {
    config_dir().map(|d| d.join("settings.json"))
}

#[cfg(not(target_os = "android"))]
pub(crate) fn config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("home-arbitrator"))
}

#[cfg(target_os = "android")]
pub(crate) fn config_dir() -> Option<PathBuf> {
    crate::android::files_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_survives_bad_or_partial_files() {
        let dir = std::env::temp_dir().join(format!("arb-prefs-{}", std::process::id()));
        let path = dir.join("settings.json");
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(Prefs::load_from(&path), Prefs::default());

        let p = Prefs { person_name: "Sam".into(), reply_volume: 55, speak_replies: false, recent_colors: vec![Color { hue: 210, saturation: 60 }], ..Prefs::default() };
        p.save_to(&path).unwrap();
        assert_eq!(Prefs::load_from(&path), p);

        // A file from an older app, missing newer keys, keeps what it has.
        std::fs::write(&path, r#"{"person_name": "Sam"}"#).unwrap();
        let old = Prefs::load_from(&path);
        assert_eq!(old.person_name, "Sam");
        assert_eq!(old.reply_volume, 80);

        std::fs::write(&path, "not json").unwrap();
        assert_eq!(Prefs::load_from(&path), Prefs::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
