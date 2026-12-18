//! The Home Arbitrator app. One library for desktop and (with a thin Kotlin
//! shell, M5) Android: the client, worker and view code here are shared, and
//! the Slint UI adapts from phone width to desktop width.

pub mod client;
pub mod debug;
#[doc(hidden)]
pub mod sample;
pub mod secrets;
pub mod view;
pub mod worker;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use arbitrator_api::{ActionRequest, DevicePatch, Duplicate, Home, Presence, RoomPatch};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use secrets::Login;
use worker::{Command, Event, Worker};

slint::include_modules!();

/// Where the app points before anything is saved: MeatHandler's public
/// address, which forwards `/v1` to Arbitrator. Set at build time from
/// `ARB_APP_SERVER` (see build.rs); empty when that is unset.
pub const DEFAULT_SERVER: &str = env!("ARB_APP_SERVER");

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
        }
    }
}

impl Screen {
    /// Update only presence, scanner, and debug telemetry UI models without
    /// rebuilding device tiles or open device menus.
    pub fn render_presence(&self, ui: &AppWindow) {
        let by_room = match (&self.home, &self.presence) {
            (Some(home), Some(p)) => view::people_by_room(home, p),
            _ => Default::default(),
        };
        let here = |id: i64| by_room.get(&id).map(|n| n.join(", ")).unwrap_or_default();
        if let Some(home) = &self.home {
            let house = view::current_house(home, self.house);
            let floors = view::floors(home, house);
            ui.set_floors(model(floors.iter().map(|f| FloorItem {
                id: f.id.unwrap_or(0) as i32,
                name: f.name.as_str().into(),
                routines: f.routines,
                can_up: f.can_up,
                can_down: f.can_down,
                rooms: model(f.rooms.iter().map(|r| RoomItem {
                    id: r.id as i32,
                    name: r.name.as_str().into(),
                    devices: r.devices as i32,
                    active: r.active as i32,
                    people: here(r.id).into(),
                })),
            })));
            let room = self.room.unwrap_or(view::NO_ROOM);
            ui.set_room_people(here(room).into());
        } else {
            ui.set_room_people("".into());
        }

        let p = self.presence.as_ref();
        ui.set_people(model(
            self.presence
                .iter()
                .flat_map(view::people_list)
                .map(|person| person_item(self.home.as_ref(), person, &self.telemetry)),
        ));
        ui.set_people_count(p.map(|p| p.people.len() as i32).unwrap_or(0));
        ui.set_presence_note(self.presence_note.as_str().into());
        ui.set_scanners(model(p.into_iter().flat_map(|p| &p.scanners).map(|s| {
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
        ui.set_active_scanners_count(p.map(debug::active_scanners).unwrap_or(0) as i32);
        ui.set_changes(model(p.into_iter().flat_map(|p| &p.changes).map(|c| ChangeItem {
            ago_s: c.ago_s.min(i32::MAX as u64) as i32,
            who: c.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| c.beacon.clone()).into(),
            from: c.from.as_deref().unwrap_or("").into(),
            to: c.to.as_deref().unwrap_or("").into(),
        })));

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

    /// Push the current state into the window's models.
    pub fn render(&mut self, ui: &AppWindow) {
        let Some(home) = &self.home else {
            ui.set_loaded(false);
            self.render_presence(ui);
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
        ui.set_devices(model(view::tiles(home, room).iter().map(device_item)));
        match view::duplicate_in(home, &self.duplicates, room) {
            Some(d) => {
                if !ui.get_dup_shown() || ui.get_dup_keep() != d.keep as i32 || ui.get_dup_from() != d.from as i32 {
                    ui.set_dup_choosing(false);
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
        ui.set_hidden_devices(model(
            view::hidden(home).into_iter().map(|(id, name)| HiddenItem { id: id as i32, name: name.into() }),
        ));
        self.render_presence(ui);
        // Keep an open device menu current (a route change reloads the home).
        if ui.get_menu_open() {
            self.open_menu(ui, ui.get_menu_device() as i64);
        }
        if ui.get_room_menu_open() {
            self.open_room_menu(ui, ui.get_room_menu_room() as i64);
        }
        ui.set_loaded(true);
    }

    /// Fill the room menu: name and the house's floors.
    pub fn open_room_menu(&self, ui: &AppWindow, room: i64) {
        let Some(r) = self.home.as_ref().and_then(|h| h.rooms.iter().find(|r| r.id == room)) else {
            ui.set_room_menu_open(false);
            return;
        };
        if !ui.get_room_menu_open() || ui.get_room_menu_room() != room as i32 {
            ui.set_room_menu_edit_name(r.name.as_str().into());
            ui.set_room_menu_new_floor("".into());
            ui.set_room_menu_merge_into(0);
        }
        ui.set_room_menu_room(room as i32);
        ui.set_room_menu_name(r.name.as_str().into());
        ui.set_room_menu_on_floor(r.floor_id.is_some());
        let home = self.home.as_ref().expect("checked above");
        ui.set_room_menu_floors(model(view::floor_choices(home, room).into_iter().map(|f| FloorChoiceItem {
            id: f.id as i32,
            name: f.name.into(),
            current: f.current,
            can_up: f.can_up,
            can_down: f.can_down,
        })));
        ui.set_room_menu_merge_choices(model(
            view::merge_choices(home, room).into_iter().map(|(id, name)| HiddenItem { id: id as i32, name: name.into() }),
        ));
        ui.set_room_menu_open(true);
    }

    /// Fill the device menu: name and routes.
    pub fn open_menu(&self, ui: &AppWindow, device: i64) {
        let Some(d) = self.home.as_ref().and_then(|h| h.devices.iter().find(|d| d.id == device)) else {
            ui.set_menu_open(false);
            return;
        };
        if !ui.get_menu_open() || ui.get_menu_device() != device as i32 {
            ui.set_menu_edit_name(d.name.as_str().into());
        }
        ui.set_menu_device(device as i32);
        ui.set_menu_name(d.name.as_str().into());
        let home = self.home.as_ref().expect("checked above");
        ui.set_menu_mates(model(
            view::room_mates(home, device).into_iter().map(|(id, name)| HiddenItem { id: id as i32, name: name.into() }),
        ));
        ui.set_menu_hidden(d.hidden);
        ui.set_menu_routes(model(view::routes(d).into_iter().map(|r| RouteItem {
            entity: r.entity_id.into(),
            label: r.label.into(),
            first: r.first,
        })));
        ui.set_menu_open(true);
    }
}

fn model<T: Clone + 'static>(items: impl Iterator<Item = T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(items.collect::<Vec<T>>())))
}

fn person_item(
    home: Option<&Home>,
    p: &arbitrator_api::PersonPresence,
    telemetry: &debug::PresenceTelemetry,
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
    PersonItem {
        name: label.as_str().into(),
        named: p.name.as_deref().is_some_and(|n| !n.is_empty()),
        beacon: p.beacon.as_str().into(),
        room: p.room.as_deref().unwrap_or("").into(),
        known_room: p.room.as_deref().is_some_and(|r| home.is_none_or(|h| view::match_room(h, r).is_some())),
        margin_text: margin_text.into(),
        flapping_risk: metrics.flapping_risk,
        heard_s: p.last_heard_s.map(|s| s.min(i32::MAX as u64) as i32).unwrap_or(-1),
        scanners: model(p.scanners.iter().map(|s| {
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
        })),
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
        can_open_close: t.can_open_close,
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
    }
}

pub fn run() -> Result<(), slint::PlatformError> {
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

    // The keychain is read once per launch and written only when the login
    // changes: on macOS each keychain call can be its own permission prompt.
    let login = secrets::load();
    let stored = Rc::new(RefCell::new(login.clone()));
    ui.set_server_url(login.as_ref().map(|l| l.url.as_str()).unwrap_or(DEFAULT_SERVER).into());
    ui.set_token(login.as_ref().map(|l| l.token.as_str()).unwrap_or("").into());
    match login {
        // Pull once on open; after that only when asked.
        Some(l) => worker.send(Command::SetLogin(l)),
        None => {
            ui.set_error_code("no_server".into());
            ui.set_settings_open(true);
        }
    }

    ui.on_refresh({
        let worker = worker.clone();
        move || worker.send(Command::Load)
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
            Rc::new(RefCell::new((false, 5u64, false))),
        );
        move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let people_open = ui.get_people_open();
            let debug_open = ui.get_debug_open();
            let active_view = people_open || debug_open;
            let mut st = live_state.borrow_mut();
            if debug_open && !st.2 && ui.get_poll_interval_s() == 5 {
                ui.set_poll_interval_s(2);
            }
            st.2 = debug_open;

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

            let paused = ui.get_live_paused();
            let secs = ui.get_poll_interval_s().clamp(1, 30) as u64;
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
            s.render(&ui);
        }
    });
    ui.on_select_room({
        let (ui, screen) = (ui.as_weak(), screen.clone());
        move |id| {
            let Some(ui) = ui.upgrade() else { return };
            let mut s = screen.borrow_mut();
            s.room = Some(id as i64);
            s.render(&ui);
        }
    });
    ui.on_device_action({
        let worker = worker.clone();
        move |device, entity, action, value| {
            let value = matches!(action.as_str(), "set_brightness" | "set_temperature" | "set_volume" | "set_color" | "set_color_temp")
                .then_some(value as f64);
            let entity_id = (!entity.is_empty()).then(|| entity.to_string());
            worker.send(Command::Action {
                device: device as i64,
                req: ActionRequest { action: action.to_string(), value, entity_id, ..Default::default() },
            });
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
    ui.on_open_room_menu({
        let (ui, screen) = (ui.as_weak(), screen.clone());
        move |id| {
            let Some(ui) = ui.upgrade() else { return };
            screen.borrow().open_room_menu(&ui, id as i64);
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
            screen.borrow_mut().room = Some(into as i64);
            if let Some(ui) = ui.upgrade() {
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
    ui.on_move_floor({
        let (worker, screen) = (worker.clone(), screen.clone());
        move |floor, up| {
            let levels = screen.borrow().home.as_ref().map(|h| view::move_floor(h, floor as i64, up)).unwrap_or_default();
            if !levels.is_empty() {
                worker.send(Command::SetLevels(levels));
            }
        }
    });
    ui.on_add_floor({
        let (ui, worker, screen) = (ui.as_weak(), worker.clone(), screen.clone());
        move |room, name| {
            let name = name.trim().to_string();
            let house = screen
                .borrow()
                .home
                .as_ref()
                .and_then(|h| h.rooms.iter().find(|r| r.id == room as i64))
                .map(|r| r.house_id);
            let (Some(house), false) = (house, name.is_empty()) else { return };
            if let Some(ui) = ui.upgrade() {
                ui.set_room_menu_new_floor("".into());
            }
            worker.send(Command::AddFloor { name, house, room: room as i64 });
        }
    });
    ui.on_set_presence_room({
        let worker = worker.clone();
        move |beacon, room| worker.send(Command::SetPresenceRoom { beacon: beacon.to_string(), room: room.to_string() })
    });
    ui.on_merge({
        let worker = worker.clone();
        move |into, from| worker.send(Command::Merge { into: into as i64, from: from as i64 })
    });
    ui.on_dismiss({
        let worker = worker.clone();
        move |a, b| worker.send(Command::Dismiss { a: a as i64, b: b as i64 })
    });
    ui.on_save_settings({
        let (ui, worker, stored) = (ui.as_weak(), worker.clone(), stored.clone());
        move |url, token| {
            let Some(ui) = ui.upgrade() else { return };
            let login = Login { url: url.trim().to_string(), token: token.trim().to_string() };
            ui.set_server_url(login.url.as_str().into());
            ui.set_token(login.token.as_str().into());
            ui.set_error_code("".into());
            if !login.token.is_empty() && stored.borrow().as_ref() != Some(&login) {
                if secrets::save(&login) {
                    *stored.borrow_mut() = Some(login.clone());
                } else {
                    ui.set_error_code("save_failed".into());
                }
            }
            worker.send(Command::SetLogin(login));
        }
    });

    ui.run()
}

thread_local! {
    static SCREEN: RefCell<Option<Rc<RefCell<Screen>>>> = const { RefCell::new(None) };
}

fn handle_event(ui: &AppWindow, screen: &mut Screen, event: Event) {
    match event {
        Event::Busy(b) => {
            ui.set_busy(b);
            if b && ui.get_error_code() != "save_failed" {
                ui.set_error_code("".into());
            }
        }
        Event::Home(home, duplicates) => {
            screen.home = Some(*home);
            screen.duplicates = duplicates;
            screen.render(ui);
            if ui.get_settings_open() && screen.home.is_some() {
                ui.set_settings_open(false);
            }
        }
        Event::Unchanged => {}
        Event::Presence { result, latency_ms } => {
            let now = Instant::now();
            match result {
                Ok(p) => {
                    screen.telemetry.record_ok(&p, latency_ms, now);
                    screen.presence = Some(p);
                    screen.presence_note.clear();
                }
                Err((code, detail)) => {
                    screen.telemetry.record_err(&code, &detail, latency_ms, now);
                    screen.presence_note = code;
                }
            }
            screen.render_presence(ui);
        }
        Event::Device(device) => {
            if let Some(d) = screen.home.as_mut().and_then(|h| h.devices.iter_mut().find(|d| d.id == device.id)) {
                *d = *device;
            }
            screen.render(ui);
        }
        Event::Error(code) => {
            // Put a switch or slider back where the server says it is.
            screen.render(ui);
            ui.set_error_code(code.into());
        }
    }
}
