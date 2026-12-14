//! The Home Arbitrator app. One library for desktop and (with a thin Kotlin
//! shell, M5) Android: the client, worker and view code here are shared, and
//! the Slint UI adapts from phone width to desktop width.

pub mod client;
#[doc(hidden)]
pub mod sample;
pub mod secrets;
pub mod view;
pub mod worker;

use std::cell::RefCell;
use std::rc::Rc;

use arbitrator_api::{ActionRequest, Home};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use secrets::Login;
use worker::{Command, Event, Worker};

slint::include_modules!();

/// Where the app points before anything is saved: MeatHandler's public
/// address, which forwards `/v1` to Arbitrator.
pub const DEFAULT_SERVER: &str = "https://meathandler.ddns.net:8443";

/// What is on screen: the last home the server sent and the person's choices.
#[derive(Default)]
pub struct Screen {
    pub home: Option<Home>,
    pub house: Option<i64>,
    pub room: Option<i64>,
}

impl Screen {
    /// Push the current state into the window's models.
    pub fn render(&mut self, ui: &AppWindow) {
        let Some(home) = &self.home else {
            ui.set_loaded(false);
            return;
        };
        let house = view::current_house(home, self.house);
        self.house = Some(house);
        let floors = view::floors(home, house);
        self.room = view::current_room(&floors, self.room);

        ui.set_houses(model(home.houses.iter().map(|h| HouseItem { id: h.id as i32, name: h.name.as_str().into() })));
        ui.set_house_names(model(home.houses.iter().map(|h| SharedString::from(h.name.as_str()))));
        ui.set_house_index(home.houses.iter().position(|h| h.id == house).unwrap_or(0) as i32);
        ui.set_floors(model(floors.iter().map(|f| FloorItem {
            name: f.name.as_str().into(),
            rooms: model(f.rooms.iter().map(|r| RoomItem {
                id: r.id as i32,
                name: r.name.as_str().into(),
                devices: r.devices as i32,
                active: r.active as i32,
            })),
        })));
        let room = self.room.unwrap_or(view::NO_ROOM);
        ui.set_room_id(room as i32);
        let title = floors.iter().flat_map(|f| &f.rooms).find(|r| r.id == room).map(|r| r.name.clone()).unwrap_or_default();
        ui.set_room_title(title.into());
        ui.set_devices(model(view::tiles(home, room).iter().map(device_item)));
        ui.set_loaded(true);
    }
}

fn model<T: Clone + 'static>(items: impl Iterator<Item = T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(items.collect::<Vec<T>>())))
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

    let login = secrets::load();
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
        move |device, action, value| {
            let value = matches!(action.as_str(), "set_brightness" | "set_temperature" | "set_volume" | "set_color" | "set_color_temp").then_some(value as f64);
            worker.send(Command::Action {
                device: device as i64,
                req: ActionRequest { action: action.to_string(), value, ..Default::default() },
            });
        }
    });
    ui.on_save_settings({
        let (ui, worker) = (ui.as_weak(), worker.clone());
        move |url, token| {
            let Some(ui) = ui.upgrade() else { return };
            let login = Login { url: url.trim().to_string(), token: token.trim().to_string() };
            ui.set_server_url(login.url.as_str().into());
            ui.set_token(login.token.as_str().into());
            ui.set_error_code("".into());
            if !login.token.is_empty() && !secrets::save(&login) {
                ui.set_error_code("save_failed".into());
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
        Event::Home(home) => {
            screen.home = Some(*home);
            screen.render(ui);
            if ui.get_settings_open() && screen.home.is_some() {
                ui.set_settings_open(false);
            }
        }
        Event::Unchanged => {}
        Event::Device(device) => {
            if let Some(home) = screen.home.as_mut() {
                if let Some(d) = home.devices.iter_mut().find(|d| d.id == device.id) {
                    *d = *device;
                }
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
