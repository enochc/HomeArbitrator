//! Renders the app with the sample home to PNGs, at desktop and phone widths,
//! with Slint's software renderer. No display or server needed:
//!
//!     cargo run -p arbitrator-app --example screenshot -- target/shots

use std::rc::Rc;

use arbitrator_app::{sample, AppWindow, Screen};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize};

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
        presence_note: String::new(),
        telemetry,
        debug_filter: "all".into(),
    };
    ui.set_live_active(true);
    ui.set_poll_interval_s(2);
    screen.render(&ui);
    shot(&window, &ui, 1000, 640, &dir.join("desktop.png"));
    shot(&window, &ui, 400, 820, &dir.join("phone.png"));
    shot(&window, &ui, 330, 700, &dir.join("narrow.png"));
    ui.set_dup_choosing(true);
    shot(&window, &ui, 1000, 640, &dir.join("choose-name.png"));
    ui.set_dup_choosing(false);
    screen.room = Some(3);
    screen.render(&ui);
    shot(&window, &ui, 1000, 640, &dir.join("fan.png"));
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
    ui.set_menu_open(false);

    screen.render(&ui);
    screen.open_room_menu(&ui, 3);
    shot(&window, &ui, 1000, 640, &dir.join("room-menu.png"));
    shot(&window, &ui, 400, 820, &dir.join("room-menu-phone.png"));
    ui.set_room_menu_open(false);

    // Merging: pick the room to merge into, then confirm.
    screen.open_room_menu(&ui, 2);
    shot(&window, &ui, 1000, 760, &dir.join("room-merge.png"));
    ui.set_room_menu_merge_into(1);
    ui.set_room_menu_merge_name("Kitchen".into());
    shot(&window, &ui, 1000, 760, &dir.join("room-merge-confirm.png"));
    ui.set_room_menu_merge_into(0);
    ui.set_room_menu_open(false);

    // Home Assistant automations, listed apart from rooms.
    screen.room = Some(arbitrator_app::view::AUTOMATIONS);
    screen.render(&ui);
    shot(&window, &ui, 1000, 640, &dir.join("automations.png"));
    shot(&window, &ui, 400, 820, &dir.join("automations-phone.png"));
    screen.room = Some(2);

    screen.render(&ui);
    ui.set_people_open(true);
    shot(&window, &ui, 1000, 640, &dir.join("people.png"));
    shot(&window, &ui, 400, 820, &dir.join("people-phone.png"));
    shot(&window, &ui, 1000, 1200, &dir.join("people-tall.png"));
    ui.set_people_open(false);

    ui.set_debug_open(true);
    shot(&window, &ui, 1000, 680, &dir.join("debug.png"));
    shot(&window, &ui, 400, 820, &dir.join("debug-phone.png"));
    ui.set_debug_open(false);

    ui.set_settings_open(true);
    // A stand-in, so a screenshot never shows the real address.
    ui.set_server_url("https://meathandler.example.net".into());
    shot(&window, &ui, 1000, 640, &dir.join("settings.png"));
}
