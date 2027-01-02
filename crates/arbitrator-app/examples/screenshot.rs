//! Renders the app with the sample home to PNGs, at desktop and phone widths,
//! with Slint's software renderer. No display or server needed:
//!
//!     cargo run -p arbitrator-app --example screenshot -- target/shots

use std::rc::Rc;

use arbitrator_app::applog::Line;
use arbitrator_app::{sample, AppWindow, DeviceMenuPart, Page, Screen, SetupStep};
use log::Level;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

fn shot(window: &MinimalSoftwareWindow, ui: &AppWindow, w: u32, h: u32, path: &std::path::Path) {
    window.set_size(PhysicalSize::new(w, h));
    ui.show().unwrap();
    let mut buf = vec![Rgb565Pixel::default(); (w * h) as usize];
    // Draw twice so layouts that depend on a measured size settle.
    for _ in 0..2 {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
    }
    let mut rgb = Vec::with_capacity(buf.len() * 3);
    for p in &buf {
        let v = p.0;
        let (r, g, b) = ((v >> 11) & 0x1f, (v >> 5) & 0x3f, v & 0x1f);
        rgb.extend([(r << 3 | r >> 2) as u8, (g << 2 | g >> 4) as u8, (b << 3 | b >> 2) as u8]);
    }
    let file = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&rgb).unwrap();
    println!("wrote {}", path.display());
}

/// Made-up lines for the app's log, newest first.
fn log_lines() -> Vec<Line> {
    // Noon UTC, so it is the same day nearly everywhere.
    let noon = 1_798_891_200_000;
    let line = |min: i64, level, source: &str, text: &str, times| Line { at_ms: noon - min * 60_000, level, source: source.into(), text: text.into(), times };
    vec![
        line(0, Level::Warn, "worker", "request failed: network (https://home.example/v1/home: Connection Failed: Connect error: connection timed out)", 1),
        line(2, Level::Warn, "MotionWatcher", "motion report failed: timeout", 3),
        line(41, Level::Warn, "worker", "action failed: source_unavailable (Home Assistant didn't answer)", 1),
        line(65, Level::Error, "app", "crashed: panicked at src/view.rs:12:3: index out of bounds", 1),
        line(1500, Level::Warn, "ArbitratorBLE", "beacon register failed: Unable to resolve host", 12),
    ]
}

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "target/shots".into()));
    std::fs::create_dir_all(&dir).unwrap();

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();

    let ui = AppWindow::new().unwrap();
    let t0 = std::time::Instant::now();
    let p2 = sample::presence();
    let mut p1 = p2.clone();
    p1.people[0].room = Some("Kitchen".into());
    p1.people[0].scanners[0].rssi = -62.5;
    if let Some(office) = p1.scanners.iter_mut().find(|s| s.room == "Office") {
        office.reports = office.reports.saturating_sub(3);
    }
    let mut telemetry = arbitrator_app::debug::PresenceTelemetry::with_start(t0);
    telemetry.record_ok(&p1, 48, t0);
    telemetry.record_ok(&p2, 42, t0);

    let mut screen = Screen {
        home: Some(sample::home()),
        house: None,
        room: Some(2),
        duplicates: vec![arbitrator_api::Duplicate { a: 3, b: 12, reason: "same_state".into() }],
        presence: Some(p2),
        presence_fresh: true,
        presence_note: String::new(),
        telemetry,
        debug_filter: "all".into(),
        ..Default::default()
    };
    ui.set_live_active(true);
    ui.set_poll_interval_s(2);
    // The header shows the room the scanners put this person in.
    ui.set_person_name("Sam".into());
    screen.render(&ui);
    shot(&window, &ui, 1000, 640, &dir.join("desktop.png"));
    shot(&window, &ui, 400, 820, &dir.join("phone.png"));
    shot(&window, &ui, 330, 700, &dir.join("narrow.png"));
    // Your own room, with "Wrong room" at the top, and what that opens.
    ui.set_person_name("Alex".into());
    screen.render(&ui);
    shot(&window, &ui, 360, 780, &dir.join("my-room-phone.png"));
    shot(&window, &ui, 320, 560, &dir.join("my-room-narrow.png"));
    shot(&window, &ui, 1000, 640, &dir.join("my-room.png"));
    ui.set_wrong_room_open(true);
    shot(&window, &ui, 360, 780, &dir.join("wrong-room-phone.png"));
    ui.set_wrong_room_open(false);
    ui.set_all_rooms(true);
    shot(&window, &ui, 360, 780, &dir.join("my-room-all-phone.png"));
    ui.set_all_rooms(false);
    ui.set_person_name("Sam".into());
    screen.render(&ui);
    // The lamp's color wheel, before and after some colors were picked.
    screen.open_colors(&ui, 3, "");
    shot(&window, &ui, 360, 780, &dir.join("colors-first-phone.png"));
    let picked = [(28.0, 70.0), (210.0, 60.0), (330.0, 85.0), (130.0, 100.0), (265.0, 75.0), (50.0, 35.0)];
    let recent: Vec<_> = picked.iter().map(|(h, s)| arbitrator_app::colors::Color::new(*h, *s)).collect();
    arbitrator_app::show_recent_colors(&ui, &recent);
    shot(&window, &ui, 360, 780, &dir.join("colors-phone.png"));
    shot(&window, &ui, 320, 560, &dir.join("colors-narrow.png"));
    shot(&window, &ui, 1000, 640, &dir.join("colors.png"));
    ui.set_color_open(false);
    // A room with one light, and that light not answering.
    screen.room = Some(1);
    screen.render(&ui);
    shot(&window, &ui, 400, 820, &dir.join("one-light-phone.png"));
    let mut gone = sample::home();
    gone.devices.iter_mut().find(|d| d.id == 1).unwrap().entities[0].state.as_mut().unwrap().value = "unavailable".into();
    let mut gone = Screen { home: Some(gone), room: Some(1), ..Default::default() };
    gone.render(&ui);
    shot(&window, &ui, 400, 820, &dir.join("light-gone-phone.png"));
    screen.room = Some(2);
    screen.render(&ui);
    // A phone on its side.
    shot(&window, &ui, 820, 380, &dir.join("short.png"));
    ui.set_all_rooms(true);
    shot(&window, &ui, 400, 820, &dir.join("rooms-phone.png"));
    shot(&window, &ui, 330, 600, &dir.join("rooms-narrow.png"));
    ui.set_person_name("".into());
    screen.render(&ui);
    shot(&window, &ui, 400, 820, &dir.join("rooms-no-name-phone.png"));
    ui.set_person_name("Sam".into());
    ui.set_all_rooms(false);
    ui.set_finding_room(true);
    screen.render(&ui);
    shot(&window, &ui, 400, 820, &dir.join("finding-room-phone.png"));
    ui.set_finding_room(false);
    ui.set_dup_reviewing(true);
    shot(&window, &ui, 1000, 760, &dir.join("same-device.png"));
    ui.set_dup_choosing(true);
    shot(&window, &ui, 1000, 760, &dir.join("choose-name.png"));
    ui.set_dup_choosing(false);
    ui.set_dup_reviewing(false);
    for (page, name) in [(Page::More, "more"), (Page::Devices, "devices"), (Page::Floors, "floors")] {
        ui.set_page(page);
        shot(&window, &ui, 1000, 640, &dir.join(format!("{name}.png")));
        shot(&window, &ui, 400, 820, &dir.join(format!("{name}-phone.png")));
    }
    ui.set_page(Page::Log);
    arbitrator_app::show_log(&ui, &[], 0);
    shot(&window, &ui, 360, 780, &dir.join("log-empty-phone.png"));
    let lines = log_lines();
    arbitrator_app::show_log(&ui, &lines, lines[0].at_ms);
    shot(&window, &ui, 1000, 640, &dir.join("log.png"));
    shot(&window, &ui, 360, 780, &dir.join("log-phone.png"));
    shot(&window, &ui, 320, 560, &dir.join("log-narrow.png"));
    ui.set_page(Page::Home);
    screen.room = Some(3);
    screen.render(&ui);
    shot(&window, &ui, 1000, 640, &dir.join("fan.png"));
    // Every control a device offers, in its menu.
    screen.open_menu(&ui, 13);
    shot(&window, &ui, 1000, 640, &dir.join("controls-fan.png"));
    shot(&window, &ui, 400, 820, &dir.join("controls-fan-phone.png"));
    shot(&window, &ui, 320, 560, &dir.join("controls-fan-narrow.png"));
    ui.set_menu_part(DeviceMenuPart::Settings);
    shot(&window, &ui, 1000, 640, &dir.join("device-settings-fan.png"));
    shot(&window, &ui, 400, 820, &dir.join("device-settings-fan-phone.png"));
    shot(&window, &ui, 320, 560, &dir.join("device-settings-fan-narrow.png"));
    ui.set_menu_part(DeviceMenuPart::Combine);
    shot(&window, &ui, 400, 820, &dir.join("device-combine-phone.png"));
    // A fan whose light has colors: the wheel opens over its menu.
    let mut colored = sample::home();
    let light = colored.devices.iter_mut().find(|d| d.id == 13).unwrap().entities.iter_mut().find(|e| e.domain == "light").unwrap();
    light.state.as_mut().unwrap().attributes.insert("supported_color_modes".into(), serde_json::json!(["color_temp", "hs"]));
    let mut colored = Screen { home: Some(colored), room: Some(3), ..Default::default() };
    colored.render(&ui);
    ui.set_menu_part(DeviceMenuPart::Controls);
    shot(&window, &ui, 360, 700, &dir.join("controls-colors-closed-phone.png"));
    colored.open_colors(&ui, 13, "light.loft_fan_light");
    shot(&window, &ui, 360, 700, &dir.join("controls-colors-phone.png"));
    ui.set_color_open(false);
    screen.render(&ui);
    // A device with nothing but its switch opens on its settings.
    screen.open_menu(&ui, 2);
    shot(&window, &ui, 360, 700, &dir.join("device-settings-plain-phone.png"));
    screen.open_menu(&ui, 7);
    shot(&window, &ui, 1000, 640, &dir.join("controls-blinds.png"));
    ui.set_menu_open(false);
    screen.room = Some(2);
    screen.render(&ui);
    shot(&window, &ui, 1000, 760, &dir.join("living.png"));
    screen.open_menu(&ui, 4);
    shot(&window, &ui, 1000, 760, &dir.join("controls-thermostat.png"));
    screen.open_menu(&ui, 17);
    shot(&window, &ui, 1000, 760, &dir.join("controls-tv.png"));
    shot(&window, &ui, 360, 600, &dir.join("controls-tv-short-phone.png"));
    shot(&window, &ui, 360, 780, &dir.join("controls-tv-phone.png"));
    // "Send message".
    ui.set_menu_part(DeviceMenuPart::Message);
    ui.set_menu_message("Dinner is ready".into());
    shot(&window, &ui, 360, 700, &dir.join("tv-message-phone.png"));
    shot(&window, &ui, 320, 560, &dir.join("tv-message-narrow.png"));
    shot(&window, &ui, 1000, 760, &dir.join("tv-message.png"));
    ui.set_menu_open(false);
    screen.room = Some(3);
    screen.render(&ui);

    // The garage: the door offers Open when closed, Close and Stop while opening.
    screen.room = Some(4);
    screen.render(&ui);
    shot(&window, &ui, 1000, 640, &dir.join("garage.png"));
    let mut opening = sample::home();
    let door = opening.devices.iter_mut().find(|d| d.id == 16).unwrap();
    door.entities[0].state.as_mut().unwrap().value = "opening".into();
    let mut moving = Screen { home: Some(opening), house: None, room: Some(4), ..Default::default() };
    moving.render(&ui);
    shot(&window, &ui, 1000, 640, &dir.join("garage-opening.png"));
    screen.room = Some(2);

    // After a merge: one lamp, two routes.
    let mut merged = sample::home();
    let office = merged.devices.iter().position(|d| d.id == 12).unwrap();
    let c4 = merged.devices.remove(office).entities.remove(0);
    merged.devices.iter_mut().find(|d| d.id == 3).unwrap().entities.push(c4);
    let mut after = Screen { home: Some(merged), house: None, room: Some(2), ..Default::default() };
    after.render(&ui);
    after.open_menu(&ui, 3);
    shot(&window, &ui, 1000, 640, &dir.join("menu.png"));
    ui.set_menu_part(DeviceMenuPart::Move);
    shot(&window, &ui, 1000, 760, &dir.join("menu-move.png"));
    shot(&window, &ui, 400, 820, &dir.join("menu-move-phone.png"));
    ui.set_menu_open(false);

    screen.render(&ui);
    screen.automations = Some(sample::automations());
    screen.open_room_menu(&ui, 3);
    shot(&window, &ui, 1000, 640, &dir.join("room-menu.png"));
    shot(&window, &ui, 400, 820, &dir.join("room-menu-phone.png"));
    // "Advanced", in a room with a TV and the rule on.
    let mut greets = Screen { home: Some(sample::home()), room: Some(2), automations: Some(sample::automations()), ..Default::default() };
    greets.automations.as_mut().unwrap().room_rules.iter_mut().filter(|r| r.room_id == 2).for_each(|r| r.enabled = true);
    greets.render(&ui);
    greets.open_room_menu(&ui, 2);
    ui.set_room_menu_open(true);
    shot(&window, &ui, 360, 780, &dir.join("room-advanced-closed-phone.png"));
    greets.automations.as_mut().unwrap().room_rules.iter_mut().filter(|r| r.room_id == 2).for_each(|r| r.tv_welcome = Some(true));
    greets.open_room_menu(&ui, 2);
    ui.set_room_menu_advanced(true);
    shot(&window, &ui, 360, 780, &dir.join("room-advanced-phone.png"));
    shot(&window, &ui, 320, 560, &dir.join("room-advanced-narrow.png"));
    ui.set_room_menu_open(false);
    // A house with a basement: every floor below the top offers a height.
    let mut three = sample::home();
    three.floors.insert(0, arbitrator_api::Floor { id: 3, house_id: 1, name: "Basement".into(), level: Some(-1), height_m: Some(2.43) });
    three.rooms.iter_mut().find(|r| r.id == 4).unwrap().floor_id = Some(3);
    // Main's stairs not measured yet: its button asks for it.
    three.floors.iter_mut().find(|f| f.id == 1).unwrap().height_m = None;
    let mut basement = Screen { home: Some(three), house: None, room: Some(2), ..Default::default() };
    basement.render(&ui);
    basement.open_room_menu(&ui, 2);
    // A short phone screen: the menu scrolls instead of spilling out.
    shot(&window, &ui, 360, 600, &dir.join("room-menu-short-phone.png"));
    // "Manage floor".
    ui.set_room_menu_flooring(true);
    shot(&window, &ui, 400, 820, &dir.join("room-menu-floors-phone.png"));
    ui.set_room_menu_open(false);
    ui.set_page(Page::More);
    shot(&window, &ui, 360, 700, &dir.join("more-height-missing-phone.png"));
    ui.set_page(Page::Floors);
    shot(&window, &ui, 320, 560, &dir.join("floors-narrow.png"));
    // Dragging Basement up a row.
    ui.set_drag_index(2);
    ui.set_drag_dy(-50.0);
    shot(&window, &ui, 360, 780, &dir.join("floors-drag-phone.png"));
    ui.set_drag_index(-1);
    ui.set_drag_dy(0.0);
    // Basement's stairs saved: Next moves on to Main's.
    ui.set_height_index(2);
    ui.set_height_floor(3);
    ui.set_height_edit("2.43".into());
    ui.set_height_note("Measured 2.43 m and saved.".into());
    ui.set_can_measure_height(true);
    shot(&window, &ui, 400, 820, &dir.join("floor-height-next-phone.png"));
    ui.set_height_floor(0);
    ui.set_height_note("".into());
    screen.render(&ui);
    // The stairs height editor, measuring on a phone.
    ui.set_height_index(1);
    ui.set_height_floor(1);
    ui.set_height_edit("2.60".into());
    ui.set_can_measure_height(true);
    shot(&window, &ui, 1000, 640, &dir.join("floor-height.png"));
    ui.set_measure_state(2);
    ui.set_measure_status("+2.4 m. Stand still: 12 of 30 s.".into());
    shot(&window, &ui, 400, 820, &dir.join("floor-height-measuring-phone.png"));
    ui.set_measure_state(0);
    ui.set_height_edit("2.43".into());
    ui.set_height_note("Measured 2.43 m and saved.".into());
    shot(&window, &ui, 400, 820, &dir.join("floor-height-saved-phone.png"));
    ui.set_height_note("".into());
    ui.set_height_floor(0);
    ui.set_can_measure_height(false);
    ui.set_page(Page::Home);

    // Where the room ends, and the values behind it in a debug build.
    ui.set_person_name("Alex".into());
    ui.set_debug_build(true);
    screen.open_room_menu(&ui, 2);
    shot(&window, &ui, 360, 700, &dir.join("room-menu-edge-phone.png"));
    ui.set_room_menu_sensors(true);
    shot(&window, &ui, 400, 1100, &dir.join("sensor-values-tall.png"));
    shot(&window, &ui, 1000, 760, &dir.join("sensor-values.png"));
    ui.invoke_open_edge(0);
    ui.set_edge_db(6.0);
    let since = |room: &str, ago_s| arbitrator_api::RoomSince { room: room.into(), ago_s };
    screen.edge_trail = [-4.0, -1.0, 3.0, -2.0, -9.0, -15.0].into();
    screen.render(&ui);
    screen.show_tried(&ui, &arbitrator_api::EdgeTried {
        saved: vec![since("Living Room", 580), since("Kitchen", 420), since("Living Room", 130)],
        tried: vec![since("Living Room", 580), since("Kitchen", 380), since("Living Room", 210), since("Kitchen", 170), since("Living Room", 150)],
    });
    shot(&window, &ui, 360, 700, &dir.join("room-edge-phone.png"));
    shot(&window, &ui, 320, 560, &dir.join("room-edge-narrow.png"));
    shot(&window, &ui, 1000, 760, &dir.join("room-edge.png"));
    ui.set_room_menu_open(false);
    ui.set_debug_build(false);
    ui.set_person_name("Sam".into());

    // Merging: pick the room to merge into, then confirm.
    screen.open_room_menu(&ui, 2);
    ui.set_room_menu_merging(true);
    shot(&window, &ui, 1000, 760, &dir.join("room-merge.png"));
    ui.set_room_menu_merge_into(1);
    ui.set_room_menu_merge_name("Kitchen".into());
    shot(&window, &ui, 1000, 760, &dir.join("room-merge-confirm.png"));
    ui.set_room_menu_merge_into(0);
    ui.set_room_menu_open(false);

    // Automations have their own page.
    screen.automations = Some(sample::automations());
    ui.set_page(Page::Automations);
    screen.render(&ui);
    shot(&window, &ui, 1000, 720, &dir.join("automations.png"));
    shot(&window, &ui, 360, 700, &dir.join("automations-phone.png"));
    // Tap, on the page as it was last drawn.
    let tap = |x: f32, y: f32| {
        let (position, button) = (LogicalPosition::new(x, y), PointerEventButton::Left);
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    // Everything on it that opens, from the bottom up so the lines above stay.
    shot(&window, &ui, 360, 1500, &dir.join("automations-tall-phone.png"));
    for y in [520.0, 446.0, 234.0, 120.0] {
        tap(100.0, y);
    }
    shot(&window, &ui, 360, 1500, &dir.join("automations-open-phone.png"));
    shot(&window, &ui, 320, 1500, &dir.join("automations-open-narrow.png"));
    shot(&window, &ui, 1000, 1200, &dir.join("automations-open.png"));
    ui.set_page(Page::Home);
    shot(&window, &ui, 360, 700, &dir.join("phone-small.png"));
    ui.set_page(Page::Automations);
    let tpl = arbitrator_app::view::automation_template(
        "room_light_on",
        screen.home.as_ref().unwrap(),
        &["Alex".into()],
        &[],
        "Alex",
    );
    let tpl_gone = tpl.clone();
    screen.open_automation_editor(&ui, None, tpl);
    shot(&window, &ui, 1000, 780, &dir.join("automation-editor.png"));
    shot(&window, &ui, 400, 820, &dir.join("automation-editor-phone.png"));
    // A saved rule whose room and person are gone keeps them, marked.
    let mut gone = tpl_gone;
    gone.trigger = arbitrator_api::AutomationTrigger::RoomLeave { person: "Robin".into(), room: "Shed".into(), for_s: 0 };
    gone.conditions = vec![arbitrator_api::AutomationCondition::RoomEmpty { room: "Shed".into() }];
    screen.open_automation_editor(&ui, Some("arbitrator_shed".into()), gone);
    shot(&window, &ui, 400, 820, &dir.join("automation-editor-missing-phone.png"));
    ui.set_auto_editor_open(false);

    screen.render(&ui);
    ui.set_page(Page::People);
    shot(&window, &ui, 1000, 640, &dir.join("people.png"));
    shot(&window, &ui, 320, 560, &dir.join("people-narrow.png"));
    shot(&window, &ui, 360, 700, &dir.join("people-phone.png"));
    // The phone not heard lately, then someone in a room the app doesn't have.
    shot(&window, &ui, 360, 900, &dir.join("people-tall-phone.png"));
    tap(100.0, 337.0);
    tap(100.0, 260.0);
    shot(&window, &ui, 360, 1100, &dir.join("people-open-phone.png"));
    shot(&window, &ui, 320, 1100, &dir.join("people-open-narrow.png"));
    // Which phone says whether someone is home.
    ui.on_ask_home({
        let ui = ui.as_weak();
        move |name| ui.unwrap().set_home_away(arbitrator_app::home_away_item(&name, Ok(sample::home_people())))
    });
    // Someone the app knows: rename, home and away, readings, remove.
    tap(100.0, 120.0);
    for (x, y, name) in [(60.0, 250.0, "rename"), (160.0, 250.0, "home"), (80.0, 292.0, "signals"), (180.0, 292.0, "remove")] {
        shot(&window, &ui, 360, 900, &dir.join("people-tall-phone.png"));
        tap(x, y);
        shot(&window, &ui, 360, 700, &dir.join(format!("people-{name}-phone.png")));
    }
    shot(&window, &ui, 1000, 640, &dir.join("people-open.png"));
    // Someone whose phone doesn't say where it is.
    let mut quiet = sample::home_people();
    (quiet.people[0].home, quiet.phones[0].home) = (None, None);
    shot(&window, &ui, 360, 900, &dir.join("people-tall-phone.png"));
    tap(160.0, 250.0);
    ui.set_home_away(arbitrator_app::home_away_item("Alex", Ok(quiet)));
    shot(&window, &ui, 360, 900, &dir.join("people-home-unknown-phone.png"));

    // A room scanner with a problem: on Home, on People, and in its room's menu.
    let mut trouble = Screen { home: Some(sample::home()), room: Some(2), presence: Some(sample::presence()), presence_fresh: true, ..Default::default() };
    let p = trouble.presence.as_mut().unwrap();
    p.scanners[0].last_report_s = 1500;
    p.troubles = vec![arbitrator_api::ScannerTrouble { room: "Bedroom".into(), silent: true, dropouts: 0, last_report_s: Some(1500) }];
    ui.set_page(Page::Home);
    trouble.render(&ui);
    shot(&window, &ui, 400, 820, &dir.join("scanner-trouble-phone.png"));
    shot(&window, &ui, 1000, 640, &dir.join("scanner-trouble.png"));
    ui.set_all_rooms(true);
    shot(&window, &ui, 320, 560, &dir.join("scanner-trouble-rooms-narrow.png"));
    ui.set_all_rooms(false);
    trouble.open_room_menu(&ui, 3);
    shot(&window, &ui, 400, 820, &dir.join("scanner-trouble-room-phone.png"));
    ui.set_room_menu_open(false);
    ui.set_page(Page::People);
    shot(&window, &ui, 400, 820, &dir.join("scanner-trouble-people-phone.png"));
    trouble.presence.as_mut().unwrap().troubles.push(arbitrator_api::ScannerTrouble { room: "Office".into(), silent: false, dropouts: 4, last_report_s: Some(9) });
    trouble.render(&ui);
    shot(&window, &ui, 320, 560, &dir.join("scanner-trouble-people-narrow.png"));
    screen.render(&ui);

    ui.set_page(Page::Tracking);
    ui.set_person_name("Alex".into());
    screen.render(&ui);
    shot(&window, &ui, 1000, 680, &dir.join("debug.png"));
    shot(&window, &ui, 1280, 760, &dir.join("debug-wide.png"));
    shot(&window, &ui, 400, 820, &dir.join("debug-phone.png"));
    shot(&window, &ui, 360, 700, &dir.join("debug-short-phone.png"));
    // Its lists, from the bottom up.
    for y in [560.0, 496.0, 430.0, 356.0] {
        tap(100.0, y);
    }
    shot(&window, &ui, 360, 2300, &dir.join("debug-open-phone.png"));
    for y in [356.0, 430.0, 496.0, 560.0] {
        tap(100.0, y);
        shot(&window, &ui, 360, 700, &dir.join("debug-short-phone.png"));
    }
    ui.set_mark_state("listening".into());
    ui.set_mark_room("Bedroom".into());
    // "Choose rooms".
    shot(&window, &ui, 400, 820, &dir.join("debug-marking-phone.png"));
    tap(340.0, 148.0);
    shot(&window, &ui, 400, 820, &dir.join("debug-choose-phone.png"));
    ui.set_mark_state("".into());
    ui.set_person_name("".into());
    screen.render(&ui);

    // The first launch, step by step: without an address in the build, then with.
    ui.set_server_url("".into());
    arbitrator_app::setup::show(&ui, SetupStep::Connect);
    shot(&window, &ui, 360, 700, &dir.join("setup-address-phone.png"));
    shot(&window, &ui, 320, 560, &dir.join("setup-address-narrow.png"));
    // Drawn anew, so the step starts with the address it has now.
    ui.set_setup_step(SetupStep::Name);
    shot(&window, &ui, 360, 700, &dir.join("setup-name-empty-phone.png"));
    ui.set_server_url("https://meathandler.example.net".into());
    arbitrator_app::setup::show(&ui, SetupStep::Connect);
    ui.set_error_code("unauthorized".into());
    shot(&window, &ui, 360, 700, &dir.join("setup-refused-phone.png"));
    ui.set_error_code("".into());
    ui.set_setup_names(slint::ModelRc::new(slint::VecModel::from(vec![slint::SharedString::from("Alex"), "Sam".into(), "Robin Hill".into()])));
    ui.set_person_name("Alex".into());
    for (step, name) in [(SetupStep::Connect, "connect"), (SetupStep::Name, "name"), (SetupStep::Rooms, "rooms"), (SetupStep::Home, "home")] {
        ui.set_setup_step(step);
        shot(&window, &ui, 360, 700, &dir.join(format!("setup-{name}-phone.png")));
        shot(&window, &ui, 320, 560, &dir.join(format!("setup-{name}-narrow.png")));
        shot(&window, &ui, 1000, 640, &dir.join(format!("setup-{name}.png")));
    }
    ui.set_setup(false);
    // A stand-in, so a screenshot never shows the real address.
    ui.set_server_url("https://meathandler.example.net".into());
    ui.set_person_name("Enoch".into());
    ui.set_speech_out(true);
    ui.set_has_model_download(true);
    ui.set_model_size_mb(148);
    ui.set_voice_names(slint::ModelRc::new(slint::VecModel::from(vec![slint::SharedString::from("System default"), "Samantha (en-US)".into()])));
    ui.set_gate_known(true);
    ui.set_model_answers_all(true);
    ui.set_token("sample".into());
    ui.set_page(Page::More);
    shot(&window, &ui, 1000, 640, &dir.join("more.png"));
    ui.set_page(Page::Settings);
    shot(&window, &ui, 1000, 900, &dir.join("settings.png"));
    ui.set_model_downloading(true);
    ui.set_model_done_mb(61);
    ui.set_is_android(true);
    ui.set_home_watch(true);
    ui.set_car_name("EV6".into());
    shot(&window, &ui, 360, 1500, &dir.join("settings-downloading-phone.png"));
    ui.set_model_downloading(false);
    ui.set_model_ready(true);
    ui.set_add_code("ABCD-EFGH".into());
    shot(&window, &ui, 360, 1700, &dir.join("settings-phone.png"));
    ui.set_add_code("".into());

    // Push-to-talk: the conversation.
    ui.set_can_listen(true);
    let cards = slint::VecModel::from(vec![
        arbitrator_app::ExchangeItem {
            you: "turn on the desk lamp".into(),
            reply: "Done, the desk lamp is on.".into(),
            ok: true,
            detail: "matcher · turn_on light.desk_lamp · room Office · 140 ms".into(),
            can_refresh: false,
            from_model: false,
        },
        arbitrator_app::ExchangeItem {
            you: "turn on the patio heater".into(),
            reply: "I don't know a patio heater.".into(),
            ok: false,
            detail: "llm · in Office, no devices there · 2310 ms".into(),
            can_refresh: true,
            from_model: true,
        },
    ]);
    ui.set_exchanges(slint::ModelRc::new(cards));
    ui.set_page(Page::Talk);
    ui.set_voice_phase("listening".into());
    ui.set_voice_level(0.6);
    shot(&window, &ui, 1000, 680, &dir.join("talk.png"));
    ui.set_voice_phase("idle".into());
    shot(&window, &ui, 400, 820, &dir.join("talk-phone.png"));
}
