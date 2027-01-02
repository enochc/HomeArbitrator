//! Drives the real window without a display: keys and taps go in, and the
//! window's properties say what is open.

use std::rc::Rc;

use arbitrator_api::ActionRequest;
use arbitrator_app::{applog, handle_event, home_away_item, sample, show_log, worker::{Event, Target}, AppWindow, setup, DeviceMenuPart, Page, Screen, SetupStep};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent, WindowEventDispatchResult};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize, SharedString};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

/// A phone-sized window showing the sample home. Each test has its own thread,
/// and Slint keeps one platform per thread.
fn phone() -> (AppWindow, Screen) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    let mut screen = Screen { home: Some(sample::home()), room: Some(2), presence: Some(sample::presence()), ..Default::default() };
    screen.render(&ui);
    window.set_size(PhysicalSize::new(400, 820));
    ui.show().unwrap();
    settle();
    (ui, screen)
}

/// Let bindings, `changed` handlers and `if` branches catch up.
fn settle() {
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
    }
}

fn tap(ui: &AppWindow, x: f32, y: f32) {
    let (position, button) = (LogicalPosition::new(x, y), PointerEventButton::Left);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
    settle();
}

/// Tap down a column until something happens; where that was. Text is drawn in
/// the computer's own font, so what stands below or beside some is not in the
/// same place everywhere. A tap on a line that folds counts too: keep `ys` off
/// those.
fn find(ui: &AppWindow, x: f32, mut ys: impl Iterator<Item = i32>, happened: impl Fn() -> bool) -> Option<i32> {
    ys.find(|y| {
        tap(ui, x, *y as f32);
        happened()
    })
}

/// Hold a finger down at `from`, move it to `to` and let go there.
fn drag(ui: &AppWindow, from: (f32, f32), to: (f32, f32)) {
    let (from, to, button) = (LogicalPosition::new(from.0, from.1), LogicalPosition::new(to.0, to.1), PointerEventButton::Left);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: from });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position: from, button });
    // A finger's press only gets past a scrolling page after a moment.
    std::thread::sleep(std::time::Duration::from_millis(110));
    settle();
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: to });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position: to, button });
    settle();
}

/// Press a key; whether the app used it. Android leaves the app when Back isn't.
fn press(ui: &AppWindow, key: impl Into<SharedString>) -> bool {
    let text = key.into();
    let used = ui.window().dispatch_event_with_result(WindowEvent::KeyPressed { text: text.clone() }).unwrap();
    ui.window().dispatch_event(WindowEvent::KeyReleased { text });
    settle();
    used == WindowEventDispatchResult::Accepted
}

#[test]
fn connection_errors_go_when_the_connection_is_back() {
    let (ui, mut screen) = phone();
    let mut after = |code: &str, event: Event| {
        handle_event(&ui, &mut screen, Event::Error { code: code.into(), detail: "".into() });
        assert_eq!(ui.get_error_code(), code);
        handle_event(&ui, &mut screen, event);
        ui.get_error_code().to_string()
    };
    for code in ["network", "arbitrator_unreachable"] {
        assert_eq!(after(code, Event::Reached), "");
        assert_eq!(after(code, Event::Presence { result: Ok(sample::presence()), latency_ms: 5 }), "");
        let down = Err(("network".into(), "".into()));
        assert_eq!(after(code, Event::Presence { result: down, latency_ms: 5 }), code);
    }
    // The server answering says nothing about Home Assistant; its devices do.
    assert_eq!(after("source_unreachable", Event::Reached), "source_unreachable");
    assert_eq!(after("source_unreachable", Event::Changed(vec![sample::home().devices.remove(0)])), "");
    // Problems a connection doesn't solve stay.
    for code in ["save_failed", "unauthorized", "some_lights"] {
        assert_eq!(after(code, Event::Reached), code);
    }
}

#[test]
fn back_closes_one_layer_at_a_time() {
    let (ui, screen) = phone();
    // The fan has controls, so its settings are one page further.
    screen.open_menu(&ui, 13);
    ui.set_menu_part(DeviceMenuPart::Move);
    settle();
    for part in [DeviceMenuPart::Settings, DeviceMenuPart::Controls] {
        assert!(press(&ui, Key::Back));
        assert!(ui.get_menu_open() && ui.get_menu_part() == part);
    }
    assert!(press(&ui, Key::Back));
    assert!(!ui.get_menu_open());

    screen.open_room_menu(&ui, 3);
    ui.set_room_menu_merging(true);
    ui.set_room_menu_merge_into(1);
    settle();
    assert!(press(&ui, Key::Back));
    assert!(ui.get_room_menu_merging() && ui.get_room_menu_merge_into() == 0);
    assert!(press(&ui, Key::Back));
    assert!(ui.get_room_menu_open() && !ui.get_room_menu_merging());
    assert!(press(&ui, Key::Back));
    assert!(!ui.get_room_menu_open());

    // From a page to where it was opened, then Home, all rooms, and out.
    ui.set_page(Page::Settings);
    settle();
    assert!(press(&ui, Key::Escape));
    assert!(ui.get_page() == Page::More);
    assert!(press(&ui, Key::Back));
    assert!(ui.get_page() == Page::Home && !ui.get_all_rooms());
    assert!(press(&ui, Key::Back));
    assert!(ui.get_all_rooms());
    assert!(!press(&ui, Key::Back), "nothing left, so Android may leave the app");
}

#[test]
fn a_touch_beside_a_tall_menu_does_not_close_it() {
    let (ui, screen) = phone();
    let beside = 6.0;
    // Room settings are taller than a phone on its side: a drag beside them scrolls
    // them, and neither that nor a tap closes them.
    ui.window().set_size(PhysicalSize::new(780, 336));
    screen.open_room_menu(&ui, 2);
    settle();
    tap(&ui, beside, 180.0);
    assert!(ui.get_room_menu_open());
    let before = ui.window().take_snapshot().unwrap();
    drag(&ui, (beside, 250.0), (beside, 150.0));
    assert!(ui.get_room_menu_open());
    assert!(ui.window().take_snapshot().unwrap().as_bytes() != before.as_bytes(), "it scrolled");
    assert!(press(&ui, Key::Back));
    assert!(!ui.get_room_menu_open());

    // A small menu still closes that way.
    ui.window().set_size(PhysicalSize::new(400, 820));
    screen.open_menu(&ui, 13);
    settle();
    tap(&ui, beside, 240.0);
    assert!(!ui.get_menu_open());

    // The automation editor holds unsaved work.
    ui.set_auto_editor_open(true);
    settle();
    tap(&ui, beside, 240.0);
    assert!(ui.get_auto_editor_open());
}

#[test]
fn back_still_works_after_a_text_box_had_the_keyboard() {
    let (ui, screen) = phone();
    screen.open_room_menu(&ui, 3);
    settle();
    // "Rename" puts the keyboard in the box, with the old name selected.
    assert!(!press(&ui, "x"), "nothing to type in yet");
    let renaming = || {
        // "Manage floor" is above it.
        ui.set_room_menu_flooring(false);
        ui.get_room_menu_renaming()
    };
    find(&ui, 330.0, (300..540).step_by(8), renaming).expect("no \"Rename\" button");
    assert!(press(&ui, "x"));
    assert_eq!(ui.get_room_menu_edit_name(), "x");
    let renamed = Rc::new(std::cell::RefCell::new(None));
    ui.on_rename_room({
        let renamed = renamed.clone();
        move |id, name| *renamed.borrow_mut() = Some((id, name.to_string()))
    });
    assert!(press(&ui, Key::Back), "Back reaches the app from inside the text box");
    assert!(ui.get_room_menu_open() && !ui.get_room_menu_renaming());
    ui.set_room_menu_renaming(true);
    settle();
    assert!(press(&ui, "D") && press(&ui, "e") && press(&ui, "n") && press(&ui, Key::Return));
    assert_eq!(renamed.borrow_mut().take(), Some((3, "Den".to_string())));
    assert!(!ui.get_room_menu_renaming());
    assert!(press(&ui, Key::Back), "Back works once that box is gone");
    assert!(!ui.get_room_menu_open());

    ui.set_page(Page::Settings);
    settle();
    assert!(press(&ui, Key::Back), "Back works once that box is gone");
    assert!(ui.get_page() == Page::More);
}

#[test]
fn an_action_locks_only_its_own_device() {
    let (ui, mut screen) = phone();
    let busy = |ui: &AppWindow| ui.get_devices().iter().filter(|d| d.busy).map(|d| d.id).collect::<Vec<_>>();
    screen.open_menu(&ui, 3);
    // Two in a row: the first one ending doesn't free the device.
    screen.set_acting(&ui, Target::Device(3), true);
    screen.set_acting(&ui, Target::Device(3), true);
    screen.set_acting(&ui, Target::Device(3), false);
    assert_eq!(busy(&ui), [3]);
    assert!(ui.get_menu_busy());
    // Still locked when the list is drawn again, or its menu opened again.
    screen.render(&ui);
    screen.open_menu(&ui, 4);
    assert_eq!(busy(&ui), [3]);
    assert!(!ui.get_menu_busy());
    screen.set_acting(&ui, Target::Device(3), false);
    assert!(busy(&ui).is_empty());
}

#[test]
fn a_slider_stays_where_it_was_left() {
    let (ui, mut screen) = phone();
    let asked = Rc::new(std::cell::RefCell::new(None));
    ui.on_device_action({
        let asked = asked.clone();
        move |id, _, action, value| *asked.borrow_mut() = Some((id, action.to_string(), value))
    });
    let lamp = |ui: &AppWindow| ui.get_devices().iter().find(|d| d.id == 3).unwrap();
    // The lamp's brightness, three quarters along.
    tap(&ui, 252.0, 312.0);
    let (id, action, value) = asked.borrow_mut().take().unwrap();
    assert_eq!((id, action.as_str()), (3, "set_brightness"));
    assert!((70.0..80.0).contains(&value), "{value}");

    let req = |value: f64| arbitrator_api::ActionRequest { action: action.clone(), value: Some(value), ..Default::default() };
    screen.ask(&ui, Target::Device(3), req(75.0));
    screen.set_acting(&ui, Target::Device(3), true);
    assert_eq!((lamp(&ui).level, lamp(&ui).busy), (75, true));
    screen.render(&ui);
    assert_eq!(lamp(&ui).level, 75, "still, when everything is drawn again");
    // It failed: back to what the server says.
    screen.set_acting(&ui, Target::Device(3), false);
    assert_eq!((lamp(&ui).level, lamp(&ui).busy), (50, false));
}

#[test]
fn the_main_light_switches_the_rooms_lights_together() {
    let (ui, mut screen) = phone();
    let asked = Rc::new(std::cell::RefCell::new(None));
    ui.on_room_lights({
        let asked = asked.clone();
        move |room, action, value| *asked.borrow_mut() = Some((room, action.to_string(), value))
    });
    let tile = |ui: &AppWindow, id: i32| ui.get_devices().iter().find(|d| d.id == id).unwrap();
    let row = |ui: &AppWindow| ui.get_floors().iter().flat_map(|f| f.rooms.iter().collect::<Vec<_>>()).find(|r| r.id == 2).unwrap();
    assert_eq!((ui.get_room_light().on, ui.get_room_light().lights, ui.get_room_light().level), (2, 2, 50));

    // Anywhere on its top is the switch.
    tap(&ui, 150.0, 146.0);
    assert_eq!(asked.borrow_mut().take(), Some((2, "turn_off".to_string(), 0.0)));
    let req = |action: &str, value: Option<f64>| arbitrator_api::ActionRequest { action: action.into(), value, ..Default::default() };
    screen.ask(&ui, Target::Room(2), req("turn_off", None));
    screen.set_acting(&ui, Target::Room(2), true);
    // Off at once, here, on each light and in the list. The TV is left alone.
    assert_eq!((ui.get_room_light().on, ui.get_room_light().busy, row(&ui).light.on), (0, true, 0));
    assert_eq!([3, 12, 17].map(|id| (tile(&ui, id).on, tile(&ui, id).busy)), [(false, true), (false, true), (true, false)]);
    settle();
    tap(&ui, 150.0, 146.0);
    assert!(asked.borrow().is_none(), "one at a time");

    // The answer: one went off, the other didn't.
    let mut lamp = screen.home.as_ref().unwrap().devices.iter().find(|d| d.id == 3).unwrap().clone();
    lamp.entities[0].state.as_mut().unwrap().value = "off".into();
    screen.set_device(lamp, 1);
    screen.set_acting(&ui, Target::Room(2), false);
    screen.render(&ui);
    assert_eq!((ui.get_room_light().on, ui.get_room_light().busy, row(&ui).light.on), (1, false, 1));
    assert_eq!([3, 12].map(|id| (tile(&ui, id).on, tile(&ui, id).busy)), [(false, false), (true, false)]);

    // A tap on one light shows on the main switch too.
    screen.ask(&ui, Target::Device(3), req("set_brightness", Some(80.0)));
    assert_eq!((ui.get_room_light().on, ui.get_room_light().level), (2, 80));
}

#[test]
fn a_room_in_the_list_has_its_own_light_button() {
    let (ui, _screen) = phone();
    let (asked, picked) = (Rc::new(std::cell::RefCell::new(None)), Rc::new(std::cell::Cell::new(0)));
    ui.on_room_lights({
        let asked = asked.clone();
        move |room, action, _| *asked.borrow_mut() = Some((room, action.to_string()))
    });
    ui.on_select_room({
        let picked = picked.clone();
        move |id| picked.set(id)
    });
    ui.set_all_rooms(true);
    settle();
    // The bulb in the first row (the Bedroom, its fan's light on), then its name.
    tap(&ui, 324.0, 130.0);
    assert_eq!((asked.borrow_mut().take(), picked.get()), (Some((3, "turn_off".to_string())), 0));
    tap(&ui, 100.0, 130.0);
    assert_eq!((asked.borrow_mut().take(), picked.get()), (None, 3));
}

#[test]
fn room_tracking_scrolls_to_its_end_on_a_small_phone() {
    let (ui, mut screen) = phone();
    let (polled, filter) = (Rc::new(std::cell::Cell::new(0)), Rc::new(std::cell::RefCell::new(String::new())));
    ui.on_poll_presence_now({
        let polled = polled.clone();
        move || polled.set(polled.get() + 1)
    });
    ui.on_set_debug_filter({
        let filter = filter.clone();
        move |f| *filter.borrow_mut() = f.to_string()
    });
    ui.window().set_size(PhysicalSize::new(360, 700));
    ui.set_page(Page::Tracking);
    settle();
    // The log is the last list. Opened first, it leaves the lines above in place.
    let page = |ui: &AppWindow| ui.window().take_snapshot().unwrap().as_bytes().to_vec();
    let folded = page(&ui);
    tap(&ui, 100.0, 560.0);
    assert!(page(&ui) != folded, "the event log opened");
    // "Update now" is inside the screen: at the end of the line with a narrow
    // font, on a line of its own with a wide one.
    tap(&ui, 100.0, 356.0);
    let update_now = |x, from: i32, to| find(&ui, x, (from..to).step_by(8), || polled.get() == 1);
    update_now(290.0, 384, 400).or_else(|| update_now(80.0, 400, 480)).expect("no \"Update now\"");

    // "Errors" is the last filter of the log, at the end of the page.
    let position = LogicalPosition::new(180.0, 400.0);
    for _ in 0..30 {
        ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -200.0 });
    }
    settle();
    // The next reading leaves the page where it is, with the log still open.
    screen.render(&ui);
    settle();
    // From below, as the line above the filters folds the log.
    find(&ui, 240.0, (500..620).rev().step_by(8), || !filter.borrow().is_empty()).expect("no \"Errors\"");
    assert_eq!(filter.borrow().as_str(), "error");
}

#[test]
fn a_device_menu_starts_with_its_controls() {
    let (ui, screen) = phone();
    let actions = |rows: slint::ModelRc<arbitrator_app::ControlItem>| rows.iter().map(|c| c.action.to_string()).collect::<Vec<_>>();
    screen.open_menu(&ui, 13);
    settle();
    assert!(ui.get_menu_part() == DeviceMenuPart::Controls);
    // Correcting a light shown backwards is no control: it waits in the settings.
    assert!(!actions(ui.get_menu_controls()).contains(&"set_believed_on".to_string()));
    assert_eq!(actions(ui.get_menu_fixes()), ["set_believed_on"]);
    find(&ui, 200.0, (580..680).step_by(8), || ui.get_menu_part() == DeviceMenuPart::Settings).expect("no \"Device settings\"");
    // The home changing underneath leaves it on the same page.
    screen.open_menu(&ui, 13);
    assert!(ui.get_menu_part() == DeviceMenuPart::Settings && ui.get_menu_room() == "Bedroom");
    // Closed there, it opens on the controls again.
    ui.set_menu_open(false);
    screen.open_menu(&ui, 13);
    assert!(ui.get_menu_part() == DeviceMenuPart::Controls);

    // Nothing to control: its settings at once, and Back closes them.
    ui.set_menu_open(false);
    screen.open_menu(&ui, 2);
    settle();
    assert!(ui.get_menu_part() == DeviceMenuPart::Settings);
    assert!(press(&ui, Key::Back));
    assert!(!ui.get_menu_open());
}

#[test]
fn the_floors_wait_behind_a_button_in_the_room_settings() {
    let (ui, screen) = phone();
    screen.open_room_menu(&ui, 3);
    settle();
    assert_eq!((ui.get_room_menu_floor_name().as_str(), ui.get_room_menu_flooring()), ("Upstairs", false));
    find(&ui, 308.0, (290..560).step_by(8), || ui.get_room_menu_flooring()).expect("no \"Manage floor\" button");
    assert!(ui.get_room_menu_open());

    // A change to the home keeps the floors open. Back goes to the room, then closes.
    screen.open_room_menu(&ui, 3);
    settle();
    assert!(ui.get_room_menu_flooring());
    assert!(press(&ui, Key::Back));
    assert!(ui.get_room_menu_open() && !ui.get_room_menu_flooring());
    assert!(press(&ui, Key::Back));
    assert!(!ui.get_room_menu_open() && !ui.get_dialog_open());

    // Closed from the floors, it opens on the room again.
    screen.open_room_menu(&ui, 3);
    ui.set_room_menu_flooring(true);
    ui.set_room_menu_open(false);
    settle();
    assert!(!ui.get_dialog_open());
    screen.open_room_menu(&ui, 3);
    assert!(!ui.get_room_menu_flooring());

    // From there to the whole house's floors and stairs, and Back to the room.
    ui.set_room_menu_flooring(true);
    settle();
    find(&ui, 340.0, (330..560).step_by(8), || ui.get_page() == Page::Floors).expect("no way to Floors and stairs");
    settle();
    assert!(!ui.get_room_menu_open());
    assert!(press(&ui, Key::Back));
    assert!(ui.get_page() == Page::Home && !ui.get_all_rooms());
}

#[test]
fn lights_at_sunset_are_switched_in_the_room_settings() {
    let (ui, mut screen) = phone();
    screen.automations = Some(sample::automations());
    let home = sample::home();
    let room = |name: &str| home.rooms.iter().find(|r| r.name == name).unwrap().id;
    let asked = Rc::new(std::cell::RefCell::new(None));
    ui.on_set_lights_at_sunset({
        let asked = asked.clone();
        move |room, on| *asked.borrow_mut() = Some((room as i64, on))
    });

    // Part of "Lights follow people": not there while that is off.
    screen.open_room_menu(&ui, room("Living Room"));
    assert!(!ui.get_room_menu_follow_on() && !ui.get_room_menu_sunset_known());

    let bedroom = room("Bedroom");
    screen.open_room_menu(&ui, bedroom);
    settle();
    assert!(ui.get_room_menu_sunset_known() && ui.get_room_menu_sunset_on());
    // From below the close button; a tap outside the menu closes it.
    find(&ui, 343.0, (240..400).step_by(8), || asked.borrow().is_some()).expect("no sunset switch");
    assert_eq!(*asked.borrow(), Some((bedroom, false)));

    // The server's answer reaches the open menu; an older server has no switch.
    let set = |screen: &mut Screen, v| screen.automations.as_mut().unwrap().room_rules.iter_mut().for_each(|r| r.at_sunset = v);
    set(&mut screen, Some(false));
    screen.open_room_menu(&ui, bedroom);
    assert!(ui.get_room_menu_sunset_known() && !ui.get_room_menu_sunset_on());
    set(&mut screen, None);
    screen.open_room_menu(&ui, bedroom);
    assert!(!ui.get_room_menu_sunset_known());
}

#[test]
fn the_tv_welcome_waits_behind_advanced() {
    let (ui, mut screen) = phone();
    screen.automations = Some(sample::automations());
    let home = sample::home();
    let room = |name: &str| home.rooms.iter().find(|r| r.name == name).unwrap().id;
    let asked = Rc::new(std::cell::RefCell::new(None));
    ui.on_set_tv_welcome({
        let asked = asked.clone();
        move |room, on| *asked.borrow_mut() = Some((room as i64, on))
    });
    let living = room("Living Room");
    // Part of "Lights follow people", in a room with a TV that shows messages.
    screen.open_room_menu(&ui, living);
    assert!(!ui.get_room_menu_welcome_known(), "the rule is off");
    screen.automations.as_mut().unwrap().room_rules.iter_mut().for_each(|r| r.enabled = true);
    screen.open_room_menu(&ui, room("Bedroom"));
    assert!(!ui.get_room_menu_welcome_known(), "no TV there");
    screen.open_room_menu(&ui, living);
    settle();
    assert!(ui.get_room_menu_welcome_known() && !ui.get_room_menu_welcome_on() && !ui.get_room_menu_advanced());

    find(&ui, 340.0, (200..460).step_by(8), || ui.get_room_menu_advanced()).expect("no Advanced");
    find(&ui, 343.0, (200..520).step_by(8), || asked.borrow().is_some() || !ui.get_room_menu_advanced());
    ui.set_room_menu_advanced(true);
    settle();
    if asked.borrow().is_none() {
        find(&ui, 343.0, (200..520).rev().step_by(8), || asked.borrow().is_some()).expect("no welcome switch");
    }
    assert_eq!(*asked.borrow(), Some((living, true)));

    // Closed again in the next room.
    screen.open_room_menu(&ui, room("Bedroom"));
    assert!(!ui.get_room_menu_advanced());
}

#[test]
fn a_message_is_typed_and_sent_to_the_tv() {
    const TV: i64 = 17;
    let (ui, mut screen) = phone();
    let sent = Rc::new(std::cell::RefCell::new(Vec::new()));
    ui.on_send_message({
        let sent = sent.clone();
        move |device, text| sent.borrow_mut().push((device as i64, text.to_string()))
    });
    screen.open_menu(&ui, 3);
    assert!(!ui.get_menu_shows_messages(), "a lamp has no screen");
    screen.open_menu(&ui, TV);
    assert!(ui.get_menu_shows_messages() && ui.get_menu_screen_on());
    ui.set_menu_part(DeviceMenuPart::Message);
    settle();
    // Nothing typed yet: nothing to send. Then the text box has the focus.
    press(&ui, Key::Return);
    for c in ["H", "i"] {
        press(&ui, c);
    }
    press(&ui, Key::Return);
    assert_eq!(*sent.borrow(), [(TV, "Hi".to_string())]);

    // Too long for the screen, or nobody watching: it stays here.
    ui.set_menu_message("x".repeat(501).into());
    press(&ui, Key::Return);
    ui.set_menu_message("Hi".into());
    let tv = |home: &mut arbitrator_api::Home, v: &str| {
        home.devices.iter_mut().find(|d| d.id == TV).unwrap().entities[0].state.as_mut().unwrap().value = v.into()
    };
    tv(screen.home.as_mut().unwrap(), "off");
    screen.open_menu(&ui, TV);
    settle();
    assert!(!ui.get_menu_screen_on());
    press(&ui, Key::Return);
    assert_eq!(sent.borrow().len(), 1);

    // Back leads to the TV's controls, and works again after that.
    assert!(press(&ui, Key::Escape));
    assert!(ui.get_menu_open() && ui.get_menu_part() == DeviceMenuPart::Controls);
    assert!(press(&ui, Key::Escape));
    assert!(!ui.get_menu_open());
}

#[test]
fn floors_are_dragged_into_order_on_their_own_page() {
    let (ui, mut screen) = phone();
    let placed = Rc::new(std::cell::RefCell::new(Vec::new()));
    ui.on_place_floor({
        let placed = placed.clone();
        move |floor, row| placed.borrow_mut().push((floor, row))
    });
    ui.set_page(Page::Floors);
    settle();
    let rows = |ui: &AppWindow| ui.get_floor_rows().iter().map(|f| (f.name.to_string(), f.rooms.to_string(), f.height.to_string())).collect::<Vec<_>>();
    let row = |name: &str, rooms: &str, height: &str| (name.to_string(), rooms.to_string(), height.to_string());
    assert_eq!(rows(&ui), [row("Upstairs", "Bedroom", ""), row("Main", "Kitchen, Living Room", "2.60")]);
    assert!(!ui.get_height_missing());

    // Upstairs, by its name, one row down.
    drag(&ui, (100.0, 172.0), (100.0, 236.0));
    assert_eq!(placed.borrow_mut().split_off(0), [(2, 1)]);
    // Let go where it was: nothing.
    drag(&ui, (100.0, 172.0), (100.0, 190.0));
    assert!(placed.borrow().is_empty());

    // The rows stay the same ones while the home changes under a finger.
    let before = ui.get_floor_rows();
    let mut home = sample::home();
    home.floors.iter_mut().find(|f| f.id == 1).unwrap().height_m = None;
    screen.set_home(home, 0);
    screen.render(&ui);
    assert!(ui.get_floor_rows() == before && ui.get_height_missing());
}

#[test]
fn stairs_are_measured_on_the_floors_page() {
    let (ui, mut screen) = phone();
    let cancelled = Rc::new(std::cell::Cell::new(0));
    ui.on_measure_cancel({
        let cancelled = cancelled.clone();
        move || cancelled.set(cancelled.get() + 1)
    });
    ui.set_page(Page::Floors);
    settle();
    find(&ui, 340.0, (140..300).step_by(8), || ui.get_height_floor() != 0).expect("no stairs button");
    assert_eq!((ui.get_height_floor(), ui.get_height_edit().as_str()), (1, "2.60"));
    // Another floor on top: still the same stairs.
    let mut home = sample::home();
    home.floors.push(arbitrator_api::Floor { id: 3, house_id: 1, name: "Attic".into(), level: Some(2), height_m: None });
    screen.set_home(home, 0);
    screen.render(&ui);
    assert_eq!((ui.get_height_floor(), ui.get_height_index()), (1, 2));

    // Back to the floors, then to More. Leaving stops the barometer.
    assert!(press(&ui, Key::Back));
    assert!(ui.get_page() == Page::Floors && ui.get_height_floor() == 0);
    assert_eq!(cancelled.get(), 1);
    ui.set_height_floor(1);
    settle();
    ui.set_page(Page::Talk);
    settle();
    assert_eq!((ui.get_height_floor(), cancelled.get()), (0, 2));
}

#[test]
fn an_answered_look_alike_leaves_the_screen() {
    let (ui, mut screen) = phone();
    let pair = |a, b| arbitrator_api::Duplicate { a, b, reason: "same_state".into() };
    screen.duplicates = vec![pair(3, 12)];
    screen.render(&ui);
    assert!(ui.get_dup_shown());
    assert_eq!(ui.get_look_alikes().row_count(), 1);
    screen.dismissed(12, 3);
    screen.render(&ui);
    assert!(!ui.get_dup_shown());
    assert_eq!(ui.get_look_alikes().row_count(), 0);
}

#[test]
fn an_older_home_does_not_undo_a_tap() {
    let (ui, mut screen) = phone();
    let before = screen.home.clone().unwrap();
    let name = |s: &Screen, id: i64| s.home.as_ref().unwrap().devices.iter().find(|d| d.id == id).unwrap().name.clone();
    let mut lamp = before.devices.iter().find(|d| d.id == 3).unwrap().clone();
    lamp.name = "Lamp, changed".into();
    // Action 1 ends while a home asked for before it is on its way.
    screen.set_device(lamp, 1);
    let mut home = before.clone();
    home.devices.iter_mut().find(|d| d.id == 4).unwrap().name = "Heating".into();
    screen.set_home(home, 0);
    screen.render(&ui);
    assert_eq!((name(&screen, 3).as_str(), name(&screen, 4).as_str()), ("Lamp, changed", "Heating"));
    // The next one knows about it.
    screen.set_home(before, 1);
    assert_eq!(name(&screen, 3), "Lamp");
}

#[test]
fn leaving_talk_turns_the_microphone_off() {
    let (ui, _screen) = phone();
    let cancelled = Rc::new(std::cell::Cell::new(0));
    ui.on_cancel_talk({
        let cancelled = cancelled.clone();
        move || cancelled.set(cancelled.get() + 1)
    });
    ui.set_page(Page::Talk);
    ui.set_voice_phase("listening".into());
    settle();
    assert_eq!(cancelled.get(), 0);
    assert!(press(&ui, Key::Back));
    assert_eq!(cancelled.get(), 1);
    // Once it is working on what was said, leaving lets it finish.
    ui.set_page(Page::Talk);
    ui.set_voice_phase("transcribing".into());
    settle();
    assert!(press(&ui, Key::Back));
    assert_eq!(cancelled.get(), 1);
}

#[test]
fn a_new_reading_keeps_the_people_cards() {
    let (ui, mut screen) = phone();
    let cards = ui.get_people();
    let p = screen.presence.as_mut().unwrap();
    let all = p.people.len();
    p.people[0].last_heard_s = Some(1);
    screen.render_presence(&ui);
    assert!(ui.get_people() == cards, "the cards were rebuilt, which drops a name being typed");
    assert_eq!(ui.get_people().iter().next().unwrap().heard_s, 1);

    // Phones nobody has heard for a while don't count as people around.
    let p = screen.presence.as_mut().unwrap();
    for person in &mut p.people {
        person.last_heard_s = Some(3600);
    }
    screen.render_presence(&ui);
    assert_eq!((ui.get_people_count(), ui.get_people().row_count()), (0, all));
}

#[test]
fn a_person_in_the_wrong_room_is_put_right_after_one_tap() {
    let (ui, mut screen) = phone();
    let here = Rc::new(std::cell::RefCell::new(None));
    ui.on_set_presence_room({
        let here = here.clone();
        move |beacon, room| *here.borrow_mut() = Some((beacon.to_string(), room.to_string()))
    });
    ui.set_page(Page::People);
    settle();
    // Folded, a line only says who and where: no buttons to hit by accident.
    let first = ui.get_people_around().iter().next().unwrap();
    assert_eq!((first.name.as_str(), first.initial.as_str(), first.room.as_str()), ("Alex", "A", "Living Room"));
    assert_eq!(first.other_rooms.iter().map(|r| r.to_string()).collect::<Vec<_>>(), ["Bedroom", "Kitchen", "Office"]);
    tap(&ui, 100.0, 120.0);
    // The next reading leaves them open, on the same buttons.
    screen.presence.as_mut().unwrap().people[0].last_heard_s = Some(3);
    screen.render_presence(&ui);
    settle();
    assert!(ui.get_people_around().iter().next().unwrap().other_rooms == first.other_rooms);
    assert!(here.borrow().is_none());
    find(&ui, 60.0, (170..240).step_by(8), || here.borrow().is_some()).expect("no room to pick");
    assert_eq!(here.borrow_mut().take(), Some((first.beacon.to_string(), "Bedroom".to_string())));

    // A phone not heard for a day is out of the way, but nothing is lost.
    assert_eq!(ui.get_people_around().row_count() + ui.get_people_quiet().row_count(), ui.get_people().row_count());
    assert_eq!(ui.get_people_quiet().row_count(), 1);
}

#[test]
fn a_wrong_room_is_put_right_from_the_top_of_home() {
    let (ui, mut screen) = phone();
    screen.presence_fresh = true;
    ui.set_person_name("Alex".into());
    screen.render(&ui);
    settle();
    let picked = Rc::new(std::cell::RefCell::new(None));
    ui.on_put_me_in({
        let picked = picked.clone();
        move |room| *picked.borrow_mut() = Some(room.to_string())
    });
    let open = |ui: &AppWindow| find(ui, 360.0, (56..110).step_by(4), || ui.get_wrong_room_open());
    open(&ui).expect("no \"Wrong room\" in your own room");
    // Back closes it, and stays in the room.
    assert!(press(&ui, Key::Back));
    assert!(!ui.get_wrong_room_open() && !ui.get_all_rooms());

    open(&ui).unwrap();
    find(&ui, 60.0, (360..480).step_by(8), || picked.borrow().is_some()).expect("no room to pick");
    assert!(!ui.get_wrong_room_open());
    let room = picked.borrow_mut().take().unwrap();
    assert_eq!(room, "Bedroom");
    // Home goes there at once, and it's Alex's phone that moves.
    let alex = screen.presence.as_ref().unwrap().people[0].beacon.clone();
    assert_eq!(screen.put_me_in(&ui, &room), Some(alex));
    assert_eq!(ui.get_room_title(), "Bedroom");

    // Also on the list of all rooms, known room or not.
    ui.set_all_rooms(true);
    for room in [Some("Kitchen".to_string()), None] {
        screen.presence.as_mut().unwrap().people[0].room = room;
        screen.render_presence(&ui);
        settle();
        find(&ui, 360.0, (52..80).step_by(4), || ui.get_wrong_room_open()).expect("nothing to tap over the rooms");
        ui.set_wrong_room_open(false);
        settle();
    }
    // Nobody to move without a name.
    ui.set_person_name("".into());
    screen.render_presence(&ui);
    assert_eq!(ui.get_my_other_rooms().row_count(), 0);
}

#[test]
fn a_rule_is_switched_from_its_line_and_opens_with_a_tap() {
    let (ui, mut screen) = phone();
    let (switched, ran) = (Rc::new(std::cell::RefCell::new(None)), Rc::new(std::cell::RefCell::new(String::new())));
    ui.on_toggle_automation({
        let switched = switched.clone();
        move |id, on| *switched.borrow_mut() = Some((id.to_string(), on))
    });
    ui.on_run_automation({
        let ran = ran.clone();
        move |id| *ran.borrow_mut() = id.to_string()
    });
    screen.automations = Some(sample::automations());
    screen.render(&ui);
    screen.render_automations(&ui);
    ui.set_page(Page::Automations);
    settle();
    let mine = ui.get_arbitrator_automations().iter().next().unwrap();
    // The switch, at the end of the line. Straight at it: a tap beside it opens
    // the line.
    let y = 226.0;
    tap(&ui, 330.0, y);
    assert_eq!(switched.borrow_mut().take(), Some((mine.id.to_string(), !mine.enabled)));
    let run = |ui: &AppWindow| find(ui, 80.0, (y as i32 + 170..y as i32 + 260).step_by(8), || !ran.borrow().is_empty());
    // That didn't open it; its name does.
    tap(&ui, 100.0, y);
    assert!(switched.borrow().is_none());
    run(&ui).expect("no \"Run now\"");
    assert_eq!(ran.borrow().as_str(), mine.id.as_str());

    // Scripts and scenes in no room are here, not among the rooms.
    assert_eq!(ui.get_routines().iter().map(|d| d.name.to_string()).collect::<Vec<_>>(), ["Good Night"]);
    assert!(ui.get_floors().iter().flat_map(|f| f.rooms.iter().collect::<Vec<_>>()).all(|r| r.id >= 0));
}

#[test]
fn what_is_set_once_waits_behind_a_button_in_settings() {
    let (ui, _screen) = phone();
    ui.set_person_name("Enoch".into());
    ui.set_server_url("https://arbitrator.example.net".into());
    ui.set_token("sample".into());
    ui.set_page(Page::Settings);
    settle();
    // Folded, the name can't be typed over by accident.
    tap(&ui, 100.0, 160.0);
    press(&ui, "x");
    assert_eq!(ui.get_person_name().as_str(), "Enoch");
    // "Change", at the end of its line, opens it.
    tap(&ui, 340.0, 158.0);
    find(&ui, 100.0, (180..230).step_by(8), || {
        press(&ui, "x");
        ui.get_person_name().as_str() != "Enoch"
    })
    .expect("no box for the name");
}

#[test]
fn home_opens_on_your_room_once_it_is_known() {
    let (ui, mut screen) = phone();
    let mut fresh = Screen { home: screen.home.take(), ..Default::default() };
    ui.set_person_name("alex".into());

    // The home is here, who is where is not yet.
    assert!(!fresh.settle(&ui, false));
    fresh.render(&ui);
    assert!(ui.get_finding_room());

    fresh.presence = Some(sample::presence());
    fresh.presence_fresh = true;
    assert!(fresh.settle(&ui, false));
    fresh.render(&ui);
    assert!(!ui.get_finding_room() && !ui.get_all_rooms());
    assert_eq!((ui.get_room_title().as_str(), ui.get_room_me()), ("Living Room", true));

    // Walking to another room doesn't swap the controls under a finger.
    fresh.presence.as_mut().unwrap().people.iter_mut().find(|p| p.name.as_deref() == Some("Alex")).unwrap().room = Some("Kitchen".into());
    assert!(!fresh.settle(&ui, false));
    fresh.render(&ui);
    assert_eq!((ui.get_room_title().as_str(), ui.get_room_me()), ("Living Room", false));

    // Opening Home again does move.
    fresh.new_visit();
    assert!(fresh.settle(&ui, false));
    fresh.render(&ui);
    assert_eq!(ui.get_room_title(), "Kitchen");
}

#[test]
fn home_opens_on_all_rooms_when_yours_is_unknown() {
    let (ui, screen) = phone();
    let open = |name: &str, presence_fresh: bool, now: bool| {
        ui.set_person_name(name.into());
        ui.set_all_rooms(false);
        let mut s = Screen { home: screen.home.clone(), presence: Some(sample::presence()), presence_fresh, ..Default::default() };
        s.settle(&ui, now);
        s.render(&ui);
        (ui.get_finding_room(), ui.get_all_rooms())
    };
    assert_eq!(open("", false, false), (false, true), "no name: nothing to wait for");
    assert_eq!(open("Nobody", true, false), (false, true));
    assert_eq!(open("Sam", false, false), (true, false), "the last known room may be hours old");
    assert_eq!(open("Sam", false, true), (false, true), "waited long enough");
    assert_eq!(open("Sam", true, false), (false, false));
}

#[test]
fn all_rooms_is_one_tap_away() {
    let (ui, _screen) = phone();
    let picked = Rc::new(std::cell::Cell::new(0));
    ui.on_select_room({
        let (ui, picked) = (ui.as_weak(), picked.clone());
        move |id| {
            picked.set(id);
            ui.unwrap().set_all_rooms(false);
        }
    });
    // "All rooms", top left.
    tap(&ui, 60.0, 28.0);
    assert!(ui.get_all_rooms());
    // The first room under the first floor's name.
    tap(&ui, 200.0, 130.0);
    assert_eq!((picked.get(), ui.get_all_rooms()), (3, false));
    // The Home tab does the same from inside a room.
    tap(&ui, 60.0, 790.0);
    assert!(ui.get_all_rooms());
}

#[test]
fn a_rooms_settings_say_when_its_scanner_reported() {
    let (ui, mut screen) = phone();
    let shown = |ui: &AppWindow| ui.get_room_menu_scanners().iter().map(|s| (s.name.to_string(), s.ago_s, s.has_light, s.light_on)).collect::<Vec<_>>();
    let home = sample::home();
    let room = |name: &str| home.rooms.iter().find(|r| r.name == name).unwrap().id;

    screen.open_room_menu(&ui, room("Bedroom"));
    assert_eq!(shown(&ui), [("Bedroom".to_string(), 140, true, false)]);
    // One without a light to switch still says when it reported.
    screen.open_room_menu(&ui, room("Kitchen"));
    assert_eq!(shown(&ui), [("Kitchen".to_string(), 4, false, false)]);

    // A newer reading reaches the open menu.
    screen.presence.as_mut().unwrap().scanners.retain(|s| s.room != "Kitchen");
    screen.render(&ui);
    assert!(shown(&ui).is_empty() && ui.get_room_menu_scanners_known());
    // Without an answer from the server, nothing is claimed.
    screen.presence = None;
    screen.render(&ui);
    assert!(!ui.get_room_menu_scanners_known());
}

#[test]
fn marking_a_room_says_how_it_went() {
    let (ui, mut screen) = phone();
    let marks = |ui: &AppWindow| ui.get_mark_rooms().iter().map(|r| r.room.to_string()).collect::<Vec<_>>();
    ui.set_person_name("Alex".into());
    screen.render(&ui);
    assert!(ui.get_mark_ready());
    assert!(marks(&ui).contains(&"Office".to_string()));
    assert!(ui.get_mark_fits().starts_with("Living Room 4 dB"));

    // Being marked, then done.
    screen.presence.as_mut().unwrap().people[0].marking = Some("Kitchen".into());
    screen.render_presence(&ui);
    assert_eq!(ui.get_mark_state(), "listening");
    screen.presence.as_mut().unwrap().people[0].marking = None;
    screen.render_presence(&ui);
    assert_eq!((ui.get_mark_state().as_str(), ui.get_mark_room().as_str()), ("saved", "Kitchen"));
    // Kitchen has a mark from before, but this one failed.
    for (marking, failed) in [(Some("Kitchen".into()), false), (None, true)] {
        let p = &mut screen.presence.as_mut().unwrap().people[0];
        (p.marking, p.mark_failed) = (marking, failed);
        screen.render_presence(&ui);
    }
    assert_eq!(ui.get_mark_state(), "unheard");

    screen.show_tracking_room(&ui, "Office", false);
    assert!(!marks(&ui).contains(&"Office".to_string()));
    assert!(ui.get_tracking_rooms().iter().any(|r| r.room == "Office" && !r.shown));
    screen.show_tracking_room(&ui, "Office", true);
    assert!(marks(&ui).contains(&"Office".to_string()));

    // Nobody to save it for.
    ui.set_person_name("".into());
    screen.render(&ui);
    assert!(!ui.get_mark_ready());
}

/// A light switched at the wall while the app is open: the room's switch has
/// to follow, or a tap on it would do the opposite.
#[test]
fn a_light_switched_elsewhere_shows_on_the_room_switch() {
    let (ui, mut screen) = phone();
    let home = screen.home.clone().unwrap();
    let room = home.rooms.iter().find(|r| r.id == 2).unwrap().clone();
    let set = |device: i64, entity: &str, value: &str| {
        let mut d = home.devices.iter().find(|d| d.id == device).unwrap().clone();
        d.entities.iter_mut().find(|e| e.id == entity).unwrap().state.as_mut().unwrap().value = value.into();
        d
    };
    let all = |value: &str| room.lights.iter().map(|l| set(l.device_id, &l.entity_id, value)).collect::<Vec<_>>();
    let bulb = |ui: &AppWindow| {
        ui.get_floors().iter().flat_map(|f| f.rooms.iter().collect::<Vec<_>>()).find(|r| r.id == 2).unwrap().light.on
    };
    screen.changed(&ui, all("off"));
    assert_eq!((ui.get_room_light().on, bulb(&ui)), (0, 0));
    let one = &room.lights[0];
    screen.changed(&ui, vec![set(one.device_id, &one.entity_id, "on")]);
    assert_eq!((ui.get_room_light().on, bulb(&ui)), (1, 1));

    // What was just tapped stays on screen until it is done, whatever comes in.
    let off = ActionRequest { action: "turn_off".into(), ..Default::default() };
    screen.set_acting(&ui, Target::Room(2), true);
    screen.ask(&ui, Target::Room(2), off);
    screen.changed(&ui, all("on"));
    assert_eq!(ui.get_room_light().on, 0);
    screen.changed(&ui, all("off"));
    screen.set_acting(&ui, Target::Room(2), false);
    assert_eq!(ui.get_room_light().on, 0);
}

#[test]
fn a_scanner_with_a_problem_is_shown_on_home_and_can_be_dismissed() {
    let (ui, mut screen) = phone();
    let dismissed = Rc::new(std::cell::RefCell::new(None));
    ui.on_dismiss_scanner({
        let dismissed = dismissed.clone();
        move |room| *dismissed.borrow_mut() = Some(room.to_string())
    });
    assert_eq!(ui.get_scanner_troubles().row_count(), 0);
    screen.presence.as_mut().unwrap().troubles =
        vec![arbitrator_api::ScannerTrouble { room: "bedroom".into(), silent: true, dropouts: 0, last_report_s: None }];
    screen.render(&ui);
    settle();
    assert_eq!(ui.get_scanner_troubles().row_data(0).unwrap().name, "Bedroom", "as the app calls it");
    // Down from the header until the line opens the details.
    let y = (90..200).step_by(6).find(|y| {
        tap(&ui, 360.0, *y as f32);
        ui.get_page() == Page::People
    });
    assert!(y.is_some(), "no warning on Home");
    for y in (90..400).step_by(6) {
        tap(&ui, 330.0, y as f32);
        if dismissed.borrow().is_some() {
            break;
        }
    }
    assert_eq!(dismissed.borrow().as_deref(), Some("bedroom"), "by the scanner's own name");
    assert!(press(&ui, Key::Back));
    assert!(ui.get_page() == Page::Home);
}

#[test]
fn a_room_edge_is_dragged_and_outlives_the_next_reading() {
    let (ui, mut screen) = phone();
    ui.set_person_name("Alex".into());
    screen.open_room_menu(&ui, 2);
    settle();
    assert!(!ui.get_signals_open(), "nothing is fetched for a closed page");
    ui.invoke_open_edge(0);
    settle();
    assert!(ui.get_signals_open());
    // The sample has the Kitchen 3 dB further out, and Alex 21 dB louder in here.
    assert_eq!((ui.get_edge_db(), ui.get_edge_gap(), ui.get_edge_heard()), (-3.0, -21.0, true));

    // Find the strip by dragging: only it moves the line.
    let placed = std::rc::Rc::new(std::cell::Cell::new(0));
    ui.on_edge_placed({
        let placed = placed.clone();
        move || placed.set(placed.get() + 1)
    });
    let found = (280..500).step_by(20).any(|y| {
        drag(&ui, (200.0, y as f32), (240.0, y as f32));
        ui.get_edge_db() != -3.0
    });
    assert!(found, "no line to drag");
    let set = ui.get_edge_db();
    assert!(set > 0.0 && set <= 20.0, "{set}");
    assert_eq!(placed.get(), 1, "asked about once, when let go");
    screen.render_presence(&ui);
    settle();
    assert_eq!(ui.get_edge_db(), set);

    // Back goes to the room, then closes it.
    assert!(press(&ui, Key::Back));
    assert!(ui.get_room_menu_open() && !ui.get_room_menu_edging() && !ui.get_signals_open());
}

#[test]
fn only_a_debug_build_fills_the_sensor_values() {
    let (ui, screen) = phone();
    ui.set_person_name("Alex".into());
    screen.open_room_menu(&ui, 1);
    assert_eq!(ui.get_sensor_rows().row_count(), 0);
    ui.set_debug_build(true);
    screen.open_room_menu(&ui, 1);
    let first = ui.get_sensor_rows().row_data(0).unwrap();
    assert_eq!((first.name.as_str(), first.lead.as_str(), first.takes_over.as_str()), ("Kitchen", "-18.0", "-57.0"));
    assert_eq!(ui.get_sensor_rules().need, "4");
}

#[test]
fn someones_phone_is_picked_on_the_people_page() {
    let (ui, _screen) = phone();
    let (asked, picked) = (Rc::new(std::cell::RefCell::new(None)), Rc::new(std::cell::RefCell::new(None)));
    ui.on_ask_home({
        let (asked, ui) = (asked.clone(), ui.as_weak());
        move |name| {
            ui.unwrap().set_home_away(home_away_item(&name, Ok(sample::home_people())));
            *asked.borrow_mut() = Some(name.to_string());
        }
    });
    ui.on_pick_phone({
        let picked = picked.clone();
        move |name, phone| *picked.borrow_mut() = Some((name.to_string(), phone.to_string()))
    });
    ui.set_page(Page::People);
    settle();
    tap(&ui, 100.0, 120.0);
    let y = find(&ui, 160.0, (200..420).step_by(8), || asked.borrow().is_some()).expect("no Home and away button");
    assert_eq!(asked.borrow().as_deref(), Some("Alex"));
    let item = ui.get_home_away();
    assert_eq!((item.home, item.linked), (1, true));
    // Past the buttons. The phone already chosen does nothing;
    // the next line has another choice.
    find(&ui, 60.0, (y + 100..700).step_by(8), || picked.borrow().is_some()).expect("no phone to pick");
    assert_eq!(picked.borrow().as_ref().unwrap().0, "Alex");
    assert_ne!(picked.borrow().as_ref().unwrap().1, "device_tracker.pixel");

    // Why it can't be said takes the phones' place.
    let item = home_away_item("Alex", Err("people_off".into()));
    assert_eq!((item.state.as_str(), item.home, item.phones.row_count()), ("people_off", -1, 0));
}

#[test]
fn setup_asks_one_thing_at_a_time() {
    let (ui, _screen) = phone();
    let said = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let note = |what: &'static str| {
        let said = said.clone();
        move || said.borrow_mut().push(what.into())
    };
    ui.on_setup_name_done(note("name"));
    ui.on_setup_home({
        let said = said.clone();
        move |on| said.borrow_mut().push(format!("home {on}"))
    });
    ui.on_setup_rooms({
        let said = said.clone();
        move |on| said.borrow_mut().push(format!("rooms {on}"))
    });
    ui.on_save_settings({
        let said = said.clone();
        move |url, token| said.borrow_mut().push(format!("{url} {token}"))
    });
    let last = || said.borrow().last().cloned().unwrap_or_default();

    // No tabs lead out of it, and Back leaves the app.
    ui.set_server_url("https://home.example.net".into());
    setup::show(&ui, SetupStep::Connect);
    settle();
    tap(&ui, 60.0, 800.0);
    assert!(ui.get_page() == Page::Setup);
    assert!(!press(&ui, Key::Back));
    // Nothing to send without a login.
    assert!(find(&ui, 60.0, (100..500).step_by(8), || !said.borrow().is_empty()).is_none());
    ui.set_token("arb_x".into());
    settle();
    find(&ui, 60.0, (100..500).step_by(8), || !said.borrow().is_empty()).expect("no Connect button");
    assert_eq!(last(), "https://home.example.net arb_x");

    // A name is needed, typed or picked.
    ui.set_person_name("".into());
    ui.set_setup_step(SetupStep::Name);
    settle();
    let before = said.borrow().len();
    assert!(find(&ui, 50.0, (100..500).step_by(8), || said.borrow().len() > before).is_none());
    ui.set_setup_names(slint::ModelRc::new(slint::VecModel::from(vec![SharedString::from("Alex")])));
    settle();
    find(&ui, 50.0, (100..500).step_by(8), || ui.get_person_name() == "Alex").expect("no name to pick");
    find(&ui, 50.0, (100..500).step_by(8), || last() == "name").expect("no Next button");

    ui.set_setup_step(SetupStep::Rooms);
    settle();
    find(&ui, 60.0, (100..700).step_by(8), || last() == "rooms true").expect("no Turn on button");
    find(&ui, 160.0, (100..700).step_by(8), || last() == "rooms false").expect("no Not now button");

    // Back goes to the step before.
    ui.set_setup_step(SetupStep::Home);
    settle();
    find(&ui, 60.0, (100..700).step_by(8), || last() == "home true").expect("no Turn on button");
    find(&ui, 160.0, (100..700).step_by(8), || last() == "home false").expect("no Not now button");
    for step in [SetupStep::Rooms, SetupStep::Name] {
        assert!(press(&ui, Key::Back));
        assert!(ui.get_setup_step() == step);
    }
    assert!(!press(&ui, Key::Back));
}

#[test]
fn an_invites_text_ends_with_its_link() {
    let (ui, _screen) = phone();
    ui.set_add_code("ABCD-EFGH".into());
    ui.set_invite_link(setup::invite_link("https://h.example.net", "ABCDEFGH").into());
    for download in ["", "https://files.example.net/app"] {
        ui.set_app_download(download.into());
        let text = ui.get_invite_text();
        assert!(text.contains(download) && text.contains("ABCD-EFGH"), "{text}");
        assert!(text.ends_with(" https://h.example.net/v1/join#ABCDEFGH"), "{text}");
    }
}

#[test]
fn back_leaves_an_opened_invite_unused() {
    let (ui, _screen) = phone();
    let used = Rc::new(std::cell::Cell::new(false));
    ui.on_accept_invite({
        let used = used.clone();
        move || used.set(true)
    });
    ui.set_invite_server("https://h.example.net".into());
    ui.set_invite_open(true);
    settle();
    assert!(ui.get_dialog_open());
    assert!(press(&ui, Key::Back));
    assert!(!ui.get_invite_open() && !used.get());
}

#[test]
fn live_change_updates_room_active_count() {
    let (ui, mut screen) = phone();
    let active_in_living = || {
        ui.get_floors()
            .iter()
            .flat_map(|f| f.rooms.iter().collect::<Vec<_>>())
            .find(|r| r.id == 2)
            .expect("Living Room missing")
            .active
    };
    let before = active_in_living();
    assert!(before > 0, "expected sample Living Room to have an active light");
    let mut lamp = screen.home.as_ref().unwrap().devices.iter().find(|d| d.id == 3).unwrap().clone();
    lamp.entities[0].state.as_mut().unwrap().value = "off".into();
    screen.changed(&ui, vec![lamp]);
    settle();
    assert_eq!(active_in_living(), before - 1);
}

#[test]
fn setup_step_change_keeps_back_key_working() {
    let (ui, _screen) = phone();
    setup::show(&ui, SetupStep::Name);
    settle();
    ui.set_setup_step(SetupStep::Rooms);
    settle();
    assert!(press(&ui, Key::Back));
    assert!(ui.get_setup_step() == SetupStep::Name);
}

#[test]
fn a_color_is_picked_on_the_wheel() {
    use std::cell::RefCell;
    let (ui, mut screen) = phone();
    let opened = Rc::new(RefCell::new(None));
    ui.on_open_colors({
        let opened = opened.clone();
        move |device, entity| *opened.borrow_mut() = Some((device, entity.to_string()))
    });
    find(&ui, 359.0, (290..340).step_by(6), || opened.borrow().is_some()).expect("the lamp's color circle");
    assert_eq!(opened.borrow().clone(), Some((3, String::new())));

    screen.open_colors(&ui, 3, "");
    settle();
    assert!(ui.get_color_open() && ui.get_dialog_open());
    let shown = ui.get_color_light();
    assert!(shown.known && shown.now.hue == 28.0 && shown.now.saturation == 70.0);
    assert_eq!((shown.warm_kelvin, shown.cool_kelvin), (2000.0, 6500.0));

    let picked = Rc::new(RefCell::new(Vec::new()));
    ui.on_pick_color({
        let picked = picked.clone();
        move |c| picked.borrow_mut().push((c.hue, c.saturation))
    });
    // The wheel is 272 wide in the middle of the window. Above its center is
    // red, so a tap there says how far up the center is. Starting higher would be
    // beside the dialog, which closes it.
    let up = find(&ui, 200.0, (290..400).step_by(10), || !picked.borrow().is_empty()).expect("the wheel") as f32;
    let (hue, saturation) = picked.borrow_mut().remove(0);
    assert_eq!(hue, 0.0);
    let center = up + saturation / 100.0 * 136.0;

    // A quarter turn clockwise, about halfway out.
    tap(&ui, 270.0, center);
    // Dragged across and past the edge: only where it is let go counts, at
    // the edge's full color.
    drag(&ui, (200.0, center - 40.0), (30.0, center));
    // The corners beside the circle do nothing.
    tap(&ui, 200.0 - 132.0, center - 132.0);
    let near = |a: f32, b: f32| (a - b).abs() < 1.5;
    let all = picked.borrow().clone();
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(near(all[0].0, 90.0) && near(all[0].1, 51.5), "{all:?}");
    assert!(near(all[1].0, 270.0) && all[1].1 == 100.0, "{all:?}");

    // What was asked shows at once, and the wheel waits for the light.
    let blue = ActionRequest { action: "set_color".into(), value: Some(240.0), saturation: Some(80.0), ..Default::default() };
    screen.set_acting(&ui, Target::Device(3), true);
    screen.ask(&ui, Target::Device(3), blue);
    settle();
    let shown = ui.get_color_light();
    assert!(shown.locked && shown.now.hue == 240.0 && shown.now.saturation == 80.0);
    tap(&ui, 270.0, center);
    assert_eq!(picked.borrow().len(), 2);
    screen.set_acting(&ui, Target::Device(3), false);
    assert!(!ui.get_color_light().locked);

    // A color picked before is one tap away.
    arbitrator_app::show_recent_colors(&ui, &[arbitrator_app::colors::Color { hue: 210, saturation: 60 }]);
    settle();
    picked.borrow_mut().clear();
    find(&ui, 50.0, (center as i32 + 100..780).step_by(8), || !picked.borrow().is_empty()).expect("the recent color");
    assert_eq!(picked.borrow()[0], (210.0, 60.0));

    assert!(press(&ui, Key::Back));
    assert!(!ui.get_color_open());
}

#[test]
fn a_fan_lights_wheel_closes_back_to_its_menu() {
    let (ui, mut screen) = phone();
    let light = screen.home.as_mut().unwrap().devices.iter_mut().find(|d| d.id == 13).unwrap();
    let light = light.entities.iter_mut().find(|e| e.domain == "light").unwrap();
    light.state.as_mut().unwrap().attributes.insert("supported_color_modes".into(), serde_json::json!(["color_temp", "hs"]));
    screen.open_menu(&ui, 13);
    screen.open_colors(&ui, 13, "light.loft_fan_light");
    settle();
    assert!(ui.get_color_open() && !ui.get_color_light().known, "it reports no color, so none is marked");
    assert!(press(&ui, Key::Back));
    assert!(!ui.get_color_open() && ui.get_menu_open());

    // The Kitchen's light only has whites.
    screen.open_colors(&ui, 1, "");
    assert!(!ui.get_color_open());
}

#[test]
fn the_app_log_shows_what_was_kept() {
    let (ui, _screen) = phone();
    let asked = Rc::new(std::cell::RefCell::new(Vec::new()));
    ui.on_load_log({
        let (ui, asked) = (ui.as_weak(), asked.clone());
        move || {
            let ui = ui.unwrap();
            asked.borrow_mut().push(ui.get_log_everything());
            let line = applog::Line { at_ms: 0, level: log::Level::Warn, source: "worker".into(), text: "network".into(), times: 2 };
            show_log(&ui, &[line], 0);
        }
    });
    ui.set_page(Page::Log);
    settle();
    assert_eq!(*asked.borrow(), [false], "read when it opens, errors first");
    assert_eq!(ui.get_log_lines().row_count(), 1);

    // "Everything", beside "Errors" under the header.
    let found = find(&ui, 120.0, (90..200).step_by(6), || ui.get_log_everything());
    assert!(found.is_some() && asked.borrow().last() == Some(&true));

    assert!(press(&ui, Key::Back));
    assert!(ui.get_page() == Page::More);
}
