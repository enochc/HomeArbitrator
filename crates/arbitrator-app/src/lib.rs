//! The Home Arbitrator app. One library for desktop and (with a thin Kotlin
//! shell, M5) Android: the client, worker and view code here are shared, and
//! the Slint UI adapts from phone width to desktop width.

#[cfg(target_os = "android")]
pub mod android;
#[cfg(target_os = "macos")]
mod dock;
pub mod altimeter;
pub mod applog;
pub mod client;
pub mod colors;
pub mod debug;
pub mod edges;
pub mod live;
pub mod prefs;
#[doc(hidden)]
pub mod sample;
pub mod secrets;
pub mod setup;
pub mod speech;
pub mod view;
pub mod voice;
pub mod worker;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use arbitrator_api::{
    join_code,
    ActionRequest, AutomationAction, AutomationCondition, AutomationItem, AutomationSpec, AutomationTrigger,
    AutomationsResponse, Device, DevicePatch, Duplicate, EdgeTried, EdgeTry, HaPerson, Home, HomePeople, Presence, RoomEdge, RoomPatch,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use prefs::Prefs;
use secrets::Login;
use speech::{Listener, Speaker, SpeechEvent, VoiceChoice};
use voice::Exchange;
use worker::{Command, Event, Target, Worker};

slint::include_modules!();

/// Where the app points before anything is saved: MeatHandler's public
/// address, which forwards `/v1` to Arbitrator. Set at build time from
/// `ARB_APP_SERVER` (see build.rs); empty when that is unset.
pub const DEFAULT_SERVER: &str = env!("ARB_APP_SERVER");

/// Where an invite says to get the app, from `ARB_APP_DOWNLOAD` in the same
/// way; empty when that is unset.
const APP_DOWNLOAD: &str = env!("ARB_APP_DOWNLOAD");

/// Working state for the Automations editor wizard modal.
#[derive(Default)]
pub struct AutomationDraft {
    pub editing_id: Option<String>,
    pub conditions: Vec<AutomationCondition>,
    pub actions: Vec<AutomationAction>,
    pub presence_people: Vec<String>,
    pub ha_people: Vec<HaPerson>,
    pub room_names: Vec<String>,
    pub state_targets: Vec<view::ActionTarget>,
    pub action_targets: Vec<view::ActionTarget>,
    pub action_choices: Vec<String>,
}

const TRIGGER_KINDS: &[&str] = &[
    "Room entered",
    "Room left",
    "Arrive home",
    "Leave home",
    "Time of day",
    "Sunset / Sunrise",
    "Device state",
];

/// Dots shown behind the phone while a room edge is being set.
const EDGE_TRAIL: usize = 12;
/// Seconds between readings while a room's signals show.
const SIGNALS_EVERY_S: u64 = 2;
/// How often the People page updates.
const PEOPLE_EVERY_S: u64 = 5;

const SUN_EVENTS: &[&str] = &["Sunset", "Sunrise"];

const COND_KINDS: &[&str] = &[
    "After sunset",
    "Before sunset",
    "Time window",
    "Room is empty",
    "Room is occupied",
    "Device is in state",
];

/// Add one entry to a picker's list.
fn push_label(list: &ModelRc<SharedString>, label: String) {
    if let Some(list) = list.as_any().downcast_ref::<VecModel<SharedString>>() {
        list.push(label.into());
    }
}

fn action_display(action: &str) -> &'static str {
    match action {
        "turn_on" => "Turn on",
        "turn_off" => "Turn off",
        "toggle" => "Toggle",
        "set_brightness" => "Set brightness (%)",
        "set_temperature" => "Set temperature",
        "set_volume" => "Set volume (%)",
        "open" => "Open",
        "close" => "Close",
        "stop" => "Stop",
        "lock" => "Lock",
        "unlock" => "Unlock",
        "trigger" => "Run",
        _ => "Action",
    }
}

fn action_needs_value(action: &str) -> bool {
    matches!(action, "set_brightness" | "set_temperature" | "set_volume")
}

/// What is on screen: the last home the server sent and the person's choices.
pub struct Screen {
    pub home: Option<Home>,
    pub house: Option<i64>,
    pub room: Option<i64>,
    pub duplicates: Vec<Duplicate>,
    /// The last room presence the server sent.
    pub presence: Option<Presence>,
    /// Why presence is missing (a machine code); empty when it loaded.
    pub presence_note: String,
    /// Live poll telemetry, per-poll deltas, and bounded debug event feed.
    pub telemetry: debug::PresenceTelemetry,
    pub debug_filter: String,
    /// Rooms without a mark button on the Room tracking page.
    pub tracking_hidden: Vec<String>,
    /// The room last seen being marked with your phone, until it is done.
    pub marking: Option<String>,
    /// Cached room occupancy map so presence ticks skip rebuilding the floor
    /// and room list when nobody changed rooms.
    pub last_by_room: Option<std::collections::HashMap<i64, Vec<String>>>,
    /// How much louder the other side of the edge being set was just before,
    /// oldest first.
    pub edge_trail: std::collections::VecDeque<f32>,
    /// Whether the next `Event::Home` should close Settings (only after
    /// saving connection settings, not when clicking "Find new devices" or
    /// unhiding a device).
    pub close_settings_on_home: bool,
    /// Whether this visit to Home has its view: the person's room, or all
    /// rooms when it isn't known. From then on only the person changes it.
    pub settled: bool,
    /// `presence` was fetched since the app was last opened, so it still says
    /// which room the person is in.
    pub presence_fresh: bool,
    /// Counts visits, so a timer from an earlier one does nothing.
    pub visit: u32,
    /// Loaded automations response from `GET /v1/automations`.
    pub automations: Option<AutomationsResponse>,
    /// Error code when loading automations failed.
    pub automations_note: String,
    /// Editor wizard backing state.
    pub draft: AutomationDraft,
    /// Devices, and rooms' lights, with an action on its way, and how many.
    pub acting: std::collections::HashMap<Target, u32>,
    /// What each of those was last asked, shown until it is done.
    pub asked: std::collections::HashMap<Target, ActionRequest>,
    /// The number of each device's last finished action, while a home asked
    /// for before it may still arrive.
    pub acted: std::collections::HashMap<i64, u64>,
}

impl Default for Screen {
    fn default() -> Self {
        Self {
            home: None,
            house: None,
            room: None,
            duplicates: Vec::new(),
            presence: None,
            presence_note: String::new(),
            telemetry: debug::PresenceTelemetry::new(),
            debug_filter: "all".into(),
            tracking_hidden: Vec::new(),
            marking: None,
            edge_trail: Default::default(),
            last_by_room: None,
            close_settings_on_home: false,
            settled: false,
            presence_fresh: false,
            visit: 0,
            automations: None,
            automations_note: String::new(),
            draft: AutomationDraft::default(),
            acting: Default::default(),
            asked: Default::default(),
            acted: Default::default(),
        }
    }
}

/// What to call this device in the server's list of clients.
fn device_name() -> String {
    #[cfg(target_os = "android")]
    let name = android::model();
    #[cfg(not(target_os = "android"))]
    let name = match std::env::consts::OS {
        "macos" => "Mac",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
    .to_string();
    name
}

/// Hand the invite over to be sent: to the phone's messaging app, or on a
/// desktop to the clipboard (`AddDevice`). The person sends it.
fn hand_over_invite(ui: &AppWindow, number: &str) {
    #[cfg(target_os = "android")]
    let state = if android::write_text(number, &ui.get_invite_text()) { "written" } else { "no_app" };
    #[cfg(not(target_os = "android"))]
    let state = {
        let _ = number;
        "copied"
    };
    ui.set_invite_state(state.into());
}

/// Room tracking and all that goes with it needs a phone.
const ON_PHONE: bool = cfg!(target_os = "android");

/// A phone no scanner has heard for this long is not counted as around.
const STALE_PHONE_S: u64 = 600;

impl Screen {
    /// Start a new visit to Home, so [`Self::settle`] picks its view again.
    pub fn new_visit(&mut self) {
        self.settled = false;
        self.visit = self.visit.wrapping_add(1);
    }

    /// The house and room the person is in, by their name in Settings.
    fn my_room(&self, ui: &AppWindow) -> Option<(i64, i64)> {
        let (home, presence) = self.home.as_ref().zip(self.fresh_presence())?;
        view::person_room(home, presence, &ui.get_person_name())
    }

    /// The person's own phone, when its room can be put right by hand.
    fn my_phone(&self, ui: &AppWindow) -> Option<&arbitrator_api::PersonPresence> {
        voice::person_named(self.fresh_presence()?, &ui.get_person_name()).filter(|p| !p.beacon.is_empty() && !view::quiet(p))
    }

    /// The person says they are in `room`, in the scanners' words. Show that
    /// room, and return the phone to put there.
    pub fn put_me_in(&mut self, ui: &AppWindow, room: &str) -> Option<String> {
        let beacon = self.my_phone(ui)?.beacon.clone();
        let found = self.home.as_ref().and_then(|h| h.room_named(room)).map(|r| (r.house_id, r.id));
        if let Some((house, room)) = found {
            self.house = Some(house);
            self.room = Some(room);
            self.picked(ui);
            ui.set_all_rooms(false);
            self.render(ui);
        }
        Some(beacon)
    }

    fn fresh_presence(&self) -> Option<&Presence> {
        self.presence.as_ref().filter(|_| self.presence_fresh)
    }

    /// Open Home on the room the person is in, or on the list of all rooms
    /// when that isn't known. While who is where is still on its way, only
    /// say so, unless `now`. Returns whether the house or room changed and
    /// has to be drawn.
    pub fn settle(&mut self, ui: &AppWindow, now: bool) -> bool {
        if self.settled {
            return false;
        }
        if self.home.is_none() {
            return false;
        }
        let wait = !self.presence_fresh && !now && !ui.get_person_name().trim().is_empty();
        ui.set_finding_room(wait);
        if wait {
            return false;
        }
        self.settled = true;
        let mine = self.my_room(ui);
        ui.set_all_rooms(mine.is_none());
        let Some((house, room)) = mine else { return false };
        let changed = self.house != Some(house) || self.room != Some(room);
        self.house = Some(house);
        self.room = Some(room);
        changed
    }

    /// The person picked what Home shows, so nothing else moves it.
    fn picked(&mut self, ui: &AppWindow) {
        self.settled = true;
        ui.set_finding_room(false);
    }

    /// Update only presence, scanner, and debug telemetry UI models without
    /// rebuilding device tiles or open device menus.
    pub fn render_presence(&mut self, ui: &AppWindow) {
        self.render_presence_inner(ui, false);
    }

    fn render_presence_inner(&mut self, ui: &AppWindow, force_floors: bool) {
        let by_room = match (&self.home, &self.presence) {
            (Some(home), Some(p)) => view::people_by_room(home, p),
            _ => Default::default(),
        };
        let me = ui.get_person_name();
        let my_room = self.fresh_presence().and_then(|p| voice::room_for(p, &me)).unwrap_or_default();
        let my_room_id = self.my_room(ui).map(|(_, room)| room);
        // Everyone else there: the app says "You" itself.
        let here = |id: i64| -> (String, i32) {
            let names: Vec<&str> = by_room
                .get(&id)
                .into_iter()
                .flatten()
                .map(String::as_str)
                .filter(|n| my_room_id != Some(id) || !n.trim().eq_ignore_ascii_case(me.trim()))
                .collect();
            (names.join(", "), names.len() as i32)
        };
        if let Some(home) = &self.home {
            if force_floors || self.last_by_room.as_ref() != Some(&by_room) || ui.get_my_room() != my_room {
                let house = view::current_house(home, self.house);
                let floors = view::floors(home, house);
                ui.set_floors(model(floors.iter().map(|f| FloorItem {
                    id: f.id.unwrap_or(0) as i32,
                    name: f.name.as_str().into(),
                    rooms: model(f.rooms.iter().map(|r| {
                        let (people, people_n) = here(r.id);
                        RoomItem {
                            id: r.id as i32,
                            name: r.name.as_str().into(),
                            devices: r.devices as i32,
                            active: r.active as i32,
                            people: people.into(),
                            people_n,
                            me: my_room_id == Some(r.id),
                            light: self.room_light_item(r.id),
                        }
                    })),
                })));
            }
            let room = self.room.unwrap_or(view::NO_ROOM);
            let (people, n) = here(room);
            ui.set_room_people(people.into());
            ui.set_room_people_n(n);
            ui.set_room_me(my_room_id == Some(room));
        } else {
            ui.set_room_people("".into());
            ui.set_room_me(false);
        }
        ui.set_my_room(my_room.as_str().into());
        ui.set_my_room_known(my_room_id.is_some());
        let others = self.fresh_presence().zip(self.my_phone(ui)).map(|(p, me)| view::other_rooms(self.home.as_ref(), p, me));
        let others = others.into_iter().flatten().map(SharedString::from).collect();
        if let Some(new) = update_rows(&ui.get_my_other_rooms(), others, |a, b| a == b) {
            ui.set_my_other_rooms(new);
        }
        self.last_by_room = Some(by_room);

        let p = self.presence.as_ref();
        let shown = ui.get_people();
        let people: Vec<(PersonItem, bool)> = self
            .presence
            .iter()
            .flat_map(|p| view::people_list(p).into_iter().map(move |person| (p, person)))
            .map(|(p, person)| {
                let old = shown.iter().find(|o| o.beacon == person.beacon.as_str());
                (person_item(self.home.as_ref(), p, person, &self.telemetry, old), view::quiet(person))
            })
            .collect();
        let (quiet, around): (Vec<_>, Vec<_>) = people.iter().cloned().partition(|(_, quiet)| *quiet);
        // In place, so what is open or being typed on a card outlives the next
        // reading.
        let same = |a: &PersonItem, b: &PersonItem| a.beacon == b.beacon && a.name == b.name;
        let items = |of: Vec<(PersonItem, bool)>| of.into_iter().map(|(item, _)| item).collect();
        if let Some(new) = update_rows(&shown, items(people), same) {
            ui.set_people(new);
        }
        if let Some(new) = update_rows(&ui.get_people_around(), items(around), same) {
            ui.set_people_around(new);
        }
        if let Some(new) = update_rows(&ui.get_people_quiet(), items(quiet), same) {
            ui.set_people_quiet(new);
        }
        let around = |p: &&arbitrator_api::PersonPresence| p.last_heard_s.is_some_and(|s| s < STALE_PHONE_S);
        ui.set_people_count(p.map(|p| p.people.iter().filter(around).count() as i32).unwrap_or(0));
        ui.set_presence_note(self.presence_note.as_str().into());
        let scanners = p.map(|p| view::scanner_order(self.home.as_ref(), &p.scanners, |s| &s.room)).unwrap_or_default();
        ui.set_scanners(model(scanners.into_iter().map(|s| {
            let delta_reports = self
                .telemetry
                .scanner_delta(&s.room)
                .map(|d| d.reports_delta.min(i32::MAX as u64) as i32)
                .unwrap_or(0);
            ScannerStatusItem {
                room: s.room.as_str().into(),
                ago_s: s.last_report_s.min(i32::MAX as u64) as i32,
                reports: s.reports.min(i32::MAX as u64) as i32,
                delta_reports,
                who: s.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| s.beacon.clone()).into(),
                rssi: s.rssi.round() as i32,
                rssi_text: format!("{:.1} dBm", s.rssi).into(),
                strength: debug::rssi_strength(s.rssi),
                known_room: self.home.as_ref().is_none_or(|h| view::match_room(h, &s.room).is_some()),
            }
        })));
        ui.set_scanner_troubles(model(p.into_iter().flat_map(|p| &p.troubles).map(|t| ScannerTroubleItem {
            room: t.room.as_str().into(),
            name: self.home.as_ref().map_or(t.room.as_str(), |h| view::scanner_name(h, &t.room)).into(),
            silent: t.silent,
            dropouts: t.dropouts.min(i32::MAX as u32) as i32,
            ago_s: t.last_report_s.map_or(-1, |s| s.min(i32::MAX as u64) as i32),
        })));
        if ui.get_room_menu_open() {
            self.render_room_scanners(ui, ui.get_room_menu_room() as i64);
        }
        ui.set_active_scanners_count(p.map(debug::active_scanners).unwrap_or(0) as i32);
        ui.set_changes(model(p.into_iter().flat_map(|p| &p.changes).map(|c| ChangeItem {
            ago_s: c.ago_s.min(i32::MAX as u64) as i32,
            who: c.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| c.beacon.clone()).into(),
            from: c.from.as_deref().unwrap_or("").into(),
            to: c.to.as_deref().unwrap_or("").into(),
        })));

        self.render_tracking(ui);

        ui.set_debug_filter(self.debug_filter.as_str().into());
        ui.set_poll_count(self.telemetry.polls.min(i32::MAX as u64) as i32);
        ui.set_poll_errors(self.telemetry.errors.min(i32::MAX as u64) as i32);
        ui.set_moves_seen(self.telemetry.moves_seen.min(i32::MAX as u64) as i32);
        ui.set_last_latency_ms(self.telemetry.last_latency_ms.min(i32::MAX as u32) as i32);
        ui.set_avg_latency_ms(self.telemetry.avg_latency_ms().min(i32::MAX as u32) as i32);
        ui.set_last_updated_s(self.telemetry.last_ok_ago_s(Instant::now()));
        ui.set_debug_events(model(self.telemetry.filtered_events(&self.debug_filter).into_iter().map(|e| DebugEventItem {
            seq: e.seq.min(i32::MAX as u64) as i32,
            stamp: e.stamp.as_str().into(),
            kind: e.kind.as_str().into(),
            summary: e.summary.as_str().into(),
            detail: e.detail.as_str().into(),
        })));
    }

    /// The mark buttons on the Room tracking page, and how the last mark went.
    fn render_tracking(&mut self, ui: &AppWindow) {
        let p = self.presence.as_ref();
        let rooms = view::tracking_rooms(self.home.as_ref(), p, &self.tracking_hidden);
        let phone = p.and_then(|p| view::phone_of(p, &ui.get_person_name()));
        ui.set_mark_ready(phone.is_some());
        let marking = phone.and_then(|p| p.marking.clone());
        if let (Some(done), None) = (&self.marking, &marking) {
            let failed = phone.is_some_and(|p| p.mark_failed);
            let saved = !failed && rooms.iter().any(|r| r.saved > 0 && arbitrator_api::room_key(&r.room) == arbitrator_api::room_key(done));
            ui.set_mark_state(if saved { "saved" } else { "unheard" }.into());
            ui.set_mark_room(done.as_str().into());
        }
        if let Some(room) = &marking {
            ui.set_mark_state("listening".into());
            ui.set_mark_room(room.as_str().into());
        }
        let fits = phone.map(|p| p.fits.as_slice()).unwrap_or_default();
        let fits: Vec<String> = fits.iter().take(3).map(|f| format!("{} {:.0} dB", f.room, f.off_db)).collect();
        ui.set_mark_fits(fits.join(" · ").into());
        self.marking = marking;
        let rows = rooms.into_iter().map(|r| TrackingRoomItem { room: r.room.into(), saved: r.saved as i32, shown: r.shown });
        let (shown, all): (Vec<_>, Vec<_>) = rows.map(|r| (r.shown.then(|| r.clone()), r)).unzip();
        // In place, so a button being tapped outlives the next reading.
        if let Some(new) = update_rows(&ui.get_mark_rooms(), shown.into_iter().flatten().collect(), |a, b| a.room == b.room) {
            ui.set_mark_rooms(new);
        }
        if let Some(new) = update_rows(&ui.get_tracking_rooms(), all, |a, b| a.room == b.room) {
            ui.set_tracking_rooms(new);
        }
    }

    /// Give a room a mark button on the Room tracking page, or leave it out.
    pub fn show_tracking_room(&mut self, ui: &AppWindow, room: &str, show: bool) {
        let key = arbitrator_api::room_key(room);
        self.tracking_hidden.retain(|h| arbitrator_api::room_key(h) != key);
        if !show {
            self.tracking_hidden.push(room.to_string());
        }
        self.render_tracking(ui);
    }

    /// Push the current state into the window's models.
    pub fn render(&mut self, ui: &AppWindow) {
        let Some(home) = &self.home else {
            ui.set_loaded(false);
            self.render_presence_inner(ui, true);
            return;
        };
        let house = view::current_house(home, self.house);
        self.house = Some(house);
        let floors = view::floors(home, house);
        self.room = view::current_room(&floors, self.room);

        ui.set_houses(model(home.houses.iter().map(|h| HouseItem { id: h.id as i32, name: h.name.as_str().into() })));
        ui.set_house_names(model(home.houses.iter().map(|h| SharedString::from(h.name.as_str()))));
        ui.set_house_index(home.houses.iter().position(|h| h.id == house).unwrap_or(0) as i32);
        let room = self.room.unwrap_or(view::NO_ROOM);
        ui.set_room_id(room as i32);
        let title = floors.iter().flat_map(|f| &f.rooms).find(|r| r.id == room).map(|r| r.name.clone()).unwrap_or_default();
        ui.set_room_title(title.into());
        ui.set_room_light(self.room_light_item(room));
        let tiles = view::tiles(home, room).into_iter().map(|t| self.device_item(t)).collect();
        // In place, so a tile keeps what it is doing (a finger holding its
        // dim button) across a refresh.
        if let Some(new) = update_rows(&ui.get_devices(), tiles, |a, b| a.id == b.id) {
            ui.set_devices(new);
        }
        let routines = view::tiles(home, view::ROUTINES).into_iter().map(|t| self.device_item(t)).collect();
        if let Some(new) = update_rows(&ui.get_routines(), routines, |a, b| a.id == b.id) {
            ui.set_routines(new);
        }
        match view::duplicate_in(home, &self.duplicates, room) {
            Some(d) => {
                if !ui.get_dup_shown() || ui.get_dup_keep() != d.keep as i32 || ui.get_dup_from() != d.from as i32 {
                    ui.set_dup_choosing(false);
                    ui.set_dup_reviewing(false);
                }
                ui.set_dup_keep(d.keep as i32);
                ui.set_dup_keep_name(d.keep_name.into());
                ui.set_dup_from(d.from as i32);
                ui.set_dup_from_name(d.from_name.into());
                ui.set_dup_parts(d.parts);
                ui.set_dup_shown(true);
            }
            None => ui.set_dup_shown(false),
        }
        let look_alikes = view::duplicates(home, &self.duplicates)
            .into_iter()
            .map(|d| LookAlikeItem {
                keep: d.keep as i32,
                keep_name: d.keep_name.into(),
                from: d.from as i32,
                from_name: d.from_name.into(),
                parts: d.parts,
            })
            .collect();
        // In place, so a question being answered stays open.
        if let Some(new) = update_rows(&ui.get_look_alikes(), look_alikes, |a, b| (a.keep, a.from) == (b.keep, b.from)) {
            ui.set_look_alikes(new);
        }
        let (on, off) = view::automation_counts(home);
        ui.set_automations_on(on as i32);
        ui.set_automations_off(off as i32);
        ui.set_hidden_devices(model(
            view::hidden(home).into_iter().map(|(id, name)| HiddenItem { id: id as i32, name: name.into() }),
        ));
        self.render_floor_rows(ui, home, house);
        self.render_presence_inner(ui, true);
        self.render_automations(ui);
        // Keep an open device menu current (a route change reloads the home).
        if ui.get_menu_open() {
            self.open_menu(ui, ui.get_menu_device() as i64);
        }
        self.show_colors(ui);
        if ui.get_room_menu_open() {
            self.open_room_menu(ui, ui.get_room_menu_room() as i64);
        }
        ui.set_loaded(true);
    }

    /// Push the loaded automations (Arbitrator, legacy MeatHandler, HA) into
    /// the Automations view models.
    pub fn render_automations(&self, ui: &AppWindow) {
        let home = self.home.as_ref();
        let make_card = |a: &AutomationItem| -> AutomationCardItem {
            let (when_text, if_text, then_text) = match (&a.spec, home) {
                (Some(spec), Some(h)) => (
                    view::automation_when_summary(spec, h),
                    view::automation_if_summary(spec, h),
                    view::automation_then_summary(spec, h),
                ),
                _ => (String::new(), String::new(), String::new()),
            };
            AutomationCardItem {
                id: a.id.as_str().into(),
                name: a.name.as_str().into(),
                description: a.description.as_str().into(),
                origin: a.origin.as_str().into(),
                enabled: a.enabled,
                when_text: when_text.into(),
                if_text: if_text.into(),
                then_text: then_text.into(),
                last_triggered: a
                    .last_triggered
                    .as_deref()
                    .and_then(|s| s.get(..16))
                    .map(|s| s.replace('T', " "))
                    .unwrap_or_default()
                    .into(),
            }
        };

        let mut arb = Vec::new();
        let mut legacy = Vec::new();
        let mut ha = Vec::new();
        let ha_configured = self.automations.as_ref().is_some_and(|r| r.ha_configured);
        if let Some(resp) = &self.automations {
            for a in &resp.automations {
                let card = make_card(a);
                match a.origin.as_str() {
                    "arbitrator" => arb.push(card),
                    "legacy_homevoice" => legacy.push(card),
                    _ => ha.push(card),
                }
            }
        }
        let rules = match (&self.automations, home) {
            (Some(resp), Some(h)) => view::room_rule_groups(h, &resp.room_rules, self.presence.as_ref()),
            _ => Vec::new(),
        };
        ui.set_room_rules(model(rules.into_iter().map(|(rule, rooms)| RoomRuleGroup {
            rule: rule.into(),
            on: rooms.iter().filter(|r| r.enabled).count() as i32,
            on_in: rooms.iter().find(|r| r.enabled).map(|r| r.room.as_str()).unwrap_or_default().into(),
            rooms: model(rooms.into_iter().map(|r| RoomRuleItem {
                room_id: r.room_id as i32,
                room: r.room.into(),
                controls: r.controls.into(),
                enabled: r.enabled,
                sensor: r.sensor,
                has_lights: r.has_lights,
            })),
        })));
        let off_after = self.automations.as_ref().and_then(|a| a.off_after_min);
        ui.set_off_after(off_after.map_or(-1, |m| m as i32));
        ui.set_automations_ha_configured(ha_configured);
        ui.set_automations_note(self.automations_note.as_str().into());
        ui.set_arbitrator_automations(model(arb.into_iter()));
        ui.set_legacy_automations(model(legacy.into_iter()));
        ui.set_ha_automations(model(ha.into_iter()));
        if ui.get_room_menu_open() {
            self.render_room_rule(ui, ui.get_room_menu_room() as i64);
        }
    }

    fn sync_draft_lists(&self, ui: &AppWindow) {
        let Some(home) = &self.home else { return };
        ui.set_auto_draft_conditions(model(self.draft.conditions.iter().enumerate().map(|(i, c)| DraftListItem {
            index: i as i32,
            label: view::format_condition_label(c, home).into(),
        })));
        ui.set_auto_draft_actions(model(self.draft.actions.iter().enumerate().map(|(i, a)| DraftListItem {
            index: i as i32,
            label: view::format_action_label(a, home).into(),
        })));
    }

    fn sync_action_choices(&mut self, ui: &AppWindow, target_idx: usize) {
        let choices: Vec<String> = self
            .draft
            .action_targets
            .get(target_idx)
            .map(|t| {
                t.actions
                    .iter()
                    .filter(|a| !matches!(a.as_str(), "set_color" | "set_color_temp"))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let needs_val = choices.first().is_some_and(|a| action_needs_value(a));
        ui.set_auto_action_choices(model(choices.iter().map(|a| SharedString::from(action_display(a)))));
        ui.set_auto_action_choice_index(0);
        ui.set_auto_action_needs_value(needs_val);
        self.draft.action_choices = choices;
    }

    fn prepare_draft_options(&mut self, ui: &AppWindow) {
        let my_name = ui.get_person_name().trim().to_string();
        let mut presence_people = self
            .automations
            .as_ref()
            .map(|r| r.presence_people.clone())
            .unwrap_or_default();
        if !my_name.is_empty() && !presence_people.iter().any(|p| p.eq_ignore_ascii_case(&my_name)) {
            presence_people.insert(0, my_name.clone());
        }
        // HA people come only from HA: a guessed `person.<name>` entity may
        // not exist, and a rule pointing at it would never fire.
        let ha_people = self.automations.as_ref().map(|r| r.ha_people.clone()).unwrap_or_default();
        let mut room_names: Vec<String> = self
            .home
            .as_ref()
            .map(|h| h.rooms.iter().map(|r| r.name.clone()).collect())
            .unwrap_or_default();
        room_names.sort_by_key(|r| r.to_lowercase());
        let state_targets = self.home.as_ref().map(view::state_targets).unwrap_or_default();
        let action_targets = self.home.as_ref().map(view::automation_targets).unwrap_or_default();

        ui.set_auto_trigger_kinds(model(TRIGGER_KINDS.iter().map(|s| SharedString::from(*s))));
        ui.set_auto_sun_events(model(SUN_EVENTS.iter().map(|s| SharedString::from(*s))));
        ui.set_auto_cond_kinds(model(COND_KINDS.iter().map(|s| SharedString::from(*s))));
        ui.set_auto_presence_people(model(presence_people.iter().map(|s| SharedString::from(s.as_str()))));
        ui.set_auto_ha_people(model(ha_people.iter().map(|p| SharedString::from(p.name.as_str()))));
        ui.set_auto_room_names(model(room_names.iter().map(|s| SharedString::from(s.as_str()))));
        ui.set_auto_state_target_names(model(state_targets.iter().map(|t| SharedString::from(t.label.as_str()))));
        ui.set_auto_action_target_names(model(action_targets.iter().map(|t| SharedString::from(t.label.as_str()))));

        self.draft.presence_people = presence_people;
        self.draft.ha_people = ha_people;
        self.draft.room_names = room_names;
        self.draft.state_targets = state_targets;
        self.draft.action_targets = action_targets;
        self.sync_action_choices(ui, 0);
    }

    /// Where a saved rule's room is in the list. A room that is gone is added
    /// to the list as "not found", so opening and saving a rule never swaps it
    /// for another one. The same goes for the three below.
    fn pick_room(&mut self, ui: &AppWindow, room: &str) -> i32 {
        let known = self.home.as_ref().and_then(|h| h.room_named(room)).map_or(room, |r| r.name.as_str());
        let (i, missing) = view::find_or_keep(&mut self.draft.room_names, |r| r == known, || room.to_string());
        if missing {
            push_label(&ui.get_auto_room_names(), view::not_found(room));
        }
        i
    }

    fn pick_presence_person(&mut self, ui: &AppWindow, person: &str) -> i32 {
        if person.is_empty() {
            return 0;
        }
        let same = |p: &String| p.eq_ignore_ascii_case(person);
        let (i, missing) = view::find_or_keep(&mut self.draft.presence_people, same, || person.to_string());
        if missing {
            push_label(&ui.get_auto_presence_people(), view::not_found(person));
        }
        i
    }

    fn pick_ha_person(&mut self, ui: &AppWindow, entity: &str) -> i32 {
        if entity.is_empty() {
            return 0;
        }
        let keep = || HaPerson { entity_id: entity.to_string(), name: entity.to_string() };
        let (i, missing) = view::find_or_keep(&mut self.draft.ha_people, |p| p.entity_id == entity, keep);
        if missing {
            push_label(&ui.get_auto_ha_people(), view::not_found(entity));
        }
        i
    }

    fn pick_state_target(&mut self, ui: &AppWindow, device_id: i64, entity: &str) -> i32 {
        let keep = || view::ActionTarget {
            device_id,
            entity_id: entity.to_string(),
            label: view::not_found(entity),
            domain: entity.split('.').next().unwrap_or_default().to_string(),
            actions: Vec::new(),
        };
        let (i, missing) = view::find_or_keep(&mut self.draft.state_targets, |t| t.entity_id == entity, keep);
        if missing {
            push_label(&ui.get_auto_state_target_names(), view::not_found(entity));
        }
        i
    }

    /// Populate and open the automation editor modal for a new or existing rule.
    pub fn open_automation_editor(&mut self, ui: &AppWindow, editing_id: Option<String>, spec: AutomationSpec) {
        self.prepare_draft_options(ui);
        self.draft.editing_id = editing_id.clone();
        self.draft.conditions = spec.conditions.clone();
        self.draft.actions = spec.actions.clone();

        ui.set_auto_editor_editing(editing_id.is_some());
        ui.set_auto_editor_error("".into());
        ui.set_auto_draft_name(spec.name.as_str().into());
        ui.set_auto_draft_description(spec.description.as_str().into());
        ui.set_auto_trigger_person_index(0);
        ui.set_auto_trigger_room_index(0);
        ui.set_auto_trigger_ha_person_index(0);
        ui.set_auto_trigger_state_target_index(0);
        ui.set_auto_trigger_time("20:00".into());
        ui.set_auto_trigger_sun_index(0);
        ui.set_auto_trigger_offset_min("0".into());
        ui.set_auto_trigger_for_s("0".into());
        ui.set_auto_trigger_state_to("on".into());
        ui.set_auto_cond_kind_index(0);
        ui.set_auto_cond_room_index(0);
        ui.set_auto_cond_after("18:00".into());
        ui.set_auto_cond_before("23:00".into());
        ui.set_auto_cond_state_target_index(0);
        ui.set_auto_cond_state_value("off".into());
        ui.set_auto_action_is_delay(false);
        ui.set_auto_action_target_index(0);
        ui.set_auto_action_value("50".into());
        ui.set_auto_action_delay_s("60".into());

        match &spec.trigger {
            AutomationTrigger::RoomEnter { person, room, for_s } => {
                ui.set_auto_trigger_kind_index(0);
                let pi = self.pick_presence_person(ui, person);
                let ri = self.pick_room(ui, room);
                ui.set_auto_trigger_person_index(pi);
                ui.set_auto_trigger_room_index(ri);
                ui.set_auto_trigger_for_s(for_s.to_string().into());
            }
            AutomationTrigger::RoomLeave { person, room, for_s } => {
                ui.set_auto_trigger_kind_index(1);
                let pi = self.pick_presence_person(ui, person);
                let ri = self.pick_room(ui, room);
                ui.set_auto_trigger_person_index(pi);
                ui.set_auto_trigger_room_index(ri);
                ui.set_auto_trigger_for_s(for_s.to_string().into());
            }
            AutomationTrigger::ZoneEnter { person_entity, for_s } => {
                ui.set_auto_trigger_kind_index(2);
                let pi = self.pick_ha_person(ui, person_entity);
                ui.set_auto_trigger_ha_person_index(pi);
                ui.set_auto_trigger_for_s(for_s.to_string().into());
            }
            AutomationTrigger::ZoneLeave { person_entity, for_s } => {
                ui.set_auto_trigger_kind_index(3);
                let pi = self.pick_ha_person(ui, person_entity);
                ui.set_auto_trigger_ha_person_index(pi);
                ui.set_auto_trigger_for_s(for_s.to_string().into());
            }
            AutomationTrigger::Time { at } => {
                ui.set_auto_trigger_kind_index(4);
                ui.set_auto_trigger_time(at.as_str().into());
            }
            AutomationTrigger::Sun { event, offset_min } => {
                ui.set_auto_trigger_kind_index(5);
                ui.set_auto_trigger_sun_index(if event == "sunrise" { 1 } else { 0 });
                ui.set_auto_trigger_offset_min(offset_min.to_string().into());
            }
            AutomationTrigger::DeviceState { device_id, entity_id, to, for_s } => {
                ui.set_auto_trigger_kind_index(6);
                let ti = self.pick_state_target(ui, *device_id, entity_id);
                ui.set_auto_trigger_state_target_index(ti);
                ui.set_auto_trigger_state_to(to.as_str().into());
                ui.set_auto_trigger_for_s(for_s.to_string().into());
            }
        }
        self.sync_draft_lists(ui);
        ui.set_auto_editor_open(true);
    }

    fn build_draft_spec(&self, ui: &AppWindow) -> Result<AutomationSpec, String> {
        let name = ui.get_auto_draft_name().trim().to_string();
        if name.is_empty() {
            return Err("Enter a name for this automation.".into());
        }
        let description = ui.get_auto_draft_description().trim().to_string();
        let for_raw = ui.get_auto_trigger_for_s().trim().to_string();
        let for_s: u32 = if for_raw.is_empty() {
            0
        } else {
            for_raw.parse().map_err(|_| "Enter a valid number of seconds for Hold for.".to_string())?
        };
        let trigger = match ui.get_auto_trigger_kind_index() {
            0 => {
                let person = self.draft.presence_people.get(ui.get_auto_trigger_person_index().max(0) as usize).cloned().unwrap_or_default();
                let room = self.draft.room_names.get(ui.get_auto_trigger_room_index().max(0) as usize).cloned().unwrap_or_default();
                if room.is_empty() {
                    return Err("Pick a room for the trigger.".into());
                }
                AutomationTrigger::RoomEnter { person, room, for_s }
            }
            1 => {
                let person = self.draft.presence_people.get(ui.get_auto_trigger_person_index().max(0) as usize).cloned().unwrap_or_default();
                let room = self.draft.room_names.get(ui.get_auto_trigger_room_index().max(0) as usize).cloned().unwrap_or_default();
                if room.is_empty() {
                    return Err("Pick a room for the trigger.".into());
                }
                AutomationTrigger::RoomLeave { person, room, for_s }
            }
            2 => {
                let person_entity = self
                    .draft
                    .ha_people
                    .get(ui.get_auto_trigger_ha_person_index().max(0) as usize)
                    .map(|p| p.entity_id.clone())
                    .unwrap_or_default();
                AutomationTrigger::ZoneEnter { person_entity, for_s }
            }
            3 => {
                let person_entity = self
                    .draft
                    .ha_people
                    .get(ui.get_auto_trigger_ha_person_index().max(0) as usize)
                    .map(|p| p.entity_id.clone())
                    .unwrap_or_default();
                AutomationTrigger::ZoneLeave { person_entity, for_s }
            }
            4 => AutomationTrigger::Time { at: ui.get_auto_trigger_time().trim().to_string() },
            5 => {
                let offset_raw = ui.get_auto_trigger_offset_min().trim().to_string();
                let offset_min: i32 = if offset_raw.is_empty() {
                    0
                } else {
                    offset_raw.parse().map_err(|_| "Enter a valid offset in minutes.".to_string())?
                };
                AutomationTrigger::Sun {
                    event: if ui.get_auto_trigger_sun_index() == 1 { "sunrise".into() } else { "sunset".into() },
                    offset_min,
                }
            }
            _ => {
                let Some(t) = self.draft.state_targets.get(ui.get_auto_trigger_state_target_index().max(0) as usize) else {
                    return Err("Pick a device for the trigger.".into());
                };
                let to = ui.get_auto_trigger_state_to().trim().to_string();
                if to.is_empty() {
                    return Err("Enter the device state that triggers this rule.".into());
                }
                AutomationTrigger::DeviceState {
                    device_id: t.device_id,
                    entity_id: t.entity_id.clone(),
                    to,
                    for_s,
                }
            }
        };
        let no_person = match &trigger {
            AutomationTrigger::RoomEnter { person, .. } | AutomationTrigger::RoomLeave { person, .. } => person.is_empty(),
            AutomationTrigger::ZoneEnter { person_entity, .. } | AutomationTrigger::ZoneLeave { person_entity, .. } => {
                person_entity.is_empty()
            }
            _ => false,
        };
        if no_person {
            return Err("Pick a person for the trigger.".into());
        }
        if self.draft.actions.is_empty() {
            return Err("Add at least one action under Then.".into());
        }
        Ok(AutomationSpec {
            name,
            description,
            trigger,
            conditions: self.draft.conditions.clone(),
            actions: self.draft.actions.clone(),
        })
    }

    /// Fill the room menu: name and the house's floors.
    /// The room menu's scanner rows: when each last reported, and its light.
    fn render_room_scanners(&self, ui: &AppWindow, room: i64) {
        let found = self.home.as_ref().zip(self.presence.as_ref()).map(|(h, p)| view::room_scanners(h, p, room));
        ui.set_room_menu_scanners_known(found.is_some() && self.presence_note.is_empty());
        let trouble = |s: &str| self.presence.iter().flat_map(|p| &p.troubles).find(|t| t.room == s);
        ui.set_room_menu_scanners(model(found.into_iter().flatten().map(|s| RoomScannerItem {
            name: s.room.as_str().into(),
            ago_s: s.last_report_s.min(i32::MAX as u64) as i32,
            has_light: s.led.is_some(),
            light_on: s.led.unwrap_or(false),
            trouble: trouble(&s.room).is_some(),
            silent: trouble(&s.room).is_some_and(|t| t.silent),
        })));
        self.render_edges(ui, room);
    }

    /// The room menu's edges: the lines to the next rooms, where the phone is
    /// against the one being set, and the sensor values of a debug build.
    fn render_edges(&self, ui: &AppWindow, room: i64) {
        let (Some(home), Some(p)) = (self.home.as_ref(), self.presence.as_ref()) else {
            ui.set_room_menu_edges(Default::default());
            return;
        };
        let name = |s: &str| SharedString::from(view::scanner_name(home, s));
        let edges = edges::of_room(home, p, room);
        let phone = view::phone_of(p, &ui.get_person_name());
        let your_room = phone.and_then(|p| p.room.as_deref()).map(name).unwrap_or_default();
        ui.set_edge_phone_known(phone.is_some());
        ui.set_edge_your_room(your_room.clone());
        // A scanner can go while its line is being set.
        let index = ui.get_edge_index().max(0) as usize;
        if ui.get_room_menu_edging() && index >= edges.len() {
            ui.set_room_menu_edging(false);
        }
        let gap = phone.zip(edges.get(index)).and_then(|(phone, edge)| edges::gap(phone, edge));
        ui.set_edge_heard(gap.is_some());
        ui.set_edge_gap(gap.unwrap_or(0.0) as f32);
        ui.set_edge_trail(model(self.edge_trail.iter().copied()));
        let items = edges.iter().map(|e| EdgeItem {
            here: e.here.as_str().into(),
            other: e.other.as_str().into(),
            here_name: name(&e.here),
            other_name: name(&e.other),
            db: e.db as f32,
        });
        // In place, so a line being dragged outlives the next reading.
        if let Some(new) = update_rows(&ui.get_room_menu_edges(), items.collect(), |a, b| a.here == b.here && a.other == b.other) {
            ui.set_room_menu_edges(new);
        }

        if !ui.get_debug_build() {
            return;
        }
        let db = |v: f64| SharedString::from(format!("{v:+.1}"));
        let plain = |v: f64| SharedString::from(format!("{v:.0}"));
        let secs = |s: Option<u64>| s.map_or(-1, |s| s.min(i32::MAX as u64) as i32);
        let choice = phone.and_then(|p| p.choice.as_ref());
        ui.set_sensor_rules(SensorRules {
            phone_known: phone.is_some(),
            known: choice.is_some(),
            room: your_room,
            phone: choice.map(|c| c.phone.as_str()).unwrap_or_default().into(),
            need: choice.and_then(|c| c.need_db).map(plain).unwrap_or_default(),
            hold_s: secs(choice.and_then(|c| c.hold_s)),
            far: choice.map(|c| plain(c.far_db)).unwrap_or_default(),
            weakest: choice.map(|c| plain(c.weakest_db)).unwrap_or_default(),
            why: choice.map(|c| c.why.as_str()).unwrap_or_default().into(),
        });
        let rows = phone.map(|phone| edges::sensors(Some(home), p, phone, room)).unwrap_or_default();
        ui.set_sensor_rows(model(rows.into_iter().map(|s| {
            let lead = s.lead.as_ref();
            SensorRow {
                name: name(&s.scanner),
                shown: view::match_room(home, &s.scanner) == Some(room),
                current: s.current,
                dbm: s.heard.map(|(rssi, _)| format!("{rssi:.1}").into()).unwrap_or_default(),
                age_s: secs(s.heard.map(|(_, age)| age)),
                compared: lead.is_some(),
                lead: lead.map(|l| db(l.db)).unwrap_or_default(),
                edge: lead.filter(|l| l.edge_db != 0.0).map(|l| db(l.edge_db)).unwrap_or_default(),
                takes_over: lead.map(|l| format!("{:.1}", l.takes_over).into()).unwrap_or_default(),
                same_floor: lead.is_some_and(|l| l.same_floor),
                ahead_s: secs(lead.and_then(|l| l.ahead_s)),
                far_ahead_s: secs(lead.and_then(|l| l.far_ahead_s)),
                far_hold_s: secs(lead.map(|l| l.far_hold_s)),
            }
        })));
    }

    /// Take in newer presence. Only the menu's own requests ask how each room is
    /// being decided, so in between the last answer to that stays.
    fn set_presence(&mut self, mut new: Presence) {
        for person in new.people.iter_mut().filter(|p| p.choice.is_none()) {
            let old = self.presence.iter_mut().flat_map(|p| &mut p.people).find(|o| o.beacon == person.beacon && o.room == person.room);
            person.choice = old.and_then(|o| o.choice.take());
        }
        self.presence = Some(new);
    }

    /// Remember where the phone was against the edge being set, for the dots
    /// behind it.
    fn follow_edge(&mut self, ui: &AppWindow) {
        let edge = self.edge_shown(ui);
        let phone = self.presence.as_ref().and_then(|p| view::phone_of(p, &ui.get_person_name()));
        let Some(gap) = phone.zip(edge).and_then(|(phone, edge)| edges::gap(phone, &edge)) else { return };
        if self.edge_trail.len() >= EDGE_TRAIL {
            self.edge_trail.pop_front();
        }
        self.edge_trail.push_back(gap as f32);
    }

    /// The edge being set, as it is saved.
    fn edge_shown(&self, ui: &AppWindow) -> Option<edges::Edge> {
        let (home, p) = (self.home.as_ref()?, self.presence.as_ref()?);
        if !ui.get_room_menu_edging() {
            return None;
        }
        edges::of_room(home, p, ui.get_room_menu_room() as i64).into_iter().nth(ui.get_edge_index().max(0) as usize)
    }

    /// The edge being set, as it is in the window now.
    fn edge_wanted(&self, ui: &AppWindow) -> Option<RoomEdge> {
        self.edge_shown(ui).map(|e| RoomEdge { room: e.here, next_to: e.other, db: ui.get_edge_db() as f64 })
    }

    /// The last minutes with the saved edge and with the one being set.
    pub fn show_tried(&self, ui: &AppWindow, tried: &EdgeTried) {
        let Some(edge) = self.edge_shown(ui) else { return };
        let total = tried.saved.first().map_or(0, |r| r.ago_s);
        let bar = |rooms: &[arbitrator_api::RoomSince]| {
            model(edges::spans(rooms, &edge, total).into_iter().map(|s| EdgeSpan { from: s.from, to: s.to, room: s.room }))
        };
        ui.set_edge_minutes((total as i32 + 30) / 60);
        ui.set_edge_saved_spans(bar(&tried.saved));
        ui.set_edge_tried_spans(bar(&tried.tried));
        ui.set_edge_saved_moves(tried.saved.len().saturating_sub(1) as i32);
        ui.set_edge_tried_moves(tried.tried.len().saturating_sub(1) as i32);
        ui.set_edge_tried(true);
    }

    pub fn open_room_menu(&self, ui: &AppWindow, room: i64) {
        let Some(r) = self.home.as_ref().and_then(|h| h.rooms.iter().find(|r| r.id == room)) else {
            ui.set_room_menu_open(false);
            return;
        };
        if !ui.get_room_menu_open() || ui.get_room_menu_room() != room as i32 {
            ui.set_room_menu_renaming(false);
            ui.set_room_menu_new_floor("".into());
            ui.set_room_menu_merge_into(0);
            ui.set_room_menu_merging(false);
            ui.set_room_menu_flooring(false);
            ui.set_room_menu_edging(false);
            ui.set_room_menu_sensors(false);
            ui.set_room_menu_advanced(false);
        }
        ui.set_room_menu_room(room as i32);
        ui.set_room_menu_name(r.name.as_str().into());
        let home = self.home.as_ref().expect("checked above");
        let floors = view::floor_choices(home, room);
        ui.set_room_menu_floor_name(floors.iter().find(|f| f.current).map(|f| f.name.as_str()).unwrap_or_default().into());
        ui.set_room_menu_floors(model(floors.into_iter().map(|f| FloorChoiceItem {
            id: f.id as i32,
            name: f.name.into(),
            current: f.current,
        })));
        ui.set_room_menu_merge_choices(model(
            view::merge_choices(home, room).into_iter().map(|(id, name)| HiddenItem { id: id as i32, name: name.into() }),
        ));
        self.render_room_rule(ui, room);
        self.render_room_scanners(ui, room);
        ui.set_room_menu_open(true);
    }

    /// The Floors and stairs page: the house's floors, top first.
    fn render_floor_rows(&self, ui: &AppWindow, home: &Home, house: i64) {
        let rows = view::floor_rows(home, house);
        ui.set_height_missing(rows.iter().any(|f| f.above.is_some() && f.height_m.is_none()));
        // Stairs being set stay the same ones when the floors move, and close
        // when there are none any more.
        let editing = ui.get_height_floor() as i64;
        if editing != 0 {
            match rows.iter().position(|f| f.id == editing && f.above.is_some()) {
                Some(i) => ui.set_height_index(i as i32),
                None => ui.set_height_floor(0),
            }
        }
        let items = rows
            .into_iter()
            .map(|f| FloorRowItem {
                id: f.id as i32,
                name: f.name.into(),
                rooms: f.rooms.join(", ").into(),
                above: f.above.unwrap_or_default().into(),
                height: f.height_m.map(view::height_text).unwrap_or_default().into(),
            })
            .collect();
        // In place, so a row being dragged stays under the finger.
        if let Some(new) = update_rows(&ui.get_floor_rows(), items, |a, b| a.id == b.id) {
            ui.set_floor_rows(new);
        }
    }

    /// The room menu's "Lights follow people" part. Hidden until the rules
    /// are loaded, and for a server without them.
    fn render_room_rule(&self, ui: &AppWindow, room: i64) {
        let rule = self
            .automations
            .as_ref()
            .filter(|a| a.ha_configured)
            .and_then(|a| a.room_rules.iter().find(|r| r.room_id == room && r.rule == arbitrator_api::room_rules::LIGHTS_FOLLOW));
        ui.set_room_menu_follow_on(rule.is_some_and(|r| r.enabled));
        // Only with the rule on: it is part of it.
        let at_sunset = rule.filter(|r| r.enabled).and_then(|r| r.at_sunset);
        ui.set_room_menu_sunset_known(at_sunset.is_some());
        ui.set_room_menu_sunset_on(at_sunset == Some(true));
        let welcome = rule.filter(|r| r.enabled).and_then(|r| r.tv_welcome);
        ui.set_room_menu_welcome_known(welcome.is_some());
        ui.set_room_menu_welcome_on(welcome == Some(true));
        ui.set_room_menu_follow_any(rule.is_some_and(|r| !r.controls.is_empty()));
        ui.set_room_menu_lights(model(rule.into_iter().flat_map(|r| &r.lights).map(|l| RuleLightItem {
            device: l.device_id as i32,
            name: l.name.as_str().into(),
            included: l.included,
        })));
    }

    /// Fill the device menu: name and routes.
    pub fn open_menu(&self, ui: &AppWindow, device: i64) {
        let Some(d) = self.home.as_ref().and_then(|h| h.devices.iter().find(|d| d.id == device)) else {
            ui.set_menu_open(false);
            return;
        };
        if !ui.get_menu_open() || ui.get_menu_device() != device as i32 || ui.get_menu_name() != d.name.as_str() {
            ui.set_menu_edit_name(d.name.as_str().into());
            if !ui.get_menu_open() || ui.get_menu_device() != device as i32 {
                ui.set_menu_part(DeviceMenuPart::Controls);
                ui.set_menu_message("".into());
                ui.set_menu_message_state(0);
            }
        }
        ui.set_menu_device(device as i32);
        ui.set_menu_name(d.name.as_str().into());
        let home = self.home.as_ref().expect("checked above");
        ui.set_menu_mates(model(
            view::room_mates(home, device).into_iter().map(|(id, name)| HiddenItem { id: id as i32, name: name.into() }),
        ));
        ui.set_menu_move_choices(model(
            view::move_choices(home, device, self.house)
                .into_iter()
                .map(|r| RoomChoiceItem { id: r.id as i32, name: r.name.into(), floor: r.floor.into() }),
        ));
        ui.set_menu_room(d.room_id.and_then(|id| home.rooms.iter().find(|r| r.id == id)).map(|r| r.name.as_str()).unwrap_or_default().into());
        ui.set_menu_hidden(d.hidden);
        self.show_controls(ui, d);
        // Nothing to control here: straight to the settings.
        if ui.get_menu_part() == DeviceMenuPart::Controls && ui.get_menu_controls().row_count() == 0 && !ui.get_menu_shows_messages() {
            ui.set_menu_part(DeviceMenuPart::Settings);
        }
        ui.set_menu_routes(model(view::routes(d).into_iter().map(|r| RouteItem {
            entity: r.entity_id.into(),
            label: r.label.into(),
            first: r.first,
        })));
        ui.set_menu_busy(self.is_acting(device));
        ui.set_menu_open(true);
    }

    /// Open the color wheel for a device's light (`entity` empty: its own).
    pub fn open_colors(&self, ui: &AppWindow, device: i64, entity: &str) {
        if ui.get_color_wheel().size().width == 0 {
            ui.set_color_wheel(colors::wheel(WHEEL_PX));
        }
        ui.set_color_device(device as i32);
        ui.set_color_entity(entity.into());
        ui.set_color_open(true);
        self.show_colors(ui);
    }

    /// Keep an open color wheel current. A light that is gone, or no longer
    /// takes colors, closes it.
    fn show_colors(&self, ui: &AppWindow) {
        if !ui.get_color_open() {
            return;
        }
        let device = ui.get_color_device() as i64;
        let light = self.home.as_ref().and_then(|h| h.devices.iter().find(|d| d.id == device)).and_then(|d| {
            let c = view::light_color(d, &ui.get_color_entity(), self.asked_of(device).as_ref())?;
            let (hue, saturation) = c.now.unwrap_or_default();
            let (warm, cool) = c.whites.unwrap_or_default();
            Some(ColorLightItem {
                name: d.name.as_str().into(),
                known: c.now.is_some(),
                now: ColorItem { hue: hue as f32, saturation: saturation as f32 },
                warm_kelvin: warm as f32,
                cool_kelvin: cool as f32,
                locked: self.is_acting(device) || view::tile(d).status == "unavailable",
            })
        });
        match light {
            Some(light) => ui.set_color_light(light),
            None => ui.set_color_open(false),
        }
    }

    /// The room whose main switch works this device's light.
    fn room_of_light(&self, device: i64) -> Option<i64> {
        self.home.as_ref().and_then(|h| view::room_of_light(h, device))
    }

    /// Whether an action is on its way for a device, by itself or as one of
    /// its room's lights.
    fn is_acting(&self, device: i64) -> bool {
        self.acting.contains_key(&Target::Device(device))
            || self.room_of_light(device).is_some_and(|r| self.acting.contains_key(&Target::Room(r)))
    }

    /// What a device was last asked, by itself or as one of its room's lights.
    fn asked_of(&self, device: i64) -> Option<ActionRequest> {
        self.asked.get(&Target::Device(device)).cloned().or_else(|| {
            let room = self.room_of_light(device)?;
            view::light_request(self.home.as_ref()?, room, device, self.asked.get(&Target::Room(room))?)
        })
    }

    /// The device's tile with what it is doing right now.
    fn device_item(&self, mut t: view::Tile) -> DeviceItem {
        if let Some(req) = self.asked_of(t.id) {
            t.ask(&req);
        }
        DeviceItem { busy: self.is_acting(t.id), ..device_item(&t) }
    }

    /// The room's main light switch, the same way.
    fn room_light_item(&self, room: i64) -> RoomLightItem {
        let light = self.home.as_ref().and_then(|h| view::room_light(h, room, |d| self.asked_of(d)));
        let Some(l) = light else { return RoomLightItem::default() };
        RoomLightItem {
            shown: true,
            lights: l.lights as i32,
            on: l.on as i32,
            level: l.level.unwrap_or(0),
            has_level: l.level.is_some(),
            can_dim: l.can_dim,
            gone: l.unavailable,
            busy: self.acting.contains_key(&Target::Room(room)),
        }
    }

    /// The entity that shows messages on a device's screen.
    fn screen_of(&self, device: i64) -> Option<String> {
        let d = self.home.as_ref()?.devices.iter().find(|d| d.id == device)?;
        view::message_screen(d).map(|e| e.id.clone())
    }

    fn show_controls(&self, ui: &AppWindow, d: &Device) {
        let screen = view::message_screen(d);
        ui.set_menu_shows_messages(screen.is_some());
        ui.set_menu_screen_on(screen.is_some_and(view::is_running));
        let mut rows = view::controls(d);
        if let Some(req) = self.asked_of(d.id) {
            rows.iter_mut().for_each(|r| r.ask(&req));
        }
        // Setting right what is shown wrong is no control: it sends nothing.
        let (fixes, rows): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| matches!(r.kind, view::ControlKind::Believed { .. }));
        let same = |a: &ControlItem, b: &ControlItem| (&a.entity, &a.action) == (&b.entity, &b.action);
        if let Some(new) = update_rows(&ui.get_menu_controls(), rows.into_iter().map(control_item).collect(), same) {
            ui.set_menu_controls(new);
        }
        if let Some(new) = update_rows(&ui.get_menu_fixes(), fixes.into_iter().map(control_item).collect(), same) {
            ui.set_menu_fixes(new);
        }
    }

    /// Draw one device again, and nothing else.
    fn show_device(&self, ui: &AppWindow, device: i64) {
        let Some(d) = self.home.as_ref().and_then(|h| h.devices.iter().find(|d| d.id == device)) else { return };
        for tiles in [ui.get_devices(), ui.get_routines()] {
            if let Some(i) = tiles.iter().position(|t| t.id as i64 == device) {
                let item = self.device_item(view::tile(d));
                if tiles.row_data(i).as_ref() != Some(&item) {
                    tiles.set_row_data(i, item);
                }
            }
        }
        if ui.get_menu_device() as i64 == device {
            ui.set_menu_busy(self.is_acting(device));
            if ui.get_menu_open() {
                self.show_controls(ui, d);
            }
        }
        if ui.get_color_device() as i64 == device {
            self.show_colors(ui);
        }
    }

    /// Draw one room's main light switch and active device count again, in
    /// the room and in the list.
    fn show_room_light(&self, ui: &AppWindow, room: i64) {
        let light = self.room_light_item(room);
        let active = self.home.as_ref().map(|h| {
            let house = view::current_house(h, self.house);
            view::floors(h, house)
                .into_iter()
                .flat_map(|f| f.rooms)
                .find(|r| r.id == room)
                .map(|r| r.active as i32)
        });
        for floor in ui.get_floors().iter() {
            if let Some((i, row)) = floor.rooms.iter().enumerate().find(|(_, r)| r.id as i64 == room) {
                let next_active = active.flatten().unwrap_or(row.active);
                if row.light != light || row.active != next_active {
                    floor.rooms.set_row_data(i, RoomItem { light: light.clone(), active: next_active, ..row });
                }
            }
        }
        if ui.get_room_id() as i64 == room {
            ui.set_room_light(light);
        }
    }

    /// Draw everything an action on `target` shows on again.
    fn show(&self, ui: &AppWindow, target: Target) {
        let room = match target {
            Target::Device(device) => {
                self.show_device(ui, device);
                self.home
                    .as_ref()
                    .and_then(|h| h.devices.iter().find(|d| d.id == device))
                    .map(view::group)
                    .or_else(|| self.room_of_light(device))
            }
            Target::Room(room) => {
                let lights = self.home.iter().flat_map(|h| &h.rooms).filter(|r| r.id == room).flat_map(|r| &r.lights);
                lights.for_each(|l| self.show_device(ui, l.device_id));
                Some(room)
            }
        };
        if let Some(room) = room {
            self.show_room_light(ui, room);
        }
    }

    /// The person asked for this: show it at once.
    pub fn ask(&mut self, ui: &AppWindow, target: Target, req: ActionRequest) {
        self.asked.insert(target, req);
        self.show(ui, target);
    }

    /// An action on `target` started or ended: lock or free its controls and
    /// nothing else.
    pub fn set_acting(&mut self, ui: &AppWindow, target: Target, on: bool) {
        let left = self.acting.entry(target).or_default();
        *left = if on { *left + 1 } else { left.saturating_sub(1) };
        if *left == 0 {
            self.acting.remove(&target);
            self.asked.remove(&target);
        }
        self.show(ui, target);
    }

    /// A device as it is after action number `number`.
    pub fn set_device(&mut self, device: Device, number: u64) {
        self.acted.insert(device.id, number);
        if let Some(d) = self.home.as_mut().and_then(|h| h.devices.iter_mut().find(|d| d.id == device.id)) {
            *d = device;
        }
    }

    /// These two are not the same device: stop asking.
    pub fn dismissed(&mut self, a: i64, b: i64) {
        self.duplicates.retain(|d| (d.a, d.b) != (a, b) && (d.a, d.b) != (b, a));
    }

    /// These devices changed on the server: draw what shows them, and nothing
    /// else. What was just asked of one stays on screen until it is done.
    pub fn changed(&mut self, ui: &AppWindow, devices: Vec<Device>) {
        for device in devices {
            let id = device.id;
            let Some(d) = self.home.as_mut().and_then(|h| h.devices.iter_mut().find(|d| d.id == id)) else { continue };
            if *d != device {
                *d = device;
                self.show(ui, Target::Device(id));
            }
        }
        if let Some(home) = &self.home {
            let (on, off) = view::automation_counts(home);
            ui.set_automations_on(on as i32);
            ui.set_automations_off(off as i32);
        }
    }

    /// A home asked for when `asked` actions had finished. Devices that
    /// finished one since then are newer here, and stay as they are.
    pub fn set_home(&mut self, mut home: Home, asked: u64) {
        self.acted.retain(|_, number| *number > asked);
        for d in &mut home.devices {
            let newer = self.acted.contains_key(&d.id).then_some(self.home.as_ref()).flatten();
            if let Some(shown) = newer.and_then(|h| h.devices.iter().find(|s| s.id == d.id)) {
                *d = shown.clone();
            }
        }
        self.home = Some(home);
    }
}

/// The app's own log on its page, newest first.
pub fn show_log(ui: &AppWindow, lines: &[applog::Line], now_ms: i64) {
    ui.set_log_copied(false);
    ui.set_log_lines(model(lines.iter().map(|l| LogLineItem {
        time: applog::time_text(l.at_ms, now_ms).into(),
        source: l.source.as_str().into(),
        text: l.text.as_str().into(),
        problem: l.problem(),
        times: l.times as i32,
    })));
}

fn model<T: Clone + 'static>(items: impl Iterator<Item = T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(items.collect::<Vec<T>>())))
}

/// `old` is the same phone as it shows now, if it does: its lists stay, so a
/// button in them keeps the finger that is on it.
/// Whether `name` is home and which phone says so, for their details.
pub fn home_away_item(name: &str, res: Result<HomePeople, String>) -> HomeAwayItem {
    let all = match res {
        Ok(all) => all,
        Err(code) => return HomeAwayItem { name: name.into(), state: code.into(), home: -1, ..Default::default() },
    };
    let person = all.people.into_iter().find(|p| p.name == name).unwrap_or_default();
    let mine = |id: &String| person.phones.contains(id);
    // Right after a pick the person may lag behind their phone.
    let home = person.home.or_else(|| all.phones.iter().filter(|p| mine(&p.id)).find_map(|p| p.home));
    HomeAwayItem {
        name: name.into(),
        state: "ready".into(),
        home: home.map_or(-1, i32::from),
        linked: !person.phones.is_empty(),
        phones: model(all.phones.iter().map(|p| HomePhoneItem {
            id: p.id.as_str().into(),
            name: p.name.as_str().into(),
            of: p.of.as_deref().filter(|_| !mine(&p.id)).unwrap_or_default().into(),
            chosen: mine(&p.id),
        })),
    }
}

fn person_item(
    home: Option<&Home>,
    presence: &Presence,
    p: &arbitrator_api::PersonPresence,
    telemetry: &debug::PresenceTelemetry,
    old: Option<PersonItem>,
) -> PersonItem {
    let label = view::person_label(p);
    let metrics = debug::person_signal_metrics(p);
    let margin_text = match (metrics.lead_db, &metrics.runner_up) {
        (Some(lead), Some(other)) if metrics.flapping_risk => {
            format!("Lead +{lead:.1} dB over {other} (close margin)")
        }
        (Some(lead), Some(other)) => format!("Lead +{lead:.1} dB over {other}"),
        _ => String::new(),
    };
    let named = p.name.as_deref().is_some_and(|n| !n.is_empty());
    let scanners = view::scanner_order(home, &p.scanners, |s| &s.room).into_iter().map(|s| {
        let delta_text = telemetry
            .reading_delta(&p.beacon, &label, &s.room)
            .map(|d| format!("{d:+.1}"))
            .unwrap_or_default();
        ScannerItem {
            room: s.room.as_str().into(),
            rssi: s.rssi.round() as i32,
            rssi_text: format!("{:.1} dBm", s.rssi).into(),
            delta_text: delta_text.into(),
            strength: debug::rssi_strength(s.rssi),
            winner: p.room.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(&s.room)),
            age_s: s.age_s.min(i32::MAX as u64) as i32,
            fresh: s.fresh,
        }
    });
    let other_rooms = view::other_rooms(home, presence, p).into_iter().map(SharedString::from);
    let (old_scanners, old_rooms) = old.map(|o| (o.scanners, o.other_rooms)).unwrap_or_default();
    PersonItem {
        name: label.as_str().into(),
        initial: label.trim().chars().next().filter(|_| named).map_or("?".into(), |c| c.to_uppercase().collect::<String>()).into(),
        named,
        beacon: p.beacon.as_str().into(),
        room: p.room.as_deref().unwrap_or("").into(),
        known_room: p.room.as_deref().is_some_and(|r| home.is_none_or(|h| view::match_room(h, r).is_some())),
        margin_text: margin_text.into(),
        flapping_risk: metrics.flapping_risk,
        heard_s: p.last_heard_s.map(|s| s.min(i32::MAX as u64) as i32).unwrap_or(-1),
        scanners: update_rows(&old_scanners, scanners.collect(), |a, b| a.room == b.room).unwrap_or(old_scanners),
        other_rooms: update_rows(&old_rooms, other_rooms.collect(), |a, b| a == b).unwrap_or(old_rooms),
    }
}

/// Change the rows of `current` in place when `items` are the same things in
/// the same order; otherwise return a new model to show. In place, what is on
/// screen keeps its state (an open editor, a finger on a slider).
fn update_rows<T: Clone + PartialEq + 'static>(
    current: &ModelRc<T>,
    items: Vec<T>,
    same: impl Fn(&T, &T) -> bool,
) -> Option<ModelRc<T>> {
    let rows = current.as_any().downcast_ref::<VecModel<T>>();
    let Some(rows) = rows.filter(|r| r.row_count() == items.len() && r.iter().zip(&items).all(|(a, b)| same(&a, b))) else {
        return Some(model(items.into_iter()));
    };
    for (i, item) in items.into_iter().enumerate() {
        if rows.row_data(i).as_ref() != Some(&item) {
            rows.set_row_data(i, item);
        }
    }
    None
}

fn show_save_error(ui: &AppWindow, saved: Result<(), String>) {
    if let Err(e) = saved {
        ui.set_error_detail(e.into());
        ui.set_error_code("prefs_failed".into());
    }
}

fn device_item(t: &view::Tile) -> DeviceItem {
    DeviceItem {
        id: t.id as i32,
        name: t.name.as_str().into(),
        kind: t.kind.as_str().into(),
        status: t.status.as_str().into(),
        level: t.level.unwrap_or(0),
        has_level: t.level.is_some(),
        target: t.target.unwrap_or(0.0),
        has_target: t.target.is_some(),
        current: t.current.unwrap_or(0.0),
        has_current: t.current.is_some(),
        value: t.value.as_str().into(),
        on: t.on,
        can_toggle: t.can_toggle,
        can_dim: t.can_dim,
        show_open: t.show_open,
        show_close: t.show_close,
        show_stop: t.show_stop,
        can_lock: t.can_lock,
        can_run: t.can_run,
        can_set_temp: t.can_set_temp,
        can_color: t.can_color,
        can_warmth: t.warmth.is_some(),
        warm_kelvin: t.warmth.map(|w| w.0).unwrap_or(0),
        cool_kelvin: t.warmth.map(|w| w.1).unwrap_or(0),
        has_light: t.light.is_some(),
        light_entity: t.light.as_ref().map(|l| l.entity_id.as_str()).unwrap_or("").into(),
        light_on: t.light.as_ref().is_some_and(|l| l.on),
        light_level: t.light.as_ref().and_then(|l| l.level).unwrap_or(0),
        light_can_dim: t.light.as_ref().is_some_and(|l| l.can_dim),
        light_can_hold: t.light.as_ref().is_some_and(|l| l.hold.is_some()),
        light_hold_start: t.light.as_ref().and_then(|l| l.hold.as_ref()).map(|h| h.0.as_str()).unwrap_or("").into(),
        light_hold_stop: t.light.as_ref().and_then(|l| l.hold.as_ref()).map(|h| h.1.as_str()).unwrap_or("").into(),
        light_white: t.light.as_ref().and_then(|l| l.white.as_deref()).unwrap_or("").into(),
        slider: t.slider.as_str().into(),
        speeds: t.speeds,
        speed: t.speed,
        temp_min: t.temp_min,
        temp_max: t.temp_max,
        temp_step: t.temp_step,
        more: t.more as i32,
        busy: false,
        reading: t.reading(),
    }
}

fn control_item(r: view::ControlRow) -> ControlItem {
    use view::ControlKind;
    let mut item = ControlItem { entity: r.entity_id.into(), action: r.action.into(), part: r.part, ..Default::default() };
    match r.kind {
        ControlKind::Choice { options, current } => {
            item.kind = "choice".into();
            item.current = current.unwrap_or_default().into();
            item.options = model(options.iter().map(|o| ControlOption {
                value: o.as_str().into(),
                pretty: view::pretty_option(o).into(),
                ..Default::default()
            }));
        }
        ControlKind::Slider { value, min, max, step, unit } => {
            item.kind = "slider".into();
            item.value = value.unwrap_or(min) as f32;
            item.has_value = value.is_some();
            item.minimum = min as f32;
            item.maximum = max as f32;
            item.step = step as f32;
            item.unit = unit.into();
        }
        ControlKind::Toggle { on } => {
            item.kind = "toggle".into();
            item.on = on;
        }
        ControlKind::Transport { previous, play_pause, next, playing } => {
            item.kind = "transport".into();
            item.can_previous = previous;
            item.can_play_pause = play_pause;
            item.can_next = next;
            item.on = playing;
        }
        ControlKind::Warmth { warm, cool } => {
            item.kind = "warmth".into();
            item.minimum = warm as f32;
            item.maximum = cool as f32;
        }
        ControlKind::Color { whites } => {
            item.kind = "hue".into();
            if let Some((warm, cool)) = whites {
                item.minimum = warm as f32;
                item.maximum = cool as f32;
            }
        }
        ControlKind::Believed { on } => {
            item.kind = "believed".into();
            item.on = on;
        }
        ControlKind::Buttons { buttons } => {
            item.kind = "buttons".into();
            item.options = model(buttons.into_iter().map(|(id, action, label)| ControlOption {
                value: id.into(),
                pretty: label.into(),
                action: action.into(),
            }));
        }
        ControlKind::Speeds { count, current } => {
            item.kind = "speeds".into();
            item.maximum = count as f32;
            item.value = current as f32;
            item.has_value = current > 0;
        }
    }
    item
}

/// The color wheel's picture: sharp on a phone's three pixels per dot.
const WHEEL_PX: u32 = 840;

/// The colors picked last, under the wheel.
pub fn show_recent_colors(ui: &AppWindow, recent: &[colors::Color]) {
    ui.set_recent_colors(model(recent.iter().map(|c| ColorItem { hue: c.hue.into(), saturation: c.saturation.into() })));
}

/// Actions whose `value` means something; the rest send none.
fn action_takes_value(action: &str) -> bool {
    matches!(
        action,
        "set_brightness"
            | "set_temperature"
            | "set_volume"
            | "set_color"
            | "set_color_temp"
            | "set_speed"
            | "set_position"
            | "set_tilt"
            | "set_humidity"
            | "oscillate"
            | "mute"
            | "set_believed_on"
    )
}

pub fn run() -> Result<(), slint::PlatformError> {
    if let Some(dir) = prefs::config_dir() {
        applog::keep_in(dir);
    }
    let ui = AppWindow::new()?;
    let screen = Rc::new(RefCell::new(Screen::default()));

    // Worker events hop onto the UI thread. Only the Weak handle and the event
    // cross threads, which keeps this closure Send; `screen` stays on the UI
    // thread and is reached through a thread-local.
    let weak = ui.as_weak();
    let worker = Rc::new(Worker::spawn(move |event| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                SCREEN.with(|s| {
                    if let Some(screen) = s.borrow().as_ref() {
                        handle_event(&ui, &mut screen.borrow_mut(), event);
                    }
                });
            }
        });
    }));
    SCREEN.with(|s| *s.borrow_mut() = Some(screen.clone()));
    WORKER.with(|w| *w.borrow_mut() = Some(worker.clone()));
    struct ThreadLocalGuard;
    impl Drop for ThreadLocalGuard {
        fn drop(&mut self) {
            SCREEN.with(|s| *s.borrow_mut() = None);
            TALK.with(|t| *t.borrow_mut() = None);
            WORKER.with(|w| *w.borrow_mut() = None);
            TALK_START.with(|t| *t.borrow_mut() = None);
        }
    }
    let _tl_guard = ThreadLocalGuard;

    let talk = Rc::new(Talk::new());
    screen.borrow_mut().tracking_hidden = talk.prefs.borrow().tracking_hidden.clone();
    talk.show_prefs(&ui);
    TALK.with(|t| *t.borrow_mut() = Some(talk.clone()));
    let listener = Rc::new({
        let weak = ui.as_weak();
        Listener::spawn(move |event| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    with_talk(|t| t.speech_event(&ui, event));
                }
            });
        })
    });
    // Android's voice engine starts late; list its voices again now that
    // the listener is wired to hear when it's ready.
    talk.speech_event(&ui, SpeechEvent::VoicesReady);
    ui.set_has_model_download(cfg!(not(target_os = "android")));
    ui.set_debug_build(cfg!(debug_assertions));
    set_can_listen(&ui, listener.model_ready());

    // The keychain is read once per launch and written only when the login
    // changes: on macOS each keychain call can be its own permission prompt.
    let login = secrets::load();
    let stored = Rc::new(RefCell::new(login.clone()));
    ui.set_app_download(APP_DOWNLOAD.into());
    ui.set_server_url(login.as_ref().map(|l| l.url.as_str()).unwrap_or(DEFAULT_SERVER).into());
    ui.set_token(login.as_ref().map(|l| l.token.as_str()).unwrap_or("").into());
    match login {
        // Pull once on open; after that only when asked.
        Some(l) => {
            worker.send(Command::SetLogin(l));
            // The app was closed halfway through its first launch.
            let left = Some(talk.prefs.borrow()).filter(|p| p.setup_unfinished).and_then(|p| setup::after_login(&p, ON_PHONE));
            if let Some(step) = left {
                setup::show(&ui, step);
                worker.send(Command::LoadAutomations);
            }
        }
        None => setup::show(&ui, SetupStep::Connect),
    }

    ui.on_refresh({
        let (ui, worker) = (ui.as_weak(), worker.clone());
        move || {
            worker.send(Command::Load);
            if ui.upgrade().is_some_and(|ui| ui.get_page() == Page::Automations) {
                worker.send(Command::LoadAutomations);
            }
        }
    });
    // Back after a while: people move and things change meanwhile, so fetch
    // what did, once, and Home picks its view again.
    ui.on_came_back({
        let (ui, worker, screen) = (ui.as_weak(), worker.clone(), screen.clone());
        move || {
            let Some(ui) = ui.upgrade() else { return };
            if ui.get_setup() {
                return;
            }
            let mut s = screen.borrow_mut();
            s.presence_fresh = false;
            worker.send(Command::CatchUp);
            if ui.get_page() == Page::Home && !ui.get_dialog_open() {
                s.new_visit();
                s.settle(&ui, false);
                settle_soon(&ui, &s);
            }
        }
    });
    ui.on_load_automations({
        let worker = worker.clone();
        move || worker.send(Command::LoadAutomations)
    });
    // While People or Debug is open, presence refreshes on the chosen interval
    // and a 1s UI-only clock updates the "updated Xs ago" age. When both are
    // closed, both timers stop and zero network traffic happens.
    let live = Rc::new(slint::Timer::default());
    let clock = Rc::new(slint::Timer::default());
    let sync_live = {
        let (ui_w, worker, screen, live, clock, live_state) = (
            ui.as_weak(),
            worker.clone(),
            screen.clone(),
            live.clone(),
            clock.clone(),
            Rc::new(RefCell::new((false, PEOPLE_EVERY_S))),
        );
        move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let people_open = ui.get_people_open();
            let debug_open = ui.get_debug_open();
            let signals_open = ui.get_signals_open();
            let active_view = (people_open || debug_open || signals_open) && ui.get_on_screen();
            worker.ask_why(signals_open && ui.get_debug_build());
            let mut st = live_state.borrow_mut();

            if !active_view {
                live.stop();
                clock.stop();
                ui.set_live_active(false);
                st.0 = false;
                return;
            }

            if !clock.running() {
                let (ui_c, screen_c) = (ui.as_weak(), screen.clone());
                clock.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
                    let Some(ui) = ui_c.upgrade() else { return };
                    let s = screen_c.borrow();
                    ui.set_last_updated_s(s.telemetry.last_ok_ago_s(Instant::now()));
                });
            }

            // Pause and the interval belong to Room tracking, where they are set.
            let paused = ui.get_live_paused() && debug_open && !signals_open;
            let secs = if signals_open {
                SIGNALS_EVERY_S
            } else if debug_open {
                ui.get_poll_interval_s().clamp(1, 30) as u64
            } else {
                PEOPLE_EVERY_S
            };
            if paused {
                live.stop();
                ui.set_live_active(false);
                st.0 = false;
                return;
            }

            let should_restart = !st.0 || st.1 != secs || !live.running();
            if should_restart {
                if !st.0 {
                    worker.send(Command::Presence);
                }
                let worker_t = worker.clone();
                live.start(slint::TimerMode::Repeated, Duration::from_secs(secs), move || {
                    worker_t.send(Command::Presence);
                });
                st.0 = true;
                st.1 = secs;
            }
            ui.set_live_active(true);
        }
    };
    ui.on_live_changed({
        let sync = sync_live.clone();
        move || sync()
    });
    ui.on_poll_presence_now({
        let worker = worker.clone();
        move || worker.send(Command::Presence)
    });
    ui.on_set_poll_interval({
        let (ui_w, sync) = (ui.as_weak(), sync_live.clone());
        move |secs| {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_poll_interval_s(secs.clamp(1, 30));
                ui.set_live_paused(false);
            }
            sync();
        }
    });
    ui.on_clear_debug_log({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = screen.borrow_mut();
            s.telemetry.clear_events();
            s.render_presence(&ui);
        }
    });
    ui.on_set_debug_filter({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move |filter| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = screen.borrow_mut();
            s.debug_filter = filter.to_string();
            s.render_presence(&ui);
        }
    });
    ui.on_refresh_sources({
        let worker = worker.clone();
        move || worker.send(Command::RefreshSources)
    });
    ui.on_select_house({
        let (ui, screen) = (ui.as_weak(), screen.clone());
        move |index| {
            let Some(ui) = ui.upgrade() else { return };
            let mut s = screen.borrow_mut();
            s.house = s.home.as_ref().and_then(|h| h.houses.get(index as usize)).map(|h| h.id);
            s.room = None;
            s.picked(&ui);
            s.render(&ui);
        }
    });
    ui.on_select_room({
        let (ui, screen) = (ui.as_weak(), screen.clone());
        move |id| {
            let Some(ui) = ui.upgrade() else { return };
            let mut s = screen.borrow_mut();
            s.room = Some(id as i64);
            s.picked(&ui);
            ui.set_all_rooms(false);
            s.render(&ui);
        }
    });
    ui.on_open_new_automation({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move |tpl| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = screen.borrow_mut();
            let Some(home) = s.home.clone() else { return };
            let (presence_people, ha_people) = s
                .automations
                .as_ref()
                .map(|r| (r.presence_people.clone(), r.ha_people.clone()))
                .unwrap_or_default();
            let spec = view::automation_template(&tpl, &home, &presence_people, &ha_people, &ui.get_person_name());
            s.open_automation_editor(&ui, None, spec);
        }
    });
    ui.on_apply_automation_template({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move |tpl| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = screen.borrow_mut();
            let Some(home) = s.home.clone() else { return };
            let (presence_people, ha_people) = s
                .automations
                .as_ref()
                .map(|r| (r.presence_people.clone(), r.ha_people.clone()))
                .unwrap_or_default();
            let spec = view::automation_template(&tpl, &home, &presence_people, &ha_people, &ui.get_person_name());
            s.open_automation_editor(&ui, None, spec);
        }
    });
    ui.on_open_edit_automation({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move |id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = screen.borrow_mut();
            let found = s
                .automations
                .as_ref()
                .and_then(|r| r.automations.iter().find(|a| a.id == id.as_str()))
                .and_then(|a| a.spec.clone().map(|spec| (a.id.clone(), spec)));
            if let Some((aid, spec)) = found {
                s.open_automation_editor(&ui, Some(aid), spec);
            }
        }
    });
    ui.on_auto_add_condition({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = screen.borrow_mut();
            let cond = match ui.get_auto_cond_kind_index() {
                0 => AutomationCondition::AfterSunset,
                1 => AutomationCondition::BeforeSunset,
                2 => AutomationCondition::TimeWindow {
                    after: ui.get_auto_cond_after().trim().to_string(),
                    before: ui.get_auto_cond_before().trim().to_string(),
                },
                3 => {
                    let Some(room) = s.draft.room_names.get(ui.get_auto_cond_room_index().max(0) as usize).cloned() else {
                        return;
                    };
                    AutomationCondition::RoomEmpty { room }
                }
                4 => {
                    let Some(room) = s.draft.room_names.get(ui.get_auto_cond_room_index().max(0) as usize).cloned() else {
                        return;
                    };
                    AutomationCondition::RoomOccupied { room }
                }
                _ => {
                    let Some(t) = s.draft.state_targets.get(ui.get_auto_cond_state_target_index().max(0) as usize) else {
                        return;
                    };
                    let state = ui.get_auto_cond_state_value().trim().to_string();
                    if state.is_empty() {
                        ui.set_auto_editor_error("Enter a device state (e.g. on or off).".into());
                        return;
                    }
                    AutomationCondition::DeviceIs { device_id: t.device_id, entity_id: t.entity_id.clone(), state }
                }
            };
            ui.set_auto_editor_error("".into());
            s.draft.conditions.push(cond);
            s.sync_draft_lists(&ui);
        }
    });
    ui.on_auto_remove_condition({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = screen.borrow_mut();
            let i = idx.max(0) as usize;
            if i < s.draft.conditions.len() {
                s.draft.conditions.remove(i);
                s.sync_draft_lists(&ui);
            }
        }
    });
    ui.on_auto_action_target_changed({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            screen.borrow_mut().sync_action_choices(&ui, idx.max(0) as usize);
        }
    });
    ui.on_auto_action_choice_changed({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = screen.borrow();
            let needs_val = s
                .draft
                .action_choices
                .get(idx.max(0) as usize)
                .is_some_and(|act| action_needs_value(act));
            ui.set_auto_action_needs_value(needs_val);
        }
    });
    ui.on_auto_add_action({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = screen.borrow_mut();
            let action = if ui.get_auto_action_is_delay() {
                let secs: u32 = match ui.get_auto_action_delay_s().trim().parse() {
                    Ok(v) if v > 0 && v <= 86_400 => v,
                    _ => {
                        ui.set_auto_editor_error("Enter a wait time between 1 and 86400 seconds.".into());
                        return;
                    }
                };
                AutomationAction::Delay { seconds: secs }
            } else {
                let Some(t) = s.draft.action_targets.get(ui.get_auto_action_target_index().max(0) as usize).cloned() else {
                    return;
                };
                let Some(act) = s.draft.action_choices.get(ui.get_auto_action_choice_index().max(0) as usize).cloned() else {
                    return;
                };
                let value = if action_needs_value(&act) {
                    match ui.get_auto_action_value().trim().parse::<f64>() {
                        Ok(v) => Some(v),
                        Err(_) => {
                            ui.set_auto_editor_error("Enter a numeric value for this action.".into());
                            return;
                        }
                    }
                } else {
                    None
                };
                AutomationAction::DeviceAction { device_id: t.device_id, entity_id: t.entity_id, action: act, value }
            };
            ui.set_auto_editor_error("".into());
            s.draft.actions.push(action);
            s.sync_draft_lists(&ui);
        }
    });
    ui.on_auto_remove_action({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = screen.borrow_mut();
            let i = idx.max(0) as usize;
            if i < s.draft.actions.len() {
                s.draft.actions.remove(i);
                s.sync_draft_lists(&ui);
            }
        }
    });
    ui.on_save_automation({
        let (ui_w, screen, worker) = (ui.as_weak(), screen.clone(), worker.clone());
        move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = screen.borrow();
            match s.build_draft_spec(&ui) {
                Ok(spec) => {
                    ui.set_auto_editor_error("".into());
                    worker.send(Command::SaveAutomation { id: s.draft.editing_id.clone(), spec });
                }
                Err(msg) => ui.set_auto_editor_error(msg.into()),
            }
        }
    });
    ui.on_delete_automation({
        let worker = worker.clone();
        move |id| worker.send(Command::DeleteAutomation { id: id.to_string() })
    });
    ui.on_toggle_automation({
        let worker = worker.clone();
        move |id, enabled| worker.send(Command::SetAutomationEnabled { id: id.to_string(), enabled })
    });
    ui.on_set_off_after({
        let worker = worker.clone();
        move |rule, minutes| worker.send(Command::SetOffAfter { rule: rule.to_string(), minutes: minutes.max(0) as u32 })
    });
    ui.on_set_room_rule({
        let worker = worker.clone();
        move |rule, room, enabled| worker.send(Command::SetRoomRule { room: room as i64, rule: rule.to_string(), enabled })
    });
    ui.on_set_lights_at_sunset({
        let worker = worker.clone();
        move |room, on| worker.send(Command::SetLightsAtSunset { room: room as i64, on })
    });
    ui.on_set_tv_welcome({
        let worker = worker.clone();
        move |room, on| worker.send(Command::SetTvWelcome { room: room as i64, on })
    });
    ui.on_set_light_follows({
        let worker = worker.clone();
        move |device, follows| worker.send(Command::SetLightFollows { device: device as i64, follows })
    });
    ui.on_run_automation({
        let worker = worker.clone();
        move |id| worker.send(Command::RunAutomation { id: id.to_string() })
    });
    ui.on_go_home({
        let (ui, screen) = (ui.as_weak(), screen.clone());
        move || {
            let Some(ui) = ui.upgrade() else { return };
            let mut s = screen.borrow_mut();
            s.new_visit();
            if s.settle(&ui, true) {
                s.render(&ui);
            }
        }
    });
    let act = {
        let (ui, screen, worker) = (ui.as_weak(), screen.clone(), worker.clone());
        move |target: Target, req: ActionRequest| {
            if let Some(ui) = ui.upgrade() {
                screen.borrow_mut().ask(&ui, target, req.clone());
            }
            worker.send(Command::Action { target, req });
        }
    };
    ui.on_device_action({
        let act = act.clone();
        move |device, entity, action, value| {
            let value = action_takes_value(&action).then_some(value as f64);
            let entity_id = (!entity.is_empty()).then(|| entity.to_string());
            act(Target::Device(device as i64), ActionRequest { action: action.to_string(), value, entity_id, ..Default::default() });
        }
    });
    ui.on_room_lights({
        let act = act.clone();
        move |room, action, value| {
            let value = action_takes_value(&action).then_some(value as f64);
            act(Target::Room(room as i64), ActionRequest { action: action.to_string(), value, ..Default::default() });
        }
    });
    ui.on_open_colors({
        let (ui, screen) = (ui.as_weak(), screen.clone());
        move |device, entity| {
            let Some(ui) = ui.upgrade() else { return };
            screen.borrow().open_colors(&ui, device as i64, &entity);
        }
    });
    ui.on_pick_color({
        let (ui, act, talk) = (ui.as_weak(), act.clone(), talk.clone());
        move |c| {
            let Some(ui) = ui.upgrade() else { return };
            let color = colors::Color::new(c.hue as f64, c.saturation as f64);
            let entity = ui.get_color_entity();
            act(
                Target::Device(ui.get_color_device() as i64),
                ActionRequest {
                    action: "set_color".into(),
                    value: Some(color.hue.into()),
                    saturation: Some(color.saturation.into()),
                    entity_id: (!entity.is_empty()).then(|| entity.to_string()),
                    ..Default::default()
                },
            );
            talk.remember_color(&ui, color);
        }
    });
    ui.on_send_message({
        let (ui, screen, act) = (ui.as_weak(), screen.clone(), act.clone());
        move |device, text| {
            let Some(ui) = ui.upgrade() else { return };
            let entity_id = screen.borrow().screen_of(device as i64);
            let text = text.trim();
            if text.is_empty() || entity_id.is_none() {
                return;
            }
            ui.set_menu_message_state(1);
            act(
                Target::Device(device as i64),
                ActionRequest { action: view::SHOW_MESSAGE.into(), option: Some(text.into()), entity_id, ..Default::default() },
            );
        }
    });
    ui.on_device_control({
        move |device, entity, action, value, option| {
            let value = action_takes_value(&action).then_some(value as f64);
            let entity_id = (!entity.is_empty()).then(|| entity.to_string());
            let option = (!option.is_empty()).then(|| option.to_string());
            act(Target::Device(device as i64), ActionRequest { action: action.to_string(), value, entity_id, option, ..Default::default() });
        }
    });
    ui.on_load_log({
        let ui = ui.as_weak();
        move || {
            if let Some(ui) = ui.upgrade() {
                show_log(&ui, &applog::lines(ui.get_log_everything()), applog::now_ms());
            }
        }
    });
    ui.on_clear_log({
        let ui = ui.as_weak();
        move || {
            applog::clear();
            if let Some(ui) = ui.upgrade() {
                ui.invoke_load_log();
            }
        }
    });
    ui.on_log_text({
        let ui = ui.as_weak();
        move || ui.upgrade().map(|ui| applog::as_text(&applog::lines(ui.get_log_everything())).into()).unwrap_or_default()
    });
    ui.on_dismiss_error({
        let ui = ui.as_weak();
        move || {
            if let Some(ui) = ui.upgrade() {
                ui.set_error_code("".into());
            }
        }
    });
    ui.on_open_menu({
        let (ui, screen) = (ui.as_weak(), screen.clone());
        move |id| {
            let Some(ui) = ui.upgrade() else { return };
            screen.borrow().open_menu(&ui, id as i64);
        }
    });
    ui.on_use_route({
        let worker = worker.clone();
        move |id, entity| {
            let patch = DevicePatch { preferred_entity: Some(entity.to_string()), ..Default::default() };
            worker.send(Command::Patch { device: id as i64, patch });
        }
    });
    ui.on_set_hidden({
        let (ui, worker) = (ui.as_weak(), worker.clone());
        move |id, hidden| {
            if let Some(ui) = ui.upgrade() {
                ui.set_menu_open(false);
            }
            worker.send(Command::Patch { device: id as i64, patch: DevicePatch { hidden: Some(hidden), ..Default::default() } });
        }
    });
    ui.on_rename({
        let worker = worker.clone();
        move |id, name| {
            let name = name.trim().to_string();
            // An empty name goes back to the source's name.
            let patch = DevicePatch { name: Some((!name.is_empty()).then_some(name)), ..Default::default() };
            worker.send(Command::Patch { device: id as i64, patch });
        }
    });
    ui.on_move_device({
        let (ui, worker) = (ui.as_weak(), worker.clone());
        move |device, room| {
            if let Some(ui) = ui.upgrade() {
                ui.set_menu_open(false);
            }
            // The server writes the move back to the device's sources.
            let patch = DevicePatch { room_id: Some(Some(room as i64)), ..Default::default() };
            worker.send(Command::Patch { device: device as i64, patch });
        }
    });
    ui.on_open_room_menu({
        let (ui, worker, screen) = (ui.as_weak(), worker.clone(), screen.clone());
        move |id| {
            let Some(ui) = ui.upgrade() else { return };
            screen.borrow().open_room_menu(&ui, id as i64);
            // For its "Lights follow people" switches.
            worker.send(Command::LoadAutomations);
            // For when its scanner last reported, once as it opens.
            worker.send(Command::Presence);
        }
    });
    ui.on_rename_room({
        let worker = worker.clone();
        move |id, name| {
            let name = name.trim().to_string();
            // An empty name goes back to the source's name.
            let patch = RoomPatch { name: Some((!name.is_empty()).then_some(name)), ..Default::default() };
            worker.send(Command::PatchRoom { room: id as i64, patch });
        }
    });
    ui.on_merge_room({
        let (ui, worker, screen) = (ui.as_weak(), worker.clone(), screen.clone());
        move |into, from| {
            // Show the room that stays once the merge reloads the home.
            if let Some(ui) = ui.upgrade() {
                let mut s = screen.borrow_mut();
                s.room = Some(into as i64);
                s.picked(&ui);
                ui.set_room_menu_merge_into(0);
                ui.set_room_menu_open(false);
            }
            worker.send(Command::MergeRoom { into: into as i64, from: from as i64 });
        }
    });
    ui.on_set_room_floor({
        let worker = worker.clone();
        move |room, floor| {
            let patch = RoomPatch { floor_id: Some((floor != 0).then_some(floor as i64)), ..Default::default() };
            worker.send(Command::PatchRoom { room: room as i64, patch });
        }
    });
    ui.on_place_floor({
        let (worker, screen) = (worker.clone(), screen.clone());
        move |floor, row| {
            let levels = screen
                .borrow()
                .home
                .as_ref()
                .map(|h| view::place_floor(h, floor as i64, row.max(0) as usize))
                .unwrap_or_default();
            if !levels.is_empty() {
                worker.send(Command::SetLevels(levels));
            }
        }
    });
    ui.on_add_floor({
        let (ui, worker, screen) = (ui.as_weak(), worker.clone(), screen.clone());
        move |room, name| {
            let name = name.trim().to_string();
            let room = (room != 0).then_some(room as i64);
            let house = {
                let s = screen.borrow();
                s.home.as_ref().and_then(|h| match room {
                    Some(id) => h.rooms.iter().find(|r| r.id == id).map(|r| r.house_id),
                    None => s.house,
                })
            };
            let (Some(house), false) = (house, name.is_empty()) else { return };
            if let Some(ui) = ui.upgrade() {
                ui.set_room_menu_new_floor("".into());
            }
            worker.send(Command::AddFloor { name, house, room });
        }
    });
    ui.on_save_floor_height({
        let (ui, worker) = (ui.as_weak(), worker.clone());
        move |floor, text| {
            let Some(ui) = ui.upgrade() else { return };
            match view::parse_height(&text) {
                Ok(height) => {
                    ui.set_height_note(match height {
                        Some(h) => format!("Saved {} m.", view::height_text(h)),
                        None => "Cleared: this flight counts as 2.8 m.".to_string(),
                    }
                    .into());
                    worker.send(Command::SetFloorHeight { floor: floor as i64, height });
                }
                Err(view::BadHeight) => ui.set_height_note("Type the height in metres, between 1 and 10.".into()),
            }
        }
    });
    wire_measure(&ui, &worker);
    ui.on_set_presence_room({
        let worker = worker.clone();
        move |beacon, room| worker.send(Command::SetPresenceRoom { beacon: beacon.to_string(), room: room.to_string() })
    });
    ui.on_put_me_in({
        let (ui, screen, worker) = (ui.as_weak(), screen.clone(), worker.clone());
        move |room| {
            let Some(ui) = ui.upgrade() else { return };
            let beacon = screen.borrow_mut().put_me_in(&ui, &room);
            if let Some(beacon) = beacon {
                worker.send(Command::SetPresenceRoom { beacon, room: room.to_string() });
            }
        }
    });
    ui.on_dismiss_scanner({
        let worker = worker.clone();
        move |room| worker.send(Command::DismissScanner { room: room.to_string() })
    });
    ui.on_set_scanner_light({
        let worker = worker.clone();
        move |room, on| worker.send(Command::SetScannerLed { room: room.to_string(), on })
    });
    ui.on_edge_opened({
        let (ui_w, screen) = (ui.as_weak(), screen.clone());
        move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = screen.borrow_mut();
            s.edge_trail.clear();
            s.render_edges(&ui, ui.get_room_menu_room() as i64);
        }
    });
    ui.on_edge_placed({
        let (ui_w, worker, screen) = (ui.as_weak(), worker.clone(), screen.clone());
        move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = screen.borrow();
            let beacon = s.presence.as_ref().and_then(|p| view::phone_of(p, &ui.get_person_name())).map(|p| p.beacon.clone());
            if let Some((beacon, edge)) = beacon.zip(s.edge_wanted(&ui)) {
                worker.send(Command::TryEdge(EdgeTry { beacon, edge }));
            }
        }
    });
    ui.on_save_edge({
        let (ui_w, worker, screen) = (ui.as_weak(), worker.clone(), screen.clone());
        move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = screen.borrow();
            if let Some(edge) = s.edge_wanted(&ui) {
                worker.send(Command::SetEdge(edge));
                drop(s);
                // The bars again, as "saved" is this one now.
                ui.invoke_edge_placed();
            }
        }
    });
    ui.on_mark_presence({
        let (ui_w, worker, screen) = (ui.as_weak(), worker.clone(), screen.clone());
        move |room| {
            let Some(ui) = ui_w.upgrade() else { return };
            let beacon = screen.borrow().presence.as_ref().and_then(|p| view::phone_of(p, &ui.get_person_name())).map(|p| p.beacon.clone());
            ui.set_mark_state(if beacon.is_some() { "listening" } else { "logged" }.into());
            ui.set_mark_room(room.clone());
            worker.send(Command::MarkPresence { room: room.to_string(), beacon });
        }
    });
    ui.on_unmark_presence({
        let worker = worker.clone();
        move |room| worker.send(Command::UnmarkPresence { room: room.to_string() })
    });
    ui.on_forget_person({
        let worker = worker.clone();
        move |beacon| worker.send(Command::ForgetPerson { beacon: beacon.to_string() })
    });
    ui.on_rename_person({
        let worker = worker.clone();
        move |beacon, name| worker.send(Command::RenamePerson { beacon: beacon.to_string(), name: name.trim().to_string() })
    });
    ui.on_ask_home({
        let (worker, ui_w) = (worker.clone(), ui.as_weak());
        move |name| {
            let Some(ui) = ui_w.upgrade() else { return };
            ui.set_home_away(HomeAwayItem { name: name.clone(), state: "loading".into(), ..Default::default() });
            worker.send(Command::AskHome { name: name.to_string() });
        }
    });
    ui.on_pick_phone({
        let worker = worker.clone();
        move |name, phone| {
            let phone = Some(phone.to_string()).filter(|p| !p.is_empty());
            worker.send(Command::PickPhone { name: name.to_string(), phone });
        }
    });
    ui.on_merge({
        let worker = worker.clone();
        move |into, from| worker.send(Command::Merge { into: into as i64, from: from as i64 })
    });
    ui.on_dismiss({
        let worker = worker.clone();
        move |a, b| worker.send(Command::Dismiss { a: a as i64, b: b as i64 })
    });
    ui.on_reset_answers({
        let worker = worker.clone();
        move || worker.send(Command::ForgetDismissed)
    });
    // Push-to-talk. Listening and the server call run off the UI thread;
    // only their results come back here.
    let start_talk = {
        let (ui_w, listener, screen, talk) = (ui.as_weak(), listener.clone(), screen.clone(), talk.clone());
        move || {
            let Some(ui) = ui_w.upgrade() else { return };
            if ui.get_voice_phase() != "idle" || !ui.get_can_listen() {
                return;
            }
            talk.speaker.borrow_mut().stop();
            talk.cancelled.set(false);
            ui.set_voice_phase("listening".into());
            ui.set_voice_partial("".into());
            ui.set_voice_level(0.0);
            listener.listen(screen.borrow().home.as_ref().map(voice_prompt).unwrap_or_default());
        }
    };
    ui.on_talk({
        let start = start_talk.clone();
        move || start()
    });
    ui.on_stop_talk({
        let listener = listener.clone();
        move || listener.stop()
    });
    ui.on_cancel_talk({
        let listener = listener.clone();
        move || {
            with_talk(|t| t.cancelled.set(true));
            listener.stop();
        }
    });
    ui.on_send_voice_text({
        let (ui_w, worker) = (ui.as_weak(), worker.clone());
        move |text| {
            if let Some(ui) = ui_w.upgrade() {
                with_talk(|t| t.send(&ui, &worker, text.trim(), false));
            }
        }
    });
    ui.on_voice_retry({
        let (ui_w, worker) = (ui.as_weak(), worker.clone());
        move |text| {
            if let Some(ui) = ui_w.upgrade() {
                with_talk(|t| t.send(&ui, &worker, text.trim(), true));
            }
        }
    });
    let prefs_timer = Rc::new(slint::Timer::default());
    let prefs_dirty = Rc::new(RefCell::new(false));
    let flush_prefs = {
        let (ui_w, talk, prefs_timer, prefs_dirty) =
            (ui.as_weak(), talk.clone(), prefs_timer.clone(), prefs_dirty.clone());
        move || {
            prefs_timer.stop();
            if *prefs_dirty.borrow() {
                *prefs_dirty.borrow_mut() = false;
                if let Some(ui) = ui_w.upgrade() {
                    talk.save_prefs(&ui);
                }
            }
        }
    };
    ui.on_prefs_changed({
        let (ui_w, talk, prefs_timer, prefs_dirty) =
            (ui.as_weak(), talk.clone(), prefs_timer.clone(), prefs_dirty.clone());
        move || {
            prefs_timer.stop();
            *prefs_dirty.borrow_mut() = false;
            if let Some(ui) = ui_w.upgrade() {
                talk.save_prefs(&ui);
            }
        }
    });
    ui.on_prefs_text_changed({
        let (ui_w, talk, prefs_timer, prefs_dirty) =
            (ui.as_weak(), talk.clone(), prefs_timer.clone(), prefs_dirty.clone());
        move || {
            *prefs_dirty.borrow_mut() = true;
            let (ui_w, talk, prefs_dirty) = (ui_w.clone(), talk.clone(), prefs_dirty.clone());
            prefs_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(400), move || {
                *prefs_dirty.borrow_mut() = false;
                if let Some(ui) = ui_w.upgrade() {
                    talk.save_prefs(&ui);
                }
            });
        }
    });
    ui.on_show_tracking_room({
        let (ui_w, talk, screen) = (ui.as_weak(), talk.clone(), screen.clone());
        move |room, show| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = screen.borrow_mut();
            s.show_tracking_room(&ui, &room, show);
            talk.hide_tracking_rooms(&ui, &s.tracking_hidden);
        }
    });
    ui.on_settings_closed({
        let (ui, flush_prefs) = (ui.as_weak(), flush_prefs.clone());
        move || {
            flush_prefs();
            if let Some(ui) = ui.upgrade() {
                ui.set_add_code("".into());
                ui.set_invite_state("".into());
            }
        }
    });
    ui.on_test_voice({
        let talk = talk.clone();
        move || talk.say("This is how replies will sound.", true)
    });
    ui.on_download_model({
        let (ui_w, listener) = (ui.as_weak(), listener.clone());
        move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_model_downloading(true);
                ui.set_model_done_mb(0);
            }
            listener.download_model();
        }
    });

    let trying: Rc<RefCell<Option<Login>>> = Rc::default();
    let finish_setup = {
        let (ui, talk, screen) = (ui.as_weak(), talk.clone(), screen.clone());
        move || {
            let Some(ui) = ui.upgrade() else { return };
            talk.set_setup_unfinished(&ui, false);
            ui.set_setup(false);
            ui.set_page(Page::Home);
            let mut s = screen.borrow_mut();
            s.new_visit();
            s.settle(&ui, false);
            settle_soon(&ui, &s);
            s.render(&ui);
        }
    };
    ui.on_setup_connected({
        let (ui, worker, stored, trying) = (ui.as_weak(), worker.clone(), stored.clone(), trying.clone());
        let (talk, finish) = (talk.clone(), finish_setup.clone());
        move || {
            let Some(ui) = ui.upgrade() else { return };
            let next = setup::after_login(&talk.prefs.borrow(), ON_PHONE);
            if next == Some(SetupStep::Name) {
                // On by default, but nobody was asked yet. Saved before the
                // login, or Android would ask for its permissions right then.
                if ON_PHONE {
                    ui.set_ble_beacon(false);
                }
                talk.set_setup_unfinished(&ui, true);
            }
            if let Some(login) = trying.borrow_mut().take().filter(|l| stored.borrow().as_ref() != Some(l)) {
                match secrets::save(&login) {
                    Ok(()) => *stored.borrow_mut() = Some(login),
                    Err(e) => {
                        ui.set_error_detail(e.into());
                        ui.set_error_code("save_failed".into());
                    }
                }
            }
            match next {
                Some(step) => {
                    ui.set_setup_step(step);
                    // Its answer has the names to pick from.
                    worker.send(Command::LoadAutomations);
                }
                None => finish(),
            }
        }
    });
    ui.on_joined({
        let (ui, worker, trying, screen) = (ui.as_weak(), worker.clone(), trying.clone(), screen.clone());
        move |url, token| {
            let Some(ui) = ui.upgrade() else { return };
            if !ui.get_setup() {
                ui.invoke_save_settings(url, token);
                return;
            }
            // The code is used up, so this is kept at once.
            ui.set_server_url(url.clone());
            ui.set_token(token.clone());
            {
                let mut s = screen.borrow_mut();
                s.presence_fresh = false;
                s.new_visit();
            }
            let login = Login { url: url.to_string(), token: token.to_string() };
            *trying.borrow_mut() = Some(login.clone());
            worker.send(Command::SetLogin(login));
            ui.invoke_setup_connected();
        }
    });
    // Who the code being made is for: nobody in particular, or an invite to
    // this number (empty on a desktop).
    let invite_to: Rc<RefCell<Option<String>>> = Rc::default();
    let code_timer = slint::Timer::default();
    ui.on_code_made({
        let (ui_w, invite_to) = (ui.as_weak(), invite_to.clone());
        move |valid_s| {
            if let Some((ui, number)) = ui_w.upgrade().zip(invite_to.borrow_mut().take()) {
                hand_over_invite(&ui, &number);
            }
            let ui_w = ui_w.clone();
            code_timer.start(slint::TimerMode::SingleShot, Duration::from_secs(valid_s.max(0) as u64), move || {
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_add_code("".into());
                    ui.set_invite_state("".into());
                }
            });
        }
    });
    ui.on_make_code({
        let (ui, worker, invite_to) = (ui.as_weak(), worker.clone(), invite_to.clone());
        move || {
            if let Some(ui) = ui.upgrade() {
                ui.set_invite_state("".into());
            }
            *invite_to.borrow_mut() = None;
            worker.send(Command::MakeCode);
        }
    });
    ui.on_invite({
        let (ui, worker) = (ui.as_weak(), worker.clone());
        move |number| {
            let Some(ui) = ui.upgrade() else { return };
            let number = if ON_PHONE { setup::phone_number(&number) } else { Some(String::new()) };
            ui.set_invite_state(if number.is_some() { "" } else { "bad_number" }.into());
            if number.is_some() {
                *invite_to.borrow_mut() = number;
                worker.send(Command::MakeCode);
            }
        }
    });
    let opened: Rc<RefCell<Option<(String, String)>>> = Rc::default();
    ui.on_open_invite({
        let (ui, opened) = (ui.as_weak(), opened.clone());
        move |link| {
            let Some(ui) = ui.upgrade() else { return };
            let Some((server, code)) = setup::opened_invite(&link) else {
                log::warn!("an invite that can't be read");
                return;
            };
            if ui.get_setup() && ui.get_setup_step() == SetupStep::Connect {
                ui.set_error_code("".into());
                ui.set_server_url(server.into());
                ui.set_token(setup::shown_code(&code).into());
                ui.set_invited(true);
            } else {
                ui.set_invite_server(server.as_str().into());
                *opened.borrow_mut() = Some((server, code));
                ui.set_invite_open(true);
            }
        }
    });
    ui.on_accept_invite({
        let (ui, worker) = (ui.as_weak(), worker.clone());
        move || {
            let Some(ui) = ui.upgrade() else { return };
            ui.set_invite_open(false);
            // The login in use stays until the server gives a new one.
            if let Some((url, code)) = opened.borrow_mut().take() {
                worker.send(Command::Join { url, code });
            }
        }
    });
    ui.on_setup_name_done({
        let (ui, talk, finish) = (ui.as_weak(), talk.clone(), finish_setup.clone());
        move || {
            let Some(ui) = ui.upgrade() else { return };
            let name = ui.get_person_name().trim().to_string();
            ui.set_person_name(name.as_str().into());
            if name.is_empty() {
                return;
            }
            talk.save_prefs(&ui);
            match setup::after_name(ON_PHONE) {
                Some(step) => ui.set_setup_step(step),
                None => finish(),
            }
        }
    });
    ui.on_setup_rooms({
        let (ui, talk) = (ui.as_weak(), talk.clone());
        move |on| {
            let Some(ui) = ui.upgrade() else { return };
            ui.set_ble_beacon(on);
            talk.save_prefs(&ui);
            ui.set_setup_step(SetupStep::Home);
        }
    });
    ui.on_setup_home({
        let (ui, talk) = (ui.as_weak(), talk.clone());
        move |on| {
            let Some(ui) = ui.upgrade() else { return };
            ui.set_home_watch(on);
            talk.save_prefs(&ui);
            finish_setup();
        }
    });
    ui.on_pick_car(|| {
        #[cfg(target_os = "android")]
        android::pick_car();
    });
    ui.on_save_settings({
        let (ui, worker, stored, screen, trying) = (ui.as_weak(), worker.clone(), stored.clone(), screen.clone(), trying.clone());
        move |url, token| {
            let Some(ui) = ui.upgrade() else { return };
            let login = Login { url: url.trim().to_string(), token: token.trim().to_string() };
            ui.set_server_url(login.url.as_str().into());
            ui.set_token(login.token.as_str().into());
            ui.set_error_code("".into());
            if let Some(code) = join_code(&login.token) {
                // The login it is traded for comes back through `joined`.
                worker.send(Command::Join { url: login.url, code });
                return;
            }
            if ui.get_setup() {
                // Saved once the server accepts it (`setup_connected`).
                screen.borrow_mut().new_visit();
                *trying.borrow_mut() = Some(login.clone());
                worker.send(Command::SetLogin(login));
                return;
            }
            if !login.token.is_empty() && stored.borrow().as_ref() != Some(&login) {
                if let Err(e) = secrets::save(&login) {
                    ui.set_error_detail(e.into());
                    ui.set_error_code("save_failed".into());
                } else {
                    *stored.borrow_mut() = Some(login.clone());
                }
            }
            let mut s = screen.borrow_mut();
            s.close_settings_on_home = true;
            // Maybe another server: what the last one said doesn't count.
            s.presence_fresh = false;
            s.new_visit();
            worker.send(Command::SetLogin(login));
        }
    });

    // Opened from the home screen widget, or "Listen when the app opens":
    // start listening once the window is up.
    #[cfg(target_os = "android")]
    let from_widget = android::take_listen_request();
    #[cfg(not(target_os = "android"))]
    let from_widget = false;
    // Opened by an invite's link, now or while it is running.
    #[cfg(target_os = "android")]
    {
        if let Some(link) = android::take_invite() {
            ui.invoke_open_invite(link.into());
        }
        let ui_w = ui.as_weak();
        android::set_invite_sink(Box::new(move |link| {
            let _ = ui_w.upgrade_in_event_loop(move |ui| ui.invoke_open_invite(link.into()));
        }));
    }
    if (from_widget || talk.prefs.borrow().listen_on_open) && !ui.get_invite_open() && ui.get_can_listen() && !ui.get_setup() {
        ui.set_page(Page::Talk);
        let start = start_talk.clone();
        slint::Timer::single_shot(Duration::from_millis(300), start);
    }
    // A widget tap while the app is open.
    #[cfg(target_os = "android")]
    {
        let (ui_w, start) = (ui.as_weak(), start_talk.clone());
        TALK_START.with(|t| {
            *t.borrow_mut() = Some(Rc::new(move || {
                if let Some(ui) = ui_w.upgrade() {
                    if ui.get_setup() {
                        return;
                    }
                    ui.set_page(Page::Talk);
                }
                start();
            }))
        });
        android::set_listen_sink(Box::new(|| {
            let _ = slint::invoke_from_event_loop(|| {
                if let Some(f) = TALK_START.with(|t| t.borrow().clone()) {
                    f();
                }
            });
        }));
        // The phone heard its room changed: fetch who is where, once.
        let ui_w = ui.as_weak();
        android::set_room_sink(Box::new(move || {
            let _ = ui_w.upgrade_in_event_loop(|ui| ui.invoke_poll_presence_now());
        }));
        let ui_w = ui.as_weak();
        android::set_phone_sink(Box::new(move || {
            let _ = ui_w.upgrade_in_event_loop(|ui| {
                ui.set_phone_status(android::presence_status().into());
                ui.set_car_name(android::car_name().into());
            });
        }));
        let ui_w = ui.as_weak();
        android::set_shown_sink(Box::new(move |away| {
            let _ = ui_w.upgrade_in_event_loop(move |ui| {
                // Nothing refreshes by itself while nobody can see it.
                ui.set_on_screen(away.is_some());
                ui.invoke_live_changed();
                let returning_long = away.is_some_and(|d| d >= NEW_VISIT_AFTER);
                // Setup doesn't catch up when it comes back, from Android's
                // permission pages for instance, so it follows right away.
                let catches_up = returning_long && !ui.get_setup();
                WORKER.with(|w| {
                    if let Some(w) = w.borrow().as_ref() {
                        // CatchUp will start following right after, avoiding a duplicate long-poll.
                        w.set_on_screen_follow(away.is_some(), !catches_up);
                    }
                });
                if returning_long {
                    ui.invoke_came_back();
                }
            });
        }));
    }
    ui.on_set_gate({
        let worker = worker.clone();
        move |open| worker.send(Command::Gate(Some(open)))
    });
    ui.on_settings_shown({
        let ui_w = ui.as_weak();
        let worker = worker.clone();
        move || {
            worker.send(Command::Gate(None));
            #[cfg(target_os = "android")]
            if let Some(ui) = ui_w.upgrade() {
                ui.set_phone_status(android::presence_status().into());
                ui.set_car_name(android::car_name().into());
            }
            #[cfg(not(target_os = "android"))]
            let _ = &ui_w;
        }
    });

    #[cfg(target_os = "macos")]
    dock::set_icon_after_launch();

    let res = ui.run();
    flush_prefs();
    res
}

/// Push-to-talk state that lives on the UI thread: settings, the system
/// voice, and the conversation.
struct Talk {
    prefs: RefCell<Prefs>,
    speaker: RefCell<Speaker>,
    voices: RefCell<Vec<VoiceChoice>>,
    exchanges: Rc<VecModel<ExchangeItem>>,
    /// The person left the Talk page while it was listening.
    cancelled: Cell<bool>,
}

impl Talk {
    fn new() -> Self {
        let speaker = Speaker::new();
        let voices = speaker.voices();
        Talk {
            prefs: RefCell::new(Prefs::load()),
            speaker: RefCell::new(speaker),
            voices: RefCell::new(voices),
            exchanges: Rc::new(VecModel::default()),
            cancelled: Cell::new(false),
        }
    }

    fn show_prefs(&self, ui: &AppWindow) {
        let p = self.prefs.borrow();
        ui.set_person_name(p.person_name.as_str().into());
        ui.set_speak_replies(p.speak_replies);
        ui.set_listen_on_open(p.listen_on_open);
        ui.set_reply_volume(p.reply_volume as f32);
        ui.set_ble_beacon(p.ble_beacon);
        ui.set_ble_fast(p.ble_fast);
        ui.set_room_alerts(p.room_alerts);
        ui.set_home_watch(p.home_watch);
        ui.set_home_ssid(p.home_ssid.as_str().into());
        show_recent_colors(ui, &p.recent_colors);
        ui.set_is_android(cfg!(target_os = "android"));
        ui.set_can_measure_height(altimeter::available());
        ui.set_speech_out(self.speaker.borrow().available());
        drop(p);
        self.show_voices(ui);
        ui.set_model_size_mb(MODEL_MB as i32);
        ui.set_exchanges(ModelRc::from(self.exchanges.clone()));
    }

    /// Remember whether the first launch has steps left, with everything else
    /// in a single atomic save so stale defaults never trigger Android prompts.
    fn set_setup_unfinished(&self, ui: &AppWindow, unfinished: bool) {
        self.save_prefs_with(ui, Some(unfinished));
    }

    fn show_voices(&self, ui: &AppWindow) {
        let voices = self.voices.borrow();
        let names = std::iter::once(SharedString::from("System default")).chain(voices.iter().map(|v| v.label.as_str().into()));
        ui.set_voice_names(model(names));
        let current = self.prefs.borrow().voice.clone();
        let index = voices.iter().position(|v| v.id == current).map(|i| i + 1).unwrap_or(0);
        ui.set_voice_index(index as i32);
    }

    fn save_prefs(&self, ui: &AppWindow) {
        self.save_prefs_with(ui, None);
    }

    fn save_prefs_with(&self, ui: &AppWindow, setup_unfinished: Option<bool>) {
        let prev = self.prefs.borrow();
        // Before TTS finishes loading on Android, keep the saved voice ID
        // instead of clearing it to "System default".
        let voice = if self.voices.borrow().is_empty() {
            prev.voice.clone()
        } else {
            usize::try_from(ui.get_voice_index() - 1)
                .ok()
                .and_then(|i| self.voices.borrow().get(i).cloned())
                .map(|v| v.id.clone())
                .unwrap_or_default()
        };
        let next = Prefs {
            person_name: ui.get_person_name().trim().to_string(),
            speak_replies: ui.get_speak_replies(),
            listen_on_open: ui.get_listen_on_open(),
            reply_volume: ui.get_reply_volume().round().clamp(0.0, 100.0) as u8,
            voice,
            ble_beacon: ui.get_ble_beacon(),
            ble_fast: ui.get_ble_fast(),
            room_alerts: ui.get_room_alerts(),
            home_watch: ui.get_home_watch(),
            home_ssid: ui.get_home_ssid().trim().to_string(),
            tracking_hidden: prev.tracking_hidden.clone(),
            recent_colors: prev.recent_colors.clone(),
            setup_unfinished: setup_unfinished.unwrap_or(prev.setup_unfinished),
        };
        drop(prev);
        let mut p = self.prefs.borrow_mut();
        if *p == next {
            return;
        }
        let name_changed = p.person_name != next.person_name;
        *p = next;
        let save_res = p.save();
        drop(p);
        if name_changed {
            SCREEN.with(|s| {
                if let Some(screen) = s.borrow().as_ref() {
                    let mut s = screen.borrow_mut();
                    s.new_visit();
                    if s.settle(ui, true) {
                        s.render(ui);
                    } else {
                        s.render_presence(ui);
                    }
                }
            });
        }
        show_save_error(ui, save_res);
    }

    fn remember_color(&self, ui: &AppWindow, color: colors::Color) {
        let mut p = self.prefs.borrow_mut();
        colors::remember(&mut p.recent_colors, color);
        show_recent_colors(ui, &p.recent_colors);
        show_save_error(ui, p.save_quietly());
    }

    fn hide_tracking_rooms(&self, ui: &AppWindow, hidden: &[String]) {
        let mut p = self.prefs.borrow_mut();
        p.tracking_hidden = hidden.to_vec();
        show_save_error(ui, p.save());
    }

    /// Read `text` aloud with the chosen voice. `force` ignores "Speak
    /// replies" (the test button).
    fn say(&self, text: &str, force: bool) {
        let p = self.prefs.borrow();
        if (force || p.speak_replies) && !text.trim().is_empty() {
            self.speaker.borrow_mut().speak(text, &p.voice, p.reply_volume);
        }
        #[cfg(target_os = "android")]
        if !force && !text.trim().is_empty() {
            android::widget_status(text);
        }
    }

    fn add(&self, e: Exchange) {
        self.exchanges.insert(
            0,
            ExchangeItem {
                you: e.you.into(),
                reply: e.reply.into(),
                ok: e.ok,
                detail: e.detail.into(),
                can_refresh: e.can_refresh,
                from_model: e.from_model,
            },
        );
        while self.exchanges.row_count() > voice::MAX_EXCHANGES {
            self.exchanges.remove(self.exchanges.row_count() - 1);
        }
    }

    fn send(&self, ui: &AppWindow, worker: &Worker, text: &str, refresh_first: bool) {
        if text.is_empty() || ui.get_voice_phase() != "idle" {
            return;
        }
        self.speaker.borrow_mut().stop();
        ui.set_voice_phase(if refresh_first { "refreshing" } else { "thinking" }.into());
        ui.set_voice_partial(text.into());
        let (text, person) = (text.to_string(), self.prefs.borrow().person_name.clone());
        worker.send(if refresh_first { Command::VoiceRefreshRetry { text, person } } else { Command::Voice { text, person } });
    }

    fn speech_event(&self, ui: &AppWindow, event: SpeechEvent) {
        match event {
            SpeechEvent::Listening => ui.set_voice_phase("listening".into()),
            SpeechEvent::Level(l) => ui.set_voice_level(l),
            SpeechEvent::Partial(t) => ui.set_voice_partial(t.into()),
            SpeechEvent::Transcribing => ui.set_voice_phase("transcribing".into()),
            // The person left while it was listening: drop what came of it.
            SpeechEvent::Heard(_) | SpeechEvent::Error(_) if self.cancelled.replace(false) => {
                ui.set_voice_phase("idle".into());
                ui.set_voice_partial("".into());
            }
            SpeechEvent::Heard(text) => {
                ui.set_voice_phase("idle".into());
                if text.is_empty() {
                    self.add(Exchange::error("", "I didn't catch that.".into(), "speech"));
                } else {
                    WORKER.with(|w| {
                        if let Some(w) = w.borrow().as_ref() {
                            self.send(ui, w, &text, false);
                        }
                    });
                }
            }
            SpeechEvent::Error(code) => {
                if code == "download_failed" {
                    ui.set_model_downloading(false);
                }
                if code == "model_failed" || code == "no_model" {
                    set_can_listen(ui, false);
                }
                ui.set_voice_phase("idle".into());
                self.add(Exchange::error("", speech_error(&code), &code));
            }
            SpeechEvent::Download { done, total } => {
                ui.set_model_downloading(true);
                ui.set_model_done_mb((done / 1_000_000) as i32);
                if total > 0 {
                    ui.set_model_size_mb((total / 1_000_000) as i32);
                }
            }
            SpeechEvent::ModelReady => {
                ui.set_model_downloading(false);
                set_can_listen(ui, true);
            }
            SpeechEvent::VoicesReady => {
                *self.voices.borrow_mut() = self.speaker.borrow().voices();
                self.show_voices(ui);
            }
        }
    }

    /// A voice command finished on the worker.
    fn worker_event(&self, ui: &AppWindow, event: Event) {
        match event {
            Event::VoiceStatus(phase) => ui.set_voice_phase(phase.into()),
            Event::Voice { cards, say, changed } => {
                cards.into_iter().for_each(|c| self.add(c));
                ui.set_voice_phase("idle".into());
                ui.set_voice_partial("".into());
                self.say(&say, false);
                if changed {
                    WORKER.with(|w| {
                        if let Some(w) = w.borrow().as_ref() {
                            w.send(Command::Load);
                        }
                    });
                }
            }
            _ => {}
        }
    }
}

#[cfg(not(target_os = "android"))]
const MODEL_MB: u32 = speech::model::SIZE_MB;
#[cfg(target_os = "android")]
const MODEL_MB: u32 = 0;

/// The barometer measure in the stairs height editor: Start reads the height
/// here, a timer shows the climb while walking (and how long it has held
/// steady, for the half minute standing still), Done saves the difference as
/// the floor's height without asking. Closing the editor or the page
/// stops the barometer.
fn wire_measure(ui: &AppWindow, worker: &Rc<Worker>) {
    /// A climb that moves less than this counts as standing still.
    const STEADY_M: f32 = 0.3;
    struct Steady {
        at: f32,
        since: Instant,
    }
    let timer = Rc::new(slint::Timer::default());
    let steady: Rc<RefCell<Option<Steady>>> = Rc::new(RefCell::new(None));
    let stop = {
        let timer = timer.clone();
        move |ui: &AppWindow| {
            timer.stop();
            altimeter::cancel();
            ui.set_measure_state(0);
        }
    };
    ui.on_measure_start({
        let (ui, timer, steady, stop) = (ui.as_weak(), timer.clone(), steady.clone(), stop.clone());
        move || {
            let Some(w) = ui.upgrade() else { return };
            if !altimeter::start() {
                w.set_height_note("This device has no barometer to measure with.".into());
                return;
            }
            *steady.borrow_mut() = None;
            w.set_height_note("".into());
            w.set_measure_state(1);
            w.set_measure_status("Reading the starting height. Hold still a moment.".into());
            let (ui, steady, stop) = (ui.clone(), steady.clone(), stop.clone());
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
                let Some(w) = ui.upgrade() else { return };
                if w.get_page() != Page::Floors || w.get_height_floor() == 0 {
                    stop(&w);
                    return;
                }
                let Some(climb) = altimeter::climb() else { return };
                let now = Instant::now();
                let mut s = steady.borrow_mut();
                match &*s {
                    Some(st) if (climb - st.at).abs() < STEADY_M => {}
                    _ => *s = Some(Steady { at: climb, since: now }),
                }
                let still = s.as_ref().map(|st| now.saturating_duration_since(st.since).as_secs()).unwrap_or(0);
                w.set_measure_state(2);
                w.set_measure_status(
                    if climb.abs() < 1.0 {
                        format!("{climb:+.1} m. Walk the stairs to the other floor.")
                    } else if still < 30 {
                        format!("{climb:+.1} m. Stand still: {still} of 30 s.")
                    } else {
                        format!("{climb:+.1} m, steady for {still} s. Press Done.")
                    }
                    .into(),
                );
            });
        }
    });
    ui.on_measure_done({
        let (ui, worker, timer) = (ui.as_weak(), worker.clone(), timer.clone());
        move || {
            let Some(w) = ui.upgrade() else { return };
            timer.stop();
            w.set_measure_state(0);
            let floor = w.get_height_floor() as i64;
            let Some(climb) = altimeter::finish() else {
                w.set_height_note("Not enough readings to tell. Try again, and wait a few seconds before Done.".into());
                return;
            };
            let h = (climb.abs() as f64 * 100.0).round() / 100.0;
            if !arbitrator_api::FLOOR_HEIGHT_M.contains(&h) || floor == 0 {
                let why = if h < *arbitrator_api::FLOOR_HEIGHT_M.start() { "too little" } else { "too tall" };
                w.set_height_note(format!("Measured {h:.2} m, {why} for a flight of stairs. Not saved.").into());
                return;
            }
            w.set_height_edit(view::height_text(h).into());
            w.set_height_note(format!("Measured {} m and saved.", view::height_text(h)).into());
            worker.send(Command::SetFloorHeight { floor, height: Some(h) });
        }
    });
    ui.on_measure_cancel({
        let ui = ui.as_weak();
        move || {
            if let Some(w) = ui.upgrade() {
                stop(&w);
            }
        }
    });
}

fn set_can_listen(ui: &AppWindow, ready: bool) {
    ui.set_model_ready(ready);
    ui.set_can_listen(ready);
    ui.set_speech_note(
        if ready {
            ""
        } else {
            "Talking needs the Whisper speech model, a one-time download in Settings. Typing works now."
        }
        .into(),
    );
}

/// Spoken-style text for a speech failure, shown on a card.
fn speech_error(code: &str) -> String {
    match code {
        "no_model" => "Download the Whisper speech model in Settings first.".into(),
        "no_microphone" => "No microphone found.".into(),
        "mic_permission" => "I need the microphone to listen. Allow it when Android asks, or in the app's settings.".into(),
        "recognizer_network" => "The phone's speech recognizer needs the internet and couldn't reach it.".into(),
        "recognizer_busy" => "The speech recognizer is busy. Try again.".into(),
        "no_recognizer" => "This phone has no speech recognizer. Type the command instead.".into(),
        "mic_failed" => {
            "I couldn't open the microphone. On a Mac, allow it in System Settings, Privacy & Security, Microphone.".into()
        }
        "model_failed" => "The Whisper model didn't load. Download it again in Settings.".into(),
        "transcribe_failed" => "Speech recognition failed. Try again, or type the command.".into(),
        "download_failed" => "The Whisper model didn't download. Check the connection and try again.".into(),
        "unsupported" => "Talking isn't available here yet. Type the command instead.".into(),
        other => format!("Speech failed ({other})."),
    }
}

/// Words that help Whisper spell this home's names: rooms and devices.
fn voice_prompt(home: &Home) -> String {
    let mut out = String::from("Home commands for");
    for name in home.rooms.iter().map(|r| r.name.as_str()).chain(home.devices.iter().filter(|d| !d.hidden).map(|d| d.name.as_str())) {
        if out.len() + name.len() + 2 > 600 {
            break;
        }
        out.push_str(if out.ends_with("for") { " " } else { ", " });
        out.push_str(name);
    }
    out.push('.');
    out
}

fn with_talk(f: impl FnOnce(&Talk)) {
    let talk = TALK.with(|t| t.borrow().clone());
    if let Some(t) = talk {
        f(&t);
    }
}

thread_local! {
    static SCREEN: RefCell<Option<Rc<RefCell<Screen>>>> = const { RefCell::new(None) };
    static TALK: RefCell<Option<Rc<Talk>>> = const { RefCell::new(None) };
    static WORKER: RefCell<Option<Rc<Worker>>> = const { RefCell::new(None) };
    static TALK_START: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Something new started, so the last problem is old news. A login that
/// couldn't be saved stays up: nothing that follows fixes it.
fn clear_error(ui: &AppWindow) {
    if ui.get_error_code() != "save_failed" {
        ui.set_error_code("".into());
    }
}

/// The server answered, so it isn't out of reach anymore.
fn clear_no_answer(ui: &AppWindow) {
    if client::no_answer(&ui.get_error_code()) {
        ui.set_error_code("".into());
    }
}

/// Away this long, coming back counts as opening the app again.
#[cfg(target_os = "android")]
const NEW_VISIT_AFTER: Duration = Duration::from_secs(30);

/// How long Home waits for room presence before it opens on all rooms.
const PRESENCE_WAIT: Duration = Duration::from_millis(1500);

/// While Home waits to know the person's room, make sure it doesn't wait long.
fn settle_soon(ui: &AppWindow, screen: &Screen) {
    if screen.settled {
        return;
    }
    let (ui, visit) = (ui.as_weak(), screen.visit);
    slint::Timer::single_shot(PRESENCE_WAIT, move || {
        let Some(ui) = ui.upgrade() else { return };
        SCREEN.with(|s| {
            if let Some(screen) = s.borrow().as_ref() {
                let mut s = screen.borrow_mut();
                if s.visit == visit && s.settle(&ui, true) {
                    s.render(&ui);
                }
            }
        });
    });
}

/// Show what the network thread said.
pub fn handle_event(ui: &AppWindow, screen: &mut Screen, event: Event) {
    match event {
        Event::Busy(b) => {
            ui.set_busy(b);
            if b {
                clear_error(ui);
            }
        }
        Event::Acting(target, busy) => {
            if busy {
                clear_error(ui);
            }
            screen.set_acting(ui, target, busy);
            // The message is on the TV, unless something came back.
            if !busy && ui.get_menu_message_state() == 1 && target == Target::Device(ui.get_menu_device() as i64) {
                let sent = ui.get_error_code().is_empty();
                ui.set_menu_message_state(if sent { 2 } else { 0 });
                if sent {
                    ui.set_menu_message("".into());
                }
            }
        }
        Event::Home(home, asked) => {
            // The server is back, and this came by itself (live.rs).
            clear_no_answer(ui);
            screen.set_home(*home, asked);
            screen.settle(ui, false);
            settle_soon(ui, screen);
            screen.render(ui);
            if screen.close_settings_on_home {
                screen.close_settings_on_home = false;
                if ui.get_page() == Page::Settings {
                    ui.set_page(Page::Home);
                }
            }
            if ui.get_setup() && ui.get_setup_step() == SetupStep::Connect {
                // After this: it needs the screen too.
                let _ = ui.as_weak().upgrade_in_event_loop(|ui| ui.invoke_setup_connected());
            }
        }
        Event::Duplicates(duplicates) => {
            screen.duplicates = duplicates;
            screen.render(ui);
        }
        Event::Dismissed(a, b) => {
            screen.dismissed(a, b);
            screen.render(ui);
        }
        Event::DismissedForgotten(duplicates) => {
            ui.set_answers_reset(duplicates.len() as i32);
            screen.duplicates = duplicates;
            screen.render(ui);
        }
        Event::Unchanged | Event::Reached => clear_no_answer(ui),
        Event::EdgeTried(tried) => screen.show_tried(ui, &tried),
        Event::Gate(open) => {
            ui.set_gate_known(open.is_some());
            if let Some(open) = open {
                ui.set_model_answers_all(open);
            }
        }
        Event::Presence { result, latency_ms } => {
            let now = Instant::now();
            let failed = result.is_err();
            match result {
                Ok(p) => {
                    clear_no_answer(ui);
                    screen.presence_fresh = true;
                    screen.telemetry.record_ok(&p, latency_ms, now);
                    screen.set_presence(p);
                    screen.presence_note.clear();
                    screen.follow_edge(ui);
                }
                Err((code, detail)) => {
                    screen.telemetry.record_err(&code, &detail, latency_ms, now);
                    screen.presence_note = code;
                }
            }
            if screen.settle(ui, failed) {
                screen.render(ui);
            } else {
                screen.render_presence(ui);
            }
        }
        Event::Devices(devices, number) => {
            devices.into_iter().for_each(|d| screen.set_device(d, number));
            screen.render(ui);
        }
        Event::Changed(devices) => {
            // News from the devices: the server hears from their source again.
            if ui.get_error_code() == arbitrator_api::codes::SOURCE_UNREACHABLE {
                clear_error(ui);
            }
            screen.changed(ui, devices);
        }
        // Only the names by the rooms: Home stays where it is.
        Event::People(p) => {
            screen.presence_fresh = true;
            screen.set_presence(*p);
            screen.presence_note.clear();
            if screen.settle(ui, false) {
                screen.render(ui);
            } else {
                screen.render_presence(ui);
            }
        }
        Event::Joined(login) => {
            // After this: it needs the screen too.
            let _ = ui.as_weak().upgrade_in_event_loop(move |ui| ui.invoke_joined(login.url.into(), login.token.into()));
        }
        Event::Code(made) => {
            // Settings may be closed by now.
            if ui.get_page() == Page::Settings {
                ui.set_add_code(setup::shown_code(&made.code).into());
                ui.set_invite_link(setup::invite_link(&ui.get_server_url(), &made.code).into());
                ui.invoke_code_made(made.valid_s as i32);
            }
        }
        Event::HomePeople(name, res) => {
            // Someone else's details may be open by now.
            if ui.get_home_away().name == name.as_str() {
                ui.set_home_away(home_away_item(&name, res));
            }
        }
        Event::Error { code, detail } => {
            // Put a switch or slider back where the server says it is.
            screen.render(ui);
            // The login was taken back halfway through setup.
            if ui.get_setup() && code == "unauthorized" {
                ui.set_setup_step(SetupStep::Connect);
            }
            ui.set_error_detail(detail.into());
            ui.set_error_code(code.into());
        }
        Event::Automations(res) => {
            match res {
                Ok(data) => {
                    if ui.get_setup() {
                        ui.set_setup_names(model(setup::names(&data.presence_people, &data.ha_people).into_iter().map(Into::into)));
                    }
                    screen.automations = Some(*data);
                    screen.automations_note.clear();
                }
                Err(code) => {
                    screen.automations_note = code;
                }
            }
            screen.render_automations(ui);
        }
        Event::AutomationSaved => {
            ui.set_auto_editor_open(false);
            ui.set_auto_editor_error("".into());
        }
        e @ (Event::VoiceStatus(_) | Event::Voice { .. }) => with_talk(|t| t.worker_event(ui, e)),
    }
}
