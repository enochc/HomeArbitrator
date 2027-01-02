# Home Arbitrator Changes

Running log of recent fixes, optimizations, and UX changes so both the owner
and future AI assistants picking up this repo can quickly see what changed and
why. For the overall design and current state, see
[Home_Arbitrator.md](Home_Arbitrator.md).

## 2027-01-02: "Wrong room" at the top of Home

App only.

- **Wrong room:** at the right of the line that says "You're here" or "You're in Kitchen", and "Pick room" over the list of rooms when you're in none. It asks which room you're in, tells the server, and shows that room. Before, this was only under your name on the People page, where it still is.
- It lists the rooms with a scanner, as on the People page. It needs your name in Settings and a phone heard in the last day.

## 2027-01-02: Picking up the phone is not the stairs

Server and phone app. Either can be updated first, but the height check needs both.

On 2027-01-01 presence had someone upstairs for over two hours while they sat in the Family Room, then welcomed them back on the TV. The phone had reported climbs without steps: lifting or squeezing it moves the air pressure it measures.

- **False climbs no longer add up (server).** A climb that changed no room was carried into every walk after it, so the phone ended up metres above the roof and going down a floor didn't count. Now it is carried once, only if a floor is that way, and never past the last floor.
- **Slow changes don't count (phone).** Without steps, 60% of the climb has to happen within 10 s. Climbs with steps are as before, and nothing waits longer.
- **Back at the same height (phone and server).** The phone remembers the pressure from before a climb without steps and compares for 15 minutes. Within 0.7 m of it for 3 s, it says so (`height_back`), and the server puts it back on the floor it was on. A saved altitude per floor wouldn't work, as weather moves the pressure by more than a storey in a day.
- Going back to the room from before such a climb, within 16 minutes, doesn't show a welcome on the TV.
- **For the log:** the phone sends the last minute of air pressure with a climb without steps, and "room changed" lines now give the real reason. Before, the room was worked out again first, which could overwrite it.

## 2027-01-02: Connection errors go away by themselves

App only.

- "Can't reach the server" goes away as soon as the server answers anything, not only when the home changed. After such an error the app asks the server right away, then after 2, 4, 8 seconds and so on, up to a minute apart. Only while the app is on screen.
- "The server can't reach Home Assistant" goes away when a device's state comes in again.
- While Arbitrator restarts behind MeatHandler, the app says so instead of "Something went wrong".
- Errors a connection doesn't fix (a refused login, a light that didn't respond) stay until dismissed or the next action.

## 2027-01-02: The app's own log, on the device

App only, phone and desktop.

- **App log:** under More (Set up on a desktop). Errors first, or everything; newest on top, with a count for the same line in a row. Copy puts it on the clipboard, Clear empties it.
- `src/applog.rs` keeps a copy of what the app logs: the last 200 problems and the last 200 other lines, in memory. Warnings, errors and crashes are also written to `log-app.txt` in the settings folder (64 KB at most), so they can be read after a restart. Other lines, which include what was said to the app, never reach a file.
- On Android the background services (beacon, motion, home and away) write their warnings to `log-phone.txt` through `AppLog.kt` (about 32 KB at most), and the page shows both.
- Nothing is sent anywhere.

## 2026-12-31: A welcome on the TV, and typing it a message

Server and app. Migration 0012 (`rooms.tv_welcome`). For TVs that list `show_message` (LG webOS), in the room they are in.

- **Welcome on the TV:** under "Lights follow people" > Advanced in a room's settings, per room and off to begin with. With it on, a TV that is on keeps the lights from coming on (one more condition in the Home Assistant rule), and whoever comes in sees "Welcome, Sam" on it. The welcome comes at any hour; the lights keep to sunset until sunrise.
- The server sends the welcome (`automations/welcome.rs`), since it knows who changed rooms. Everyone who comes in gets one, at most once in 10 minutes per person and room. The words are in `voice/lang/en.json`.
- Turning the TV off with someone there doesn't turn the lights on.
- **Send message:** in the TV's menu, opens a text box with a Send button. It needs the TV to be on. What was typed stays if it couldn't be sent.

## 2026-12-31: Music on an Echo and messages on the TV

Server only. Needs one refresh after the deploy, and the two integrations in Home Assistant.

- **"Play ...":** goes to the Echo in the speaker's room, or the room or Echo named at the end ("play jazz in the family room"), as if it had been said to it. Uses Home Assistant's Alexa Devices integration. "On the TV" goes to a Fire TV stick listed there, if there is one.
- **"Tell the TV dinner is ready":** shows the message on an LG TV through the LG webOS TV integration. A TV that is off gets nothing, and the reply says so.
- Entities behind them list two new actions, `ask_assistant` and `show_message`, which take text as the action's `option` (`text_action` and `text_step` in `home_assistant/map.rs`). Another source can offer the same actions.
- The sentences are patterns in `voice/lang/en.json` (`play`, `tv_message`), so a translation can put the words in any order.
- Checked against Home Assistant 2026.12.2 with both integrations loaded and stand-ins for Amazon and the TV, not yet with a real Echo or TV.

## 2026-12-31: Color wheel for lights

App only; the server already took a saturation.

- **Color wheel:** a light's color circle opens a wheel with every hue around it and white in the middle (`ui/colors.slint`, drawn by `src/colors.rs`) instead of eight fixed colors. Tap or drag; the light changes once, when the finger lets go. A ring marks the color the light reports. A fan light's wheel opens over its device menu.
- **Recent colors:** the last six picked colors are under the wheel, shared by all lights and kept on this device (`recent_colors` in settings.json). Nearly identical shades take one place. Saving them doesn't restart the phone's presence services.
- Lights with whites only still show their three whites in the tile.

## 2026-12-31: The Mac shows the app's icon

Desktop app on macOS only.

- With `cargo run` the Dock showed the generic program icon. The app's icon was set
  before macOS made the Dock tile, so it was lost. It is now set once the app has
  launched.
- `cargo bundle --release` makes "Home Arbitrator.app", with the icon in Finder and
  the Dock. See "The app" in the README.

## 2026-12-31: Fixes after a second look at the review fixes

Server, Android shell and Slint app, on top of the `gemini` branch.

- **Renaming a phone** no longer deletes its Home Assistant entry first. Home Assistant replaces the entry by itself; deleting it took the tracker away from a person who is followed by a second one too. Checked against Home Assistant 2026.2.3.
- **Error banner** is back at the top of the page, where it pushes the page down. It only lies over the screen while a dialog is open, and is solid so it can be read.
- **Live updates after setup:** coming back from Android's permission pages after 30 seconds left the app without live updates, as setup doesn't catch up.
- **Home watch:** turned off while the server couldn't be reached and then on again, the circle around home was not set again.
- **Automation editor:** an unrelated server error no longer says "Couldn't save automation". The banner over the editor shows what went wrong.

## 2026-12-31: Full-stack review fixes (server, Android, and UI/UX)

Server, Home Assistant connector, Android shell, and Slint app (on branch `gemini`).

### Server and Home Assistant connector
- **Lost push wakeups prevented:** `settle()` in `arbitrator-server/src/lib.rs` now pins and enables `app.state_saved.notified()` before querying SQLite.
- **Resync on reconnect:** `App` tracks `synced_sources` and `push.rs` triggers refresh plus `room_rules::resync()` when `Push::Subscribed` arrives for a source that has not completed discovery yet or is reconnecting.
- **Own-phone watch off & normalization:** `presence/own_phone.rs` normalizes beacons with `tracker::norm_beacon` and still removes the phone from Home Assistant when disabling watch even if no name was saved locally.
- **Empty automation list vs unreachable HA:** `automations.rs` now returns `Option` from `ha_fetch` so an empty list from Home Assistant is not reported as unreachable.
- **Ordered live edits:** `live.rs` runs `load_home` and `note_home` inside the DB mutex closure, and `presence/mod.rs` applies `pick_led` / `set_edge` inside the DB closure right after saving.
- **Presence tracker and health fixes:** `resolve_beacon()` no longer uses challenger-to-challenger edges to inflate the winning lead when the previous room is silent (with unit test). `household.rs` tracks a generation counter so `catch_up()` does not overwrite newer moves and prunes absent entries safely. `health.rs` tracks `last` per slot and ignores truncated/stale slots (with unit test).
- **Clippy:** Cleared `clippy::needless_question_mark` in `arbitrator-server/tests/api.rs`.

### Android shell and Rust JNI
- **BLE beacon lifecycle:** `BleBeaconService.kt` registers `btReceiver` with `ContextCompat.RECEIVER_EXPORTED`, guards `advertiseCallback` with `destroyed`/`starting`, and removes the `!wasOnHomeWifi &&` gate before `HomeWatch.moved(this, true)`.
- **Trip and HomeWatch cleanup:** Added `Trip.clearTravel()` (with unit test in `TripTest.kt`) and called it on leave/arrive boundaries in `HomeWatch.kt`. When disabling home watch, local geofence and travel tracking stop before the HTTP call, 4xx errors are ignored, and 5xx/network errors keep `WATCHING` set to retry notifying the server.
- **Speech & RoomWatcher safety:** `Speech.kt` tracks `shutDown` and monotonic `activeUtterance` IDs to ignore stale callbacks and cleans up immediately on `speak()` failure. `PresenceApi.watchRoom` exposes `onOpen` and disconnects on exception so `RoomWatcher.stop()` cancels in-flight connections immediately.
- **Activity & JNI hygiene:** `android.rs` clears global callback slots in `AppGuard::drop` and wraps `with_activity()` and `voices()` iterations in `env.with_local_frame(...)`. `MainActivity.kt` handles `nativeListenRequested`/`nativeInvite` returning `false`, guards `listenOnStart` on recreation, tracks `activeActivity` so stale `onStop()` does not hide the app, and manages `activeDialog` safely across teardown.

### Rust app logic
- **Live room counts & grouping:** `show_room_light()` updates `RoomItem.active` in `ui.get_floors()`, and `show()` resolves `view::group` for `Target::Device`.
- **Single-flight live stream:** `set_shown_sink` passes `follow = !returning_long` to `worker.set_on_screen_follow(...)` so returning after 30+ seconds does not spawn a duplicate `GET /v1/changes` loop before `Command::CatchUp`.
- **Prefs & setup fixes:** `Talk::set_setup_unfinished()` delegates to `save_prefs_with` for a single atomic save, `save_prefs_with()` preserves `prev.voice` when the voice list is empty, startup `setup_unfinished` uses `and_then(setup::after_login)`, and `on_joined()` sets `server_url` and resets `presence_fresh` / visit state.
- **Automation editor & device menu:** `open_automation_editor()` resets combo indices, `build_draft_spec()` validates numeric durations/offsets and required room/target fields, `open_menu()` refreshes `menu_edit_name` when the device changed, and `wire_measure()` distinguishes too little vs too tall.
- **Clippy:** Added `BadHeight` in `view.rs` to clear `clippy::result_unit_err`.

### Slint UI/UX
- **Scroll and layout:** Added `content-width: self.visible-width;` on `VoicePanel` and `AutomationEditorModal` `ScrollView`s; wrapped Automation editor Device state, Time window, and Wait delay rows in `FlexboxLayout`; wrapped `"30s"`, `"1m"`, `"10m"` in `@tr(...)`; clipped and elided `ActionButton` text.
- **Overlay & Back/focus handling:** Moved `ErrorBanner` to an overlay inside `keys := FocusScope`; restored focus on `setup-step` change and forwarded `typed()` from `PersonCard` through `Phones` and `TrackingPage` to `keys.focus()`; wired `AddDevice.closed` to clear `bad_number` and restore focus; set `back-to = Page.home` from All rooms `AskLine`.
- **Input guards & states:** Handled `mark-state == "logged"` in `tracking.slint`; updated `invite.slint` (`asking = false` on `"no_app"`, `number.accepted` guard, `closed()` callback); fixed `ConnectStep` `invited` handling; fixed `PersonCard` `quiet` `open` binding for empty beacons; guarded `accepted` handlers in `floors.slint` and `app.slint`; revealed `<= 12`-char invite codes in `ServerFields`; made disabled `ToggleSwitch` and `RoomLine` bulb `TouchArea`s consume clicks with accurate accessibility state.

## 2026-12-31: The app icon is blue

App only.

- The house's lines are a deep blue on a navy background instead of amber, pink
  and violet. The window light and the signal waves are as before.

## 2026-12-30: Lights come on at sunset if someone is already in the room

Server and app.

- "Lights follow people" only acted when someone came in after sunset, so whoever
  was already in the room stayed in the dark. Now the room's lights also come on
  when the sun sets and someone is there.
- Every room has its own switch for it: "Also at sunset" in the room's settings (the
  pencil), under "Lights follow people" and only while that is on. It starts on, also
  in rooms where the rule was already on. It uses the same lights as the rest of the
  rule, and those lights go off as usual when the last person leaves.
- Saved on the room (`rooms.lights_at_sunset`, migration 0011) and set with
  `PATCH /v1/rooms/{id}`. After two rooms are merged it stays off if either had it off.
- It is one more trigger in the room's Home Assistant automation, on `sun.sun` going
  below the horizon, so nothing polls. In an empty room it is stopped before the run
  starts: a new run would end one that is waiting to turn the lights off.
- A phone that stays behind in a room counts as someone there, as it does for the
  rest of the rule.

## 2026-12-30: The voice model runs on a Raspberry Pi 5

Setup and docs only.

- The EVK kept dropping off the network, so the same model now runs on a Raspberry
  Pi 5 as the user service `voice-llm` (`deploy/voice-llm.service`), and
  `ARB_LLM_URL` points there. The EVK stays as the fallback.
- A typical request takes 1.4 s instead of 4.6 s, and reading the device list after
  a restart 7.5 s instead of 49 s. See "The voice LLM" in the README.

## 2026-12-30: The app notices home and away itself

App and server. The app needs the new server for this.

- New in Settings on a phone, and in the first launch in place of picking a Home
  Assistant phone: **Tell when I leave and come home**. Android watches a circle
  around the house and wakes the app when it is crossed, so nobody needs the Home
  Assistant app for this. Off until someone turns it on; only then does the app ask for
  location "Allow all the time", and it opens Android's page for it.
- Only "left" or "came home" is sent, with how: driving, biking, walking or not sure.
  With **Your car** picked from the phone's Bluetooth devices, also whether it was
  connected to that. Never a location, and never which car.
- Home Assistant gets a tracker per phone and an "Arrived by" sensor. The tracker is
  linked to its person only when they aren't followed by anything yet. Others keep
  what they have until this phone is picked under **Home and away**, so both can be
  compared side by side.
- A phone the scanners still hear hasn't left. GPS drifting indoors would otherwise
  look like leaving and coming home, which could open a door.
- A phone that can't reach the server tries again and sends only where it is by then.
- Uses Google Play services' location library, new in the app.
- Fixed after the first try: Home Assistant couldn't set the phone up, because its
  version was missing from the registration, so every report was refused. A phone that
  is registered again also no longer takes over from the one its person goes by.

## 2026-12-30: Questions reach the model with their question mark

Server only.

- Speech arrives without punctuation, and the model sometimes missed that it was
  asked something: "where is Belgium" got "I don't have real-time location data".
  What Arbitrator recognizes as a question now goes to the model with its question
  mark. Commands are sent as before.
- The language file (`voice/lang/en.json`) decides both parts. `question_form` is how
  a question is written, such as `¿{text}?`. `question_ends` is new, for languages
  that mark a question at the end of the sentence; English leaves it empty. A
  translation that leaves them out gets English's.

## 2026-12-30: The app icon is a house with the lights on

App only.

- The app icon keeps Enoch's mark and puts a roof on it, with the oval softly lit
  like a window and two signal waves over the roof.
- The status bar icon while the phone's beacon is on is the same house, in one
  color, instead of a microphone. A room change keeps its map pin. The
  microphone stays on the Talk button and the widget.

## 2026-12-31: Invite by text message

Server and app. The server has to be updated first.

- Settings > Add a device has "Invite by text": type a phone number, and the
  phone's own messaging app opens with the invite written. You send it. The app
  needs no permission for this, and the number stays on the phone. On a desktop
  the invite is copied instead.
- The link opens a small page with an "Open the app" button, which starts setup
  with the server and the code filled in. A device that is already connected asks
  before it replaces its login, and keeps the old one if the invite is no good.
- With `ARB_APP_DOWNLOAD` set in `.env` at build time, the text also says where
  to get the app.

## 2026-12-31: Add a device with a one-time code

Server and app. The server has to be updated first.

- Settings has "Add a device": it shows a code of eight letters and digits, which
  works once, for 20 minutes. Typed on a new device's first launch, it gets that
  device a login of its own, so nobody has to handle a token.
- `POST /v1/clients/code` makes one and `POST /v1/clients/join` trades it. Joining
  needs no token, so wrong codes are counted: after 100, every code stops working.
- The new device is listed under its model, so it can be revoked by that name.
  A token from `arbitrator client add` still works in the same box.

## 2026-12-30: Setup steps on the first launch

App only.

- A new device is set up one step at a time: a login, whose device it is, and on
  phones whether the room scanners may follow it and which phone Home Assistant
  knows it as. The last two can be skipped. The steps are in `ui/setup.slint` and
  `src/setup.rs`.
- Names to pick from come from the server: the people the scanners know, then
  those only Home Assistant knows.
- The beacon is on by default, so Android used to ask for nearby devices and
  physical activity the moment a login was saved. Now it stays off until the room
  step is answered with "Turn on".
- A login is saved only once the server has accepted it. An app closed halfway goes
  on where it was (`setup_unfinished` in `settings.json`).
- A device that has a login, or a name from before, sees none of this.

## 2026-12-30: Home Assistant says who left home

App and server. The app needs the new server for this.

- Someone who leaves home is now taken out of their room when Home Assistant says so,
  by the GPS of its phone app. The change is pushed on the connection Arbitrator
  already has. It replaces asking every 30 seconds, which never worked for a person
  Home Assistant had as "unknown". While a scanner still hears the phone, the room
  stays, for up to 10 minutes.
- New under a person on the People page: **Home and away**. It lists the phones Home
  Assistant knows, links one to that person there, and says when a phone isn't sharing
  its location. Someone Home Assistant doesn't have yet is added. Trackers that aren't
  phones, such as a router's, stay linked.
- A person here and one in Home Assistant are the same when the names match, or when
  only one there has it as a first name.
- Only home or away is used. The location that comes along is dropped on arrival.

## 2026-12-30: The phone says again when it leaves home

App and server. Either helps without the other.

- From December 28 on, the app never told the server that the phone had left, so its
  person stayed in a room for whole trips. The server log shows the phone still
  counting itself as on home Wi-Fi. The likely cause: when a Wi-Fi was lost, the app
  asked Android for the active network, which can still be the lost one, and nothing
  corrected that later. The phone's own log wasn't available to prove it.
- The app now goes only by what Android reports about each Wi-Fi network, and a
  network whose name is hidden no longer borrows the name of the last one.
- "This phone left" is tried five times over about 20 minutes instead of once.
- On those trips hills counted as stairs and moved the person between floors. Once no
  scanner has heard a phone for 10 minutes, a climb alone no longer changes its room.

## 2026-12-27: Simpler People, Automations, Settings and Room tracking

App only. Nothing was taken out; what isn't needed at a glance is one tap
further.

- **People** is one line per person: name, when last heard, room. Tapping someone
  offers the other rooms ("Wrong room? Pick the right one", which was "Here"),
  Rename, "Signal details" with every scanner's reading, and Remove. A phone in no
  room and not heard for a day or more is folded at the end of the list. The last
  four moves show, the rest behind "Show all". A link leads to Room tracking.
- **Automations** is one line and a switch per rule. Tapping one shows its When /
  If / Then, when it last ran, and Run now, Edit and Delete. "Lights follow
  people" says where it is on, and opens to its rooms and its wait. Home
  Assistant's own rules, and any left over from MeatHandler, are folded. The
  starter templates moved into New automation.
- Scripts and scenes in no room moved from the room lists to the Automations page.
- **Settings** starts with you, voice and this phone; the server is last. Your
  name, volume and voice, the beacon's options and the server are one line each
  with "Change". One that is empty is open already, and so is the server when the
  app can't get in.
- **Room tracking** starts with the walk test. The update speed (with Pause and
  "Update now"), and on a phone the scanners, the phones and the event log, open
  from a line each. What is open stays open after a look at another page.
- The update speed and Pause only apply to Room tracking now. They also slowed or
  stopped the People page before, which updates every 5 seconds.

## 2026-12-27: Tall menus stay open when touched beside

App only.

- A device or room menu that takes most of the screen closes only with its close
  button, Back or Esc. A finger beside it scrolls it instead of closing it. A
  small menu still closes when you touch beside it.
- The automation editor never closes on a touch beside it, so a half-written
  rule isn't lost.

## 2026-12-28: The app has its own icon

App only.

- The launcher icon is Enoch's mark (the rectangle, oval, bar and diagonal that
  hold every letter of ENOCH) as a neon sign, instead of a microphone. Android's
  themed icons get a one-color version.
- The desktop app has the same icon, in the macOS Dock and on the window and
  taskbar on Windows and Linux. It had none before.
- `scripts/make-app-icon.py` generates it. The microphone stays on the Talk
  button, the widget and the notification.

## 2026-12-27: Simpler device and room menus

App only.

- A device's "⋯" menu starts with its controls. Its name, room, "Reached
  through", combining, "shown backwards" and hiding are one tap further, behind
  "Device settings". A device with nothing to control, such as a plain lamp or a
  sensor, opens on its settings.
- A fan light's colors are behind the same color circle as a light's own tile,
  instead of 11 dots in two rows.
- A room's settings start with its lights and its scanner. Its floor, its name
  and merging are one line each. "Manage floor" only picks the room's floor now.
- Floor order and stair heights are about the whole house, so they have their own
  page: More, "Floors and stairs" ("Set up" on the desktop). "Manage floor" links
  to it. It shows which rooms are on each floor, and can add a floor without
  putting a room on it. The page and the More list turn amber while some stairs
  have no height.
- The title of both menus, with Back and Close, stays in place while the rest
  scrolls.

## 2026-12-27: Set where a room ends

Server first, then the apps. An older app ignores the new part, and an app on an
older server doesn't show it.

- A room's settings have "Room edge" when another room on its floor has a
  scanner too. It shows your phone live between the two rooms, and a line to drag
  to where one ends and the other begins ("I'm in the doorway" puts it where you
  stand). Two bars show which rooms your last 10 minutes would have given with
  the saved line and with this one. Nothing changes until "Save edge".
- The line is a number of dB (20 at most, either way) added to one of the two
  rooms when they are compared, so a room can win although the other is louder.
  How far ahead a room has to be, and for how long, stays as it was. Other floors
  aren't affected. Saved in the `rules` table, so no migration.
- Debug builds (`cargo run`, and Android's debug variant) also have "Sensor
  values" there: what each scanner hears of your phone, how far each room is ahead
  or behind, the signal at which it would take over, and the limits in force. The
  `android-dev` profile now has debug assertions on for the app crate alone, to
  tell the two apart. Release builds neither show nor fetch this.
- Both are fetched every 2 s only while they are open. Scanners send nothing more.
- `replay -- walk.log --edge "Bedroom/Hall=6"` tries an edge on a recording. The
  replay itself moved into the server, as the bars use it too. It no longer
  treats the room at the start as set by hand.

## 2026-12-26: Rooms next door while the phone says "still"

Server; the app only words one line differently.

- Walking back and forth between the View Room and the Master Bedroom, the phone
  said "still" for four minutes and the room didn't follow once. The scanners
  had seen it: what they hear together changed by far more than noise. Such a
  change now counts as walking for 15 s, whatever the phone says, for rooms on
  the same floor. On that recording all four changes come through, from 4 s
  before the tap to 9 s after it.
- Room marks no longer decide the room. They were the wrong guide on that walk:
  made before the Master Bedroom's scanner was swapped and raised, they expect it
  to be hardly heard there. A tap still saves the recording and a mark to compare
  with. `replay -- walk.log --by-marks` tries a recording with the marks
  deciding (it was the other way round, with `--no-marks`).

## 2026-12-26: Lights can wait before they go off

Server first, then the apps. An older app ignores the new part.

- "Lights follow people" turned a room's lights off the moment its last person
  left, so stepping out and back made them flash. Automations now has "Wait to
  turn off", one number of minutes for the whole house. Coming back in time
  keeps the lights on. It starts at none, which is how it worked before.
- The wait is a `delay` in each room's Home Assistant automation. `mode:
  restart` ends it when someone comes in. Saving a new number sends the rule
  again to the rooms where it is on, and that ends a wait already running there:
  those lights stay on until someone next leaves the room.

## 2026-12-26: A warning when a room scanner misbehaves

Server first, then the apps. An older app ignores the new part.

- The Master Bedroom scanner stopped getting through one evening and nothing
  said so. Home now shows a line when a scanner stopped reporting or keeps
  dropping out. "Details" opens People, with what to try and "Stop warning" for
  one unplugged on purpose. The room menu says it too.
- `crates/arbitrator-server/src/presence/health.rs` learns from ordinary reports
  which scanners hear a phone together and how loud, and saves only those
  counts (`rules` table, at most hourly). No heartbeat, timer or new traffic:
  an open app gets it through the `GET /v1/changes` request it already holds.
- The limits come from two walks and one evening of real reports. A still phone
  is missed for up to 5 minutes by a healthy scanner far away, so that alone
  never counts.
- Not covered: every scanner failing at once, a scanner whose phones no other
  one hears, and dropouts under 6 minutes.

## 2026-12-25: Room changes after the second walk

Server and Android app, in either order. Saved marks stay valid.

- With the phone in a pocket every room was right, most within 5 s. In the hand
  the Master Bedroom took 58 s and the View Room after it 30 s: the phone said
  "still", so it sent its beacon once a second and the scanners missed most of
  it. It now sends four a second until it has been still for 5 minutes.
- On the stairs the room no longer changes to another one on the same floor.
  Going down from the View Room, it was the Master Bedroom for 5 s.

## 2026-12-25: Clearer signals for telling rooms apart

Server and Android app. Deploy the server before the app. Marks saved before
this are out of date: forget them on Room tracking ("Choose rooms") and mark
the rooms again.

- On the first walk test the scanners hardly heard the phone. In 43 seconds in
  the Master Bedroom all four together reported it 8 times, its own scanner
  once, at -83 dBm. In the Family Room its scanner read -84 on average and the
  View Room's -88. No way of comparing such readings got more than about 70% of
  the walk right, even when fitted to that same walk.
- The beacon is now sent at high power instead of medium.
- A mark with fewer than 4 scanner reports isn't saved, and the page says so.
- "Still" no longer locks the room. On that walk the phone counted 17 steps in
  five minutes, and said "still" at 8 of the 11 taps. For 60 s after the last
  step a room changes as if walking. Until 5 minutes of "still" without a break,
  a room on the same floor needs 8 dB more for 15 s. After that the phone is
  believed, and only stairs or a very clear lead (12 dB, as before) change it.
- Stairs count without steps. The phone reads its air pressure all the time and
  tells the server about a climb it sees, steps or not. The server changes the
  room near the end of the flight (two thirds of the climb, once it has lasted
  2 s, as pressure can jump by metres for a second), without waiting
  for a scanner. When one room on the new floor has a scanner it is that one;
  otherwise it is the one heard best.
- Marking a room still changes nothing about where presence thinks you are. It
  is the answer to compare with when trying a room-picking rule on a recording.

## 2026-12-25: "Not the same" clears the question

Server and app. Deploy the server before the app.

- "Not the same" seemed to do nothing. The server did save the answer, but the
  app then reloaded the home, was told nothing had changed, and only asked for
  the look-alikes again when something had. The app now drops the question as
  soon as the server has the answer.
- The answer is the whole home's: it is kept on the server, nobody else is
  asked, and other open apps drop the question right away (`duplicates` in
  `GET /v1/changes`).
- Settings has "Ask about look-alikes again", which forgets those answers for
  everyone (`DELETE /v1/duplicates/dismissed`). Names and combined devices stay.
- A lamp and a plug at the same brightness no longer look like one device. Two
  devices with different names need at least two equal levels, such as
  brightness and color temperature. The same name, and a fan with its light,
  are still suggested as before. "Combine with" in a device's menu still
  combines any other pair.

## 2026-12-25: A room's floor settings behind one button

App only: no change to the server or the API.

- The room menu (the pencil) shows which floor the room is on and a "Manage
  floor" button. The floor list, the order, stairs heights, adding a floor and
  "Remove from floor" are behind it, in the same menu. Back goes to the room.
- The button is amber while some stairs have no height, as "Set floor height"
  was.

## 2026-12-25: The pages under More fit a phone

App only: no change to the server or the API.

- Room tracking didn't fit a phone: the scanner list and the feed each had a
  few lines of their own to scroll in, the bottom one ended under the tabs, the
  title was covered, and the row of buttons ran off the right edge. Below 1120
  px the page now scrolls as one (`DebugPanel` is a `ScrollView`; wide windows
  keep the two lists side by side). "Clear log" moved to the feed it clears.
- People and Automations scroll as one page too, with no fixed part above the
  list. Buttons in a row go on to the next line when they don't fit
  (`FlexboxLayout`), such as the automation templates and the names to choose
  from for a look-alike.
- `ScrollView`s of whole pages have `content-width: self.visible-width`, so a
  page never scrolls sideways or hides its right edge.
- People: on a phone each scanner's name has its own line instead of "...".
- Settings: "Your name" and "Home Wi-Fi" have the box under the text
  (`SettingField`), which was squeezed into a narrow column.
- Compact buttons were 16 px wider than meant, because their padding counted
  twice.

## 2026-12-25: The open app stays in sync

Server and app. Deploy the server before the app. MeatHandler needs no change.

- A light switched at the wall, by voice or in another app now shows up in an
  open app within a moment. It used to wait for a refresh, so the room's main
  switch could do the opposite of what it showed.
- New `GET /v1/changes` (`live.rs`): the app holds one request open and the
  server answers with just the devices that changed, who moved rooms, or
  `reload` when names, rooms or the device list changed. Nothing is asked on a
  timer. With nothing going on, the request is renewed once a minute.
- Only while the app is on screen. When it leaves, the request already out ends
  by itself within a minute and nothing new is asked. Back after 30 seconds, it
  fetches what changed instead of the whole home.
- Sensor values go along with the next change, or every 10 seconds at most.
  Doors and motion go at once. Hidden devices are left out.
- A tap and a live change that cross each other can't undo one another: the app
  asks again from the same point (`arbitrator-app/src/live.rs`).
- After a server restart or a lost connection the app catches up by itself.
- Not covered: things nothing reports, like a Bond fan light switched by its own
  remote, and the Automations page, which still loads when opened.

## 2026-12-25: A room's settings show its scanner, and switch its blue light

Scanner firmware, server and app. No change to how it scans, or to the
database schema.

- A room's settings (the pencil) say when its scanner last reported, or that
  nothing was reported since the server started: the time is in memory only.
  Opening them fetches presence once; nothing polls.
- The scanner's blue light has a switch there, for scanners with this firmware.
- The server never contacts a scanner, so it needs no address or token: the
  pick goes out in the answer to the scanner's next report
  (`presence/options.rs`, `POST /v1/presence/scanner`), and is saved by room
  name in the `rules` table.
- That answer no longer lists every scanner's reading, which no scanner used,
  so there is less traffic than before.
- `./nanoc6-config.sh <address> led=off` stops the blue LED blinking on that
  board, `led=on` brings it back. It is saved on the board and stays on by
  default. Boards need this firmware flashed over USB once; their saved
  settings survive that.
- The board also says in each report that it has an LED setting, and follows a
  `led` value in the server's answer. That wins over the board's own setting.
  It stays dark after a restart until the server has answered once.

## 2026-12-25: Rooms recognised by what every scanner hears

Server, app and database (migration 0010). Deploy the server before the app.

- The loudest scanner isn't always the one in your room. Tap a room on the Room
  tracking page as you walk in and stay 15 seconds: the average each scanner
  hears of your phone is saved as a mark for that room. Up to 5 per room, the
  oldest makes way, so mark a big room from a few spots.
- Between marked rooms, the one whose marks are closest to the readings now
  wins (`presence/marks.rs`). While the loudest scanner is in a room without
  marks, the loudest wins as before, so nothing changes until rooms are marked.
  A phone that is louder or quieter for every scanner alike still fits.
- The walking, stairs, 2 second and 5 second rules are the same. Two rooms whose
  marks are alike need a smaller lead, since they can't get far apart.
- A mark says which room, never whose phone or when (`room_marks`,
  `room_mark_levels`).
- Room tracking lists every room on a floor. It used to list only scanners that
  had heard a phone since the server started, so the Master Bedroom was missing
  after a restart. "Choose rooms" leaves rooms out (kept on the device) and
  forgets a room's marks. "Closest match now" shows how far off each room is.
- `POST /v1/presence/mark` takes a `beacon`; new `POST /v1/presence/unmark`.
  `GET /v1/presence` adds `marks`, and `marking` and `fits` for each phone.
- The recording has the marks, and `replay -- walk.log --no-marks` shows the
  same walk without them.

## 2026-12-25: It knows its name

Server only.

- "Do you have a name", "what's your name" and "who are you" are answered "My
  name is Home Arbitrator." The voice model said "smart home assistant". The
  ways to ask and the reply are in `voice/lang/en.json` (`ask_name`,
  `own_name`).
- Putting the name in the model's instructions worked too, but tried on the same
  model (Qwen2.5-1.5B Q4_0) it made other answers worse: "I'm cold" turned on a
  light, and "what's my name" got "Your name is Home".

## 2026-12-25: A main light switch in every room

App only. It needs the server change below: with an older server the switch
doesn't show, and the rest works as before.

- A room with lights starts with one big switch for all of them, with their
  state ("2 of 3 on · 60%") and a dimmer when any of them dims. The whole top
  of it is the switch. `RoomLightCard` in `widgets.slint`, `RoomLight` in
  `view.rs`.
- Each room in the phone's list of all rooms has a bulb that is lit while any
  of its lights is on. A tap switches them.
- Which lights count is the server's `Room.lights`: the per-light choice in the
  room menu (the pencil), which was only for "Lights follow people" until now.
- Turning off or on takes all of them. Dimming takes the ones that are on, or
  all when none is, so turning the light down never turns another one on
  (`light_request`).
- Like a tile, the switch shows what was asked for right away, on the lights'
  own tiles too, then what the server says. A light that didn't respond is
  named in the error.
- `worker.rs`: an action is for a `Target`, a device or a room's lights.
  `Event::Device` became `Event::Devices`, and `DeviceBusy` became `Acting`.

## 2026-12-25: A room's lights as one

Server and API. The app's switch for it is above. No change to the
database schema.

- `GET /v1/home` gives each room its `lights`: the ones "Lights follow people"
  controls, as picked in the room's settings. `POST /v1/rooms/{id}/lights` turns
  them on or off or sets their level together, and answers with all of them as
  they are after it (`room_lights.rs`).
- Voice means the same lights by "the lights", in commands and in "are the
  lights on". It used every light in the room and ignored what was picked, and
  it left out plugs that are only a light by name. With none picked it still
  uses every light there, so "turn off the light" keeps working.
- "Turn on the lights" and the new request skip lights that already are. Some
  remotes only toggle, so "off" could turn one on that was off. Voice says
  "already on" or "already off" when there was nothing to do. A light asked for
  by its own name always gets its command.
- A light that is unavailable gets the command, but the answer doesn't wait for
  it. Setting a light to 0 percent is answered when it is off, not after 2 s.

## 2026-12-24: "Are the lights on" is answered from the database

Server only: no change to the app, the API or the database schema.

- "Are the lights on", "did I leave the fan on in the loft" and "are all the
  lights off" are answered in `voice/state.rs`, with the names of up to five
  that are on. They went to the voice model, which can't see the lights, unless
  one device was named. The room said counts, then the room you're in; "any" and
  "all" mean the whole house, and so does not knowing your room.
- Lights that don't respond are named as such, not counted as off.
- "Are the lights on in the office" is about every light there, also when one of
  them is called Office. "Is the office light on" is still about that one.
- A question with any other word in it ("are the garage lights on" without such
  a room) is left to Assist and the model. The words and replies are in
  `voice/lang/en.json` (`ask_on_off`, `whole_house`, `on_off_fillers`).

## 2026-12-24: Questions no longer switch things

Server only: no change to the app, the API or the database schema.

- "What is the capital of France", asked in the Office, was answered with
  "Office is off". Arbitrator added the room to every sentence, and Home
  Assistant's Assist, which acts on the closest thing it knows when it doesn't
  know a sentence, took it as something about the light called Office. In a
  test Home Assistant (2026.2.3) the same guessing switched the lights on for
  "are the lights on" and "make it cozy", so a question could have opened a
  cover too. Home Assistant has no setting to turn the guessing off.
- Arbitrator now first asks Home Assistant how it would take a sentence, which
  runs nothing, and only sends it on when Assist knows it. Guesses go to the
  voice model. A question is only sent on when Assist would just answer it. New
  capability `Assistant` on the connector (`Connector::assistant`); the check is
  the websocket command `conversation/agent/homeassistant/debug`, sent on the
  open connection. It isn't in Home Assistant's public API, so if an update
  removes it, Assist is left out, the log says so, and the model gets those
  sentences.
- A question means what it says: "what lights are on" is about the whole house,
  not the room you're in, and "who is home" no longer becomes "who is home in
  the office". The room is only tried when Assist doesn't know the question
  without it ("what's the temperature"). Commands still get the room first, and
  are tried without it when they make no sense with it ("add milk to my
  shopping list").
- Assist's answers about the time and its timers are used again, now that they
  are never guesses.
- "Yes, rain is expected tomorrow, about 0.0 in" says "less than 0.1 in".

## 2026-12-24: Slow and wrong answers to questions

From the efficiency review. Server only: no change to the app, the API or the
database schema.

- A question that Home Assistant's Assist hasn't answered in 3 s goes to the
  voice model as well, and the first answer counts. It waited 15 s for Assist
  before, so "where do I live" took 19 s. Probably Assist was still loading its
  sentences, which it does for the first one after a restart. Commands still
  wait 15 s, since Assist may be carrying them out and the model would do them
  again, and so do questions the answer gate keeps from the model. The log now
  says how long Assist took ("voice: Assist").
- Assist's guesses at the time are no longer answers. Home Assistant 2026.2
  answers "what is the capital of France" with "5:54 PM" and "how far is the
  moon" with "No timers."; those now go to the model. Questions about the time
  are answered before Assist is asked. The ways to ask the clock moved from the
  code to `voice/lang/en.json` (`ask_time`, `ask_date`, `ask_year`), with a few
  more of them, so another language can have its own.
- The voice model board is no longer asked every 5 s whether it is up, with the
  whole prompt rebuilt from the database each time. The model is warmed at the
  start, 2 s after an edit that changes its prompt (names, rooms, facts, a
  refresh), and every 5 minutes. That last one takes it about a second, and
  finds out when llama-server was restarted. When the board doesn't answer, the
  tries are 30 s apart, then further, up to 5 minutes. So for up to 5 minutes
  after llama-server restarts, the first question for the model can be slow.
- A weather question fetches the weather entity, and the Automations list the
  automations and people, instead of the state of every device in the house.
  Both fall back to all states when that doesn't work.

## 2026-12-24: Taps answer sooner, and a room's lights switch together

From the efficiency review. Server only: no change to the app, the API or the
database schema.

- `POST /v1/devices/{id}/action` answers as soon as the saved state shows what
  was asked for (`shows` in `lib.rs`). It used to look every 100 ms, after a
  write that waited 250 ms. A dimmer is answered at its level rather than on
  the way there, and "on" for a light that is already on no longer waits 2 s.
- The push writer saves a light, lock or other device at once. Only sensors,
  the sun and the weather still wait up to 250 ms to be written together.
- Actions go out on the Home Assistant connection that push keeps open
  (`home_assistant/link.rs`), so they need no connection and login of their
  own. Without it (push off, or reconnecting) an action opens its own, as
  before. If the connection dies under an action, the action is sent again,
  except those that would then happen twice (toggle, a button press, next
  track). While an action waits, 5 s of silence is enough to check the
  connection, instead of 5 minutes.
- "Turn off the lights" is one message with every light in it, so they switch
  together. New `Connector::execute_all`; a source that can't address several
  at once gets them one by one. Sockets that act as lights are a second
  message, sent at the same time. If one light fails, each is asked again so
  the answer can still name it.
- `events` logs what devices did, not sensors, the sun, the weather, or changes
  to attributes only. Nothing read those rows. Old ones go after 30 days as
  usual. The sun's `elevation` is no longer kept, since it changed every few
  minutes and nothing used it.
- In a test setup (362 entities, a bulb that takes 30 ms): a tap 338 to 34 ms,
  a room command for five lights 201 to 38 ms. The Pi will be slower than that.

## 2026-12-24: Home opens on your room, and everything else is one tab away

Second part of making the app simpler. App only, no server change. Nothing was
removed; some things moved.

- Home opens on the room you're in when presence knows it (by "Your name" in
  Settings), and on the list of all rooms otherwise: rooms by floor, who is
  there, how many things are on. "All rooms" at the top left of a room, the
  Home tab or Back goes to the list.
- Home picks its view once per visit (`Screen::settle`), so walking to another
  room never swaps the controls under a finger. While who is where is still on
  its way it says "Finding your room...", for 1.5 s at most.
- On the phone, coming back to the app after 30 seconds or more counts as
  opening it: one refresh, and Home picks again. An older reading of who is
  where is not trusted for this. New `nativeShown` call from `MainActivity`.
  People and Room tracking stop refreshing while the app is off screen.
- The home and who is where are fetched side by side, so Home knows your room
  sooner.
- A switch, slider or temperature shows what you asked for right away and
  keeps it until the server answers (`Tile::ask`), then shows what the server
  says. It used to jump back in between.
- Leaving Talk while it listens turns the microphone off and drops what it
  heard.
- Three tabs on the phone: Home, Talk, More. More has People, Automations,
  Devices, Settings and Room tracking (the page that was called Debug). A wide
  window has the rooms, People, Automations, Set up and Talk in its sidebar.
- New Devices page: Find new devices, look-alikes and hidden devices, which
  were in Settings or in a banner above the tiles. In a room the look-alike
  question is now one line under the devices.
- Tiles are smaller: a light's colors and whites are behind the colored circle
  next to its brightness, a lock's button is on the first line, and sensors are
  plain lines after the tiles.
- Automations are a page instead of a room in the list. The up and down arrows
  for floors are gone from the sidebar; dragging floors in the room menu does
  the same.
- First run shows only the server and token.
- In code: `ui/nav.slint` has the header, tabs, sidebar, room list and More
  page, and one `page` property replaces the four "open" flags. `go-back()` in
  `app.slint` still has the order for Back.

## 2026-12-24: The Back button, and a slow device no longer locks the app

First part of making the app simpler to use: fixes that keep every screen where
it was. App only, no server change.

- Android's Back button and the Esc key close whatever is on top, one layer at
  a time (stairs height, floors, room menu, device menu, settings, talk, ...).
  Back leaves the app only when nothing is open. `go-back()` in `app.slint` has
  the order; a new page or dialog has to be added there and to `layers`.
- Device actions run on a thread per device (`Actions` in `worker.rs`): in order
  for one device, side by side for different ones. A device that is slow to
  answer grays out only its own controls, and only after 150 ms, so a quick one
  doesn't blink. Finished actions are numbered, and a home asked for before a
  device's last action keeps that device as it is on screen, so a refresh can't
  put the old state back.
- Thermostat tile: the number between - and + is the temperature those buttons
  set. The room's temperature is in the line under the name.
- Larger text (12 px at least) and touch areas (44 px where there is room), and
  names on icon buttons, switches and sliders for screen readers.
- Problems are described in one plain sentence. The error code and what to
  check on the server are behind "Details", and the message can be dismissed.
  Replies on the Talk page keep their technical line behind "Details" too.
- People: a new reading no longer closes the box a name is being typed in, times
  aren't cut off, and the badge counts only phones heard in the last 10 minutes.
- "Find new devices" moved from the Server card to a Devices card in Settings,
  next to the hidden devices.
- New `tests/screen.rs` drives the real window without a display.

## 2026-12-23: "Lights follow people" waits for a light that dropped out

- The View Room's Smart Light1 is off the network for seconds to over a minute,
  many times a day. Home Assistant drops a command to an unavailable light, and
  the rule never tried again: the light stayed off, or on after everyone left.
- Each light is now switched on its own and at the same time. One that is off
  the network is waited for (10 minutes at most) and then switched, unless
  people came or went meanwhile. One that drops out as the command is sent gets
  it again. A light switched by hand after that is left alone.
- Rules that are on are sent to Home Assistant again when the server starts.

## 2026-12-23: Lights come on sooner, and walk tests that can be replayed

On the evening of 2026-12-22 lights took a minute or so to follow a walk. The
lights came on within 3 s of each room change; noticing the change was slow.

- Two rooms on one floor: a few steps often don't register as walking, and a
  phone that says it is still needed the new room 12 dB louder for 20 s. On the
  same floor that is now 4 s, with a second report. Other floors keep 20 s and
  60 s.
- Stopping in a room: the room could no longer change once the phone said it
  was still, but people stop just inside and the signal settles after that. The
  room can now change for 60 s more, with the same small lead as while walking.
  After that, or after "I'm here", a still phone keeps its room as before.
- Stairs: the phone's barometer readings could arrive up to 60 s late, and a
  room on another floor waits for the climb. The app now reads the barometer
  live while walking, and in batches again when still.
- The room left behind: its last loud reading counted for 30 s after it stopped
  hearing the phone. While walking it now fades after 3 s.

Walk test: the Debug tab has a button per scanner room. Tap it when walking in.
`POST /v1/presence/mark` then logs the last and next 10 minutes as
`presence_trace` lines: scanner reports, walking and climb (and how old those
readings were), room changes, Home Assistant and lights. To see the delays, and
what the current code does with the same walk:

```bash
cargo run -p arbitrator-server --example replay -- walk.log
```

Walking and still reports are now in the normal log too.

## 2026-12-22: Turning the beacon off takes you out of your room

- Arbitrator keeps a quiet phone in its last room, which is right for one on a
  nightstand. But a phone whose beacon was switched off stayed there too, so
  a light could stay on until Home Assistant saw its owner leave home, and
  "Lights follow people" ignored everyone else in that room.
- The app now sends `POST /v1/presence/off` when the beacon or Bluetooth is
  turned off (once, tried again if there is no connection). The phone is then
  in no room until a scanner hears it again. Reports that arrive in the first
  10 s are ignored, as they may have been on their way.
- Its person may still be sitting there, so this isn't leaving: the room
  sensors say `unknown`, not `away`, and the light rule and "leaves a room"
  triggers skip it. Lights that are on stay on, for the person to turn off.

## 2026-12-22: Ready-made rules for any room

- Automations now starts with a "Ready-made rules" list: one card per rule,
  with a switch for every room. The first is "Lights follow people": the
  room's lights turn on when someone comes in, and off when they leave and no
  one else is there. All rooms start switched off.
- It only works from sunset to sunrise. The one exception: lights it turned on
  before sunrise still go off when the last person leaves after sunrise, so
  they don't stay on all day. Someone already in a room at sunset gets no
  light until the room has been empty and someone comes in again.
- Each light only gets a command when it is in the other state, and once: the
  Loft fan light's remote is a toggle, so a second "off" could turn it on.
- A rule that is on is one Home Assistant automation with a fixed id
  (`arbitrator_room_rule__<rule>_<room id>`); switching it off deletes it. It
  triggers on `occupants` of the "Current Room" sensor, so it works for
  everyone Arbitrator tracks, not one named person.
- By default it controls every light in the room, one route per device,
  including a fan's own light and any plug whose name, or another name for it,
  says it powers a light ("Smart Light1 Socket"). Those words are the voice
  lexicon's `kinds.light`, so they follow its language. Other plugs stay out:
  one could be a heater or a computer.
- The room's settings (the pencil) have the rule's switch and one for each
  light and plug, to put it in or take it out. That choice is kept on the
  device (`devices.lights_follow`, migration 0009), wins over the name, and
  moves with it. `PATCH /v1/devices/{id}` sets it; `null` goes back to the
  default.
- When lights move or are put in or taken out, or a room is renamed
  or merged, the automation is sent again (`room_rules::resync`), and only if
  it came out different.
- Rooms are compared by letters and digits only, so a scanner that says
  "ViewRoom" matches "View Room".
- New `PUT /v1/rooms/{id}/rules/{rule}`, and `room_rules` in
  `GET /v1/automations`. To add a rule, see the top of
  `automations/room_rules.rs`.

## 2026-12-22: The phone shows a room change right away

- Nothing told the phone about a room change: Arbitrator only wrote it to Home
  Assistant, and the app read it every few seconds with People or Debug open.
  New `GET /v1/presence/watch` holds a request until a phone's room changes
  (60 s at most). A stopping server answers held requests so a restart isn't
  delayed.
- Settings > "Tell me when my room changes" (off by default) shows a silent
  notification with the new room, and asks for the notification permission
  only when turned on. `RoomWatcher.kt` holds the request only while walking
  and 15 s after. With the app on screen the rooms refresh too.
- The beacon now goes out ten times a second while walking. At once a second
  the NanoC6 boards, which listen a quarter of the time, reported a phone only
  every 5 to 10 seconds, and a move took up to 15 seconds to notice.
- A room is kept for at least 5 seconds before the next change (`MIN_STAY` in
  `presence/tracker.rs`), so a quick pass between two scanners can't flip rooms
  or their lights. If the other room is still louder when that ends, the change
  goes through then, with no new scanner report needed. "I'm here" and leaving
  home are not held back.

## 2026-12-22: Reconnect when Home Assistant goes down silently

- When Home Assistant lost power or froze, its push connection was never
  closed, so Arbitrator waited on it forever and needed a restart. After
  5 minutes with no message the connector now sends one ping. No answer in
  30 seconds ends the subscription, and the existing reconnect (2 s doubling
  to 5 minutes) and refresh take over. A busy connection is never pinged
  (`Session::next_event` in `home_assistant/ws.rs`).
- Subscribing now has the same 30 second limit as connecting, so a server
  that stalls right after login can't hang the push task either.

## 2026-12-22: Scanner rows stay in place

- People view: each person's scanner rows were in the server's order,
  strongest signal first, so they swapped places on live updates. They now go
  by floor (top first), then room name, and so does the Scanners list. Rooms
  on no floor come after the floors, unknown names last
  (`view::scanner_order`).

## 2026-12-22: Old HomeVoice phone app removed

- `homevoice/app` (Kotlin/Compose) and `homevoice/tools/voice-test.sh` are gone;
  the Arbitrator app replaced them. `homevoice/` keeps the EVK LLM app, the
  NanoC6 and Pi scanners, and the reference copy of the `homevoice_*`
  automations. The Gradle project there now builds `:evk` only.
- MeatHandler (meatpi repo) dropped its own voice, facts, weather and
  automation code. It only forwards `/v1/*` and passes the scanners'
  `/api/voice/presence` reports on.

## 2026-12-21: Fixes from the review of recent changes

- `crates/arbitrator-app/src/android.rs`: Android can start a new activity
  before the old one's `android_main` returns. The old run's cleanup used to
  clear the activity handle anyway, which cut the new screen off from speech,
  the Keystore and settings until a restart. Each run now tags the handle and
  clears it only if it is still its own.
- `crates/arbitrator-server/src/automations.rs`: a new automation's id now
  skips every id Home Assistant already has, not just the ones in
  Arbitrator's database, so after a database reset a new rule can't
  overwrite an HA automation. If HA can't be reached the save fails, as it
  would have anyway.
- Automation editor: no more "Enoch" or guessed `person.<name>` fallback when
  no people are known. The person stays blank and saving asks you to pick
  one.

## 2026-12-21: Measured floor heights

The stairs check assumed every storey is 2.8 m, but the phone logged a 2.4 m
flight, so two real flights could fall short of the 4.6 m that two floors
needed. Each floor can now carry its height up to the next floor.

- Migration 0007 adds `floors.height_m`. Arbitrator's own value: no source
  sets it and sync leaves it alone. `PATCH /v1/floors/{id}` and
  `POST /v1/floors` take `height_m` (1 to 10 m, `null` forgets it);
  `GET /v1/home` returns it. A change reloads the presence floors at once.
- `presence/tracker.rs`: a flight counts when the climb reaches 1.8/2.8 of
  that flight's height; reaching a floor two away needs every flight in
  between in full plus that share of the last one. Floors without a height
  count as 2.8 m, so nothing changes until heights are set.
- App: in the room menu, each floor with one above gets an "↑ Height" button.
  It opens a box to type the height in. On a phone with a barometer it also
  offers Start / Done: Start reads the height where you stand, walk the
  stairs, stand still for 30 s (the app counts it), press Done, and the
  difference is saved as that floor's height. `altimeter.rs` is the
  per-platform piece; only Android (`FloorMeter.kt`) has one so far.
- The height editor has a "Next: <floor> up" button that moves on to the
  flight above, so the whole house can be measured in one walk.
- Room menu floor rows now use two lines: name and order arrows, then
  bordered "Stairs up" and "Put here" buttons. The old grey "↑ Height" was
  easy to miss, and long floor names got cut off on phones.
- A floor whose stairs have no height yet shows an amber "Stairs up: set
  height" button (new `attention` button style), since presence falls back
  to 2.8 m there. "No floor" is now a bordered "Remove from floor" button.
- The room menu scrolls as a whole when it is taller than the screen. On a
  360 dp phone with three floors and five rooms to merge into, its footer
  buttons used to hang below the box; the merge list no longer has its own
  small scroll area.
- Room menu floors are one row each again: a grip and the name (drag it to
  reorder, replacing the up/down arrows), the height ("2.43 m", or an amber
  "Set floor height"), and "Move here" (was "Put here"). The menu doesn't
  scroll while a floor is being dragged. `view::place_floor` turns a drop
  into level changes, same rules as the old arrows.
- Floor drag fixes: the drag was measured on the moving row, so each step
  ate into the finger's distance and it felt like it resisted. It is now
  measured on the row's resting place, and the rows it passes slide out of
  the way so the list re-sorts while dragging. Flickable `viewport-*`
  (deprecated) is now `content-*`.
- The room merge list waits behind a "Merge into another room" button
  (with Cancel), since merging is a once-in-a-while fix.

## 2026-12-21: Quicker Android rebuilds

Every Android build ran the Rust side with the release profile (thin LTO, one
codegen unit), so even a small change rebuilt the whole app crate and relinked
Slint and Skia for a couple of minutes. Cargo's cache in `target/` was working;
the time went into optimizing the final library.

- `Cargo.toml`: new `android-dev` profile, same speed on the phone as release
  (`opt-level = "s"`) but no LTO, 16 codegen units and incremental builds.
- `android/app/build.gradle.kts`: debug variants (Run in Android Studio) build
  with `android-dev`; release variants keep `release`. Override with
  `-Prust.profile=<name>`. Needs cargo-ndk 2.12 or newer for `--profile`.

## 2026-12-20: Room moves that skipped a floor

Recent moves showed Office (basement) to Loft (upstairs) to Family Room (main).
The stairs check only knew up from down, so one flight up made every higher
floor possible and the loudest scanner won. The Loft then stuck until the
"much louder" override moved it to the Family Room two minutes later.

- `presence/tracker.rs`: the climb has to be enough for the number of floors.
  After a floor change, the next climb is measured from that floor's height,
  not from partway up the stairs.
- Stairs count when they only show in the walk's last report, and carry into
  the next walk if no scanner had heard the phone yet.
- The override takes 60 s, not 20 s, for a room two or more floors away.
- After a restart, a saved phone that hasn't reported motion needs an 8 dB lead
  for 20 s to change room, so a resting phone no longer wanders.
- The "room changed" log line says why, with the phone's motion and climb.
- `MotionWatcher.kt`: reports the climb every 0.9 m, not 1.5 m, which could
  leave a whole flight under the server's 1.8 m.

## 2026-12-20: App review, fixes, optimizations, and UX redesign

### Phase 1: Code review fixes and optimizations

**Android JNI lifecycle and Kotlin shell**
- `crates/arbitrator-app/src/android.rs`: Replaced `OnceLock<AndroidApp>` with
  `Mutex<Option<AndroidApp>>` plus a drop guard in `android_main`, so recreating
  `MainActivity` updates the stored handle instead of keeping a dead pointer.
  `with_activity()` clones the handle and drops the lock before invoking JNI to
  prevent re-entrant deadlocks. Switched `files_dir()` to `OnceLock<PathBuf>` so
  a transient early `None` does not poison the cache.
- `android/app/src/main/java/com/enoch/arbitrator/BleBeaconService.kt`:
  Serialized `BleBeacon.register()` on a single-thread executor so rapid name
  changes execute in order. Marshaled `NetworkCallback` state updates and the
  `awayJob` mutation of `wasOnHomeWifi` onto the main thread with a `destroyed`
  guard, and removed the duplicate `registerWifiWatch()` call in `onCreate()`.
- `android/app/src/main/java/com/enoch/arbitrator/MotionWatcher.kt`: Switched
  walking/still timestamps from `System.currentTimeMillis()` to monotonic
  `SystemClock.elapsedRealtime()`.
- `android/app/src/main/java/com/enoch/arbitrator/Speech.kt`: Dispatched
  `UtteranceProgressListener` cleanup (`doneSpeaking()`) onto the main thread,
  called `doneSpeaking()` during `shutdown()` to restore media volume and
  abandon audio focus, and called `recognizer?.cancel()` on
  `ERROR_RECOGNIZER_BUSY` so retries recover.
- `android/app/src/main/java/com/enoch/arbitrator/PresenceApi.kt`: Drained and
  closed the HTTP response/error stream in `post()` so `HttpURLConnection` can
  reuse keep-alive connections cleanly.

**Rust state, speech, and performance**
- `crates/arbitrator-app/src/view.rs`: Extracted `status_and_active()` and
  `is_active()`. Updated `floors()` to count devices/active state in a single
  pass over visible devices and compute `can_up`/`can_down` once from
  `floor_order()` instead of building full `Tile` structs and calling
  `move_floor()` twice per floor.
- `crates/arbitrator-app/src/debug.rs`: Replaced manual checked subtraction with
  `s.reports.saturating_sub(old.reports)` to fix the Clippy
  `implicit_saturating_sub` warning.
- `crates/arbitrator-app/src/speech/desktop.rs`: Passed the input device's
  sample rate into `input()` so high-rate microphones (96/192 kHz) are capped at
  30 s of actual rate instead of 48 kHz * 30 s. Cached `default_voice` and
  `last_voice` on `Speaker` to avoid re-enumerating voices on every utterance
  and to properly restore the default voice when switching back to "System
  default".
- `crates/arbitrator-app/src/speech/model.rs`: Cleaned up `.bin.part` on any
  I/O error during model download, not only length mismatches.
- `crates/arbitrator-app/src/worker.rs`: Extracted `emit_presence()` to remove
  duplicated presence timing blocks. Added `changed: bool` to `Event::Voice`
  when a voice reply carried out an action (`r.ok && !r.action.is_empty()`).
- `crates/arbitrator-app/src/lib.rs`:
  - Cached `last_by_room` in `Screen` so live presence polls skip rebuilding
    the `floors` model when nobody changed rooms.
  - Added `close_settings_on_home` so "Find new devices" and unhiding a device
    do not close Settings (only saving connection settings closes it).
  - Reloaded the home (single ETag-backed fetch) after a voice command reports
    `changed: true`.
  - Debounced `person_name` and `home_ssid` text saves (400 ms), skipped no-op
    saves, updated `my_room` immediately when `person_name` changes, and flushed
    pending saves when Settings closes or the app exits.
  - Added `ThreadLocalGuard` to clear thread-locals when `run()` returns.
- `crates/arbitrator-app/examples/screenshot.rs`: Added `..Default::default()`
  to the `Screen` literal.

**Functional Slint UI fixes**
- `crates/arbitrator-app/ui/widgets.slint`: Clamped negative values in
  `Labels.ago()`, aligned the fan-light slider's `enabled` state with its
  switch (`!busy`), added bottom scroll clearance for the desktop floating mic
  button, and added an empty-room message in `DeviceGrid`.
- `crates/arbitrator-app/ui/app.slint`: Wired `busy`, `here`, `forget`, and
  `rename` into `DebugPanel` (fixing dead `PersonCard` buttons there). Clamped
  device menu modal height and wrapped `menu-mates` in a bounded `Flickable`.
  Added Enter-to-save on server URL/token fields and wired `prefs-text-changed`
  and `settings-closed`.

### Phase 2: UX and visual redesign ("Warm Modern Smart-Home Dark")

- **Design system (`crates/arbitrator-app/ui/theme.slint`)**: Replaced the cool
  slate palette with deep obsidian/charcoal surfaces (`#0b0d12`, `#10131a`,
  `#161a23`), subtle warm amber-tinted active card surfaces (`#241f18` with
  `#f5a623` accent), clean sky-blue navigation/presence accents (`#5ea8ff`),
  emerald live status (`#34d399`), and dark violet LLM card surfaces
  (`#1d1a2e` / `#2c2448`) for readable contrast.
- **Vector icon set (`crates/arbitrator-app/ui/icons.slint`)**: Added 24x24
  SVG `Path` icons (`Icons`), `VectorIcon` (using `tint` instead of deprecated
  `Rectangle.color`), and `DeviceBadge` so every device kind (light, fan,
  thermostat, blinds, garage door, lock/unlock, scene, automation, sensor) and
  navigation item renders crisply without font glyph fallbacks.
- **Custom controls and redesigned tiles (`crates/arbitrator-app/ui/widgets.slint`)**:
  - Replaced stock cyan/greenish `fluent-dark` `Button`, `Switch`, and `Slider`
    controls with custom `ActionButton`, `IconButton`, `ToggleSwitch`, and
    `DimmerSlider` components matching the app palette.
  - Note on Slint bindings: `ToggleSwitch` and `DimmerSlider` expose a
    `controlled` property. Use `controlled: true` with one-way bindings (e.g.
    device tiles) so clicks/drags only emit callbacks without breaking reactive
    bindings; use `controlled: false` with two-way bindings (e.g. Settings).
  - Kept `ActionButton` and `IconButton` at `horizontal-stretch: 0` and
    `max-width: self.min-width` so `HorizontalLayout`s never stretch pills.
  - Redesigned `DeviceTile` with `DeviceBadge`, amber active glow/border, hero
    values for thermostats (`20.5°` with circular `−` / `+` steppers) and
    sensors (`21.4 °C`), warm dimmer sliders, white/hue swatch separator, and
    clean divider bars for built-in fan/garage lights.
  - Made `DeviceGrid` adaptive: natural-height vertical card stack on narrow
    phones (`narrow: true`), multi-column fixed-height grid on desktop with
    bottom clearance for the floating mic button.
  - Upgraded `RoomRow` (left active indicator bar + amber count pill),
    `RoomChip`, and `PersonCard`.
- **Talk screen (`crates/arbitrator-app/ui/voice.slint`)**: Fixed low-contrast
  red/muted text on violet LLM cards, replaced the missing `✦` glyph with
  `Icons.sparkle`, updated `MicButton` colors, wrapped the command input bar in
  a card, and switched to `ActionButton`.
- **Navigation, Settings, Debug, and Modals (`crates/arbitrator-app/ui/app.slint`)**:
  - Desktop (`>= 640px`): clean `Header` with vertically centered icon/text
    controls, `236px` room sidebar with chevron floor arrows, room header with
    presence pill and `Edit room`, floating `MicButton`, and centered `People`
    modal.
  - Phone (`< 640px`): uncluttered `Header` (title, room subtitle, Refresh and
    Settings icon buttons), pinned `Edit room` button next to scrollable room
    chips, full-bleed `PeopleContent` view, and a 4-tab `BottomNav` bar (`Home`,
    `People` with count badge, `Talk`, `Debug` with live dot) blending into
    Android `safe-area-insets.bottom`.
  - Settings: centered `max-width: 660px` grouped `SettingsCard` sections with
    subtle dividers, Whisper download progress bar, and a compact dark-bordered
    `AboutSlint` card.
  - Modals: close buttons, section dividers, chevron icons, destructive
    confirmations in coral-red, and subtle drop shadows.
  - Resolved both Slint compiler warnings (`narrow` binding loop via explicit
    root `VerticalLayout` bounds, and `padding-bottom` on `Text`).

### Presence phantom-entry visibility and guards

- `crates/arbitrator-app/ui/widgets.slint` (`PersonCard`): Always show the
  phone's beacon ID beside its display name so duplicate installs or
  unexpected transmitters can be told apart and matched against
  Settings > This phone. Always expose the two-step confirmed `Remove` button
  (`danger` variant when stale or missing scanner readings, `ghost` variant
  otherwise) so a suspected phantom entry can be dropped to see whether a live
  beacon recreates it.
- `crates/arbitrator-server/src/presence/mod.rs` (`post_report`): Reject empty
  `beacon` strings with `400 invalid_request` so malformed scanner reports
  cannot create a phantom `"default"` person.
- `crates/arbitrator-server/src/presence/tracker.rs` (`record_at`): Do not
  insert an empty `BeaconTracker` or scanner entry for an unknown beacon whose
  adjusted RSSI is below `MIN_RSSI` (`-96.0` dBm). Added unit test
  `faint_report_for_unknown_beacon_does_not_create_phantom_entry`.
- `crates/arbitrator-server/tests/api.rs`: Added invalid-payload test coverage
  for blank `beacon` on `POST /v1/presence/report`.

### Android Gradle live Cargo output

- `android/app/build.gradle.kts`: Forwarded `cargoBuild`'s stdout and stderr
  line-by-line to Gradle's `lifecycle` logger (with `CARGO_TERM_COLOR=never` and
  `CARGO_TERM_PROGRESS_WHEN=never`) so Android Studio's Build Output displays
  every `Compiling ...` line live instead of sitting silent.

### People scanner row alignment

- `crates/arbitrator-app/ui/widgets.slint` (`PersonCard`): Reserved a fixed
  `54px` column slot for the `Here` button whenever `person.beacon` is set, and
  fixed the `SignalBar` stretch and RSSI/age column widths, so the winning room
  row aligns cleanly with the other scanner rows.

### Default Home view to current presence room

- `crates/arbitrator-app/src/view.rs`: Added `person_room(home, presence, person)`
  to resolve a person's current presence room (via `voice::room_for` and
  `match_room`) to a renderable `(house_id, room_id)`, with unit test
  `person_room_resolves_house_and_room_by_name_or_alias`.
- `crates/arbitrator-app/src/lib.rs`: Added `room_picked_by_user` and
  `presence_room_applied` on `Screen` plus `Screen::select_user_room()`. On
  initial load (both `Event::Home` and the first `Event::Presence`) and on
  `go-home` navigation, Home defaults to the user's current room (matched by
  `person_name` from Settings) when placed in a known room. Manual room/house
  selection and room merges pin the choice so periodic presence polls never
  jump rooms. Changing `person_name` in Settings also re-centers Home when the
  user hasn't pinned another room.
  - `crates/arbitrator-app/ui/app.slint`: Added `go-home()` callback invoked by
    the phone `BottomNav` Home tab, desktop `Done` from Talk/Debug, and tapping
    the `"In <room>"` header indicator (`my-room-clicked()`). On narrow phones,
    gave the room chips full width and added a compact room header row below
    them showing the active room title, `"<people> here"` badge, and `Edit room`
    button so the auto-selected room is always visible even when its chip is
    scrolled off-screen.

### Structured Automations (When / If / Then) backed by Home Assistant

- `crates/arbitrator-api/src/lib.rs`: Added `AutomationTrigger`,
  `AutomationCondition`, `AutomationAction`, `AutomationSpec`, `AutomationItem`,
  `HaPerson`, `AutomationsResponse`, `AutomationStatePatch`, and
  `codes::AUTOMATIONS_OFF`, plus serde round-trip tests.
- `crates/arbitrator-core/src/house.rs`: Added `AUTOMATION_KIND`, `list_rules()`,
  and `delete_rule()` to store structured `arbitrator_*` automations in the
  existing `rules` table (no migration required).
- `crates/arbitrator-connectors/src/home_assistant/map.rs`: Added `"id"` and
  `"last_triggered"` to `KEEP_ATTRIBUTES` so synced `automation.*` entities
  preserve their HA config ID (`homevoice_*`, `arbitrator_*`, etc.) and last
  run timestamp.
- `crates/arbitrator-server/src/automations.rs` and `src/lib.rs`: Implemented
  `/v1/automations` (`GET`, `POST`, `PUT /{id}`, `DELETE /{id}`,
  `POST /{id}/state`, `POST /{id}/run`). Validates and compiles When / If / Then
  specs into Home Assistant automation JSON (including `zone.entered` /
  `zone.left`, room presence `sensor.homevoice_room_<person>`, `room_empty`
  Jinja guard, `delay`, and device actions via `service_for`). Auto-generates
  plain-language descriptions when left blank. Surfaces legacy `homevoice_*`
  automations with descriptions for cleanup while protecting hand-written HA
  automations from edits or deletion. Falls back cleanly to synced DB entities
  when HA REST isn't configured. Added unit tests compiling all 4 legacy
  MeatHandler automations and API integration tests in `tests/api.rs`.
- `crates/arbitrator-app/src/client.rs` and `src/worker.rs`: Added client
  methods and worker commands/events for listing, creating, updating, deleting,
  toggling, and running automations.
- `crates/arbitrator-app/src/view.rs`: Kept the `Automations` routine entry
  always visible on the first house, and added pure helpers
  `automation_targets()`, `state_targets()`, When/If/Then summary formatters,
  and starter templates (`arrive_home`, `leave_home`, `room_light_on`,
  `room_light_off`, `blank`).
- `crates/arbitrator-app/ui/automations.slint`, `ui/app.slint`,
  `ui/widgets.slint`, `src/lib.rs`, `src/sample.rs`, and
  `examples/screenshot.rs`: Replaced the raw automation tile grid in the
  `Automations` view (`room-id == -1`) with structured `AutomationCard`s
  showing origin badges (`Arbitrator`, `Legacy`, `Home Assistant`), descriptions,
  `WHEN` / `IF` / `THEN` summaries, toggle/run/edit/confirmed-remove controls,
  quick-start template chips, and a full When / If / Then
  `AutomationEditorModal` wizard. Added sample automations and
  `automation-editor*.png` screenshots.

### Automation room fixes

- `crates/arbitrator-server/src/presence/mod.rs`: A room change now writes the
  house-wide sensor (with `occupants`) before the person's own sensor. Rules
  trigger on the person's sensor, so "nobody else is in the room" used to read
  the old picture. No hold time is needed any more. Writes go one at a time and
  read who is where at that moment, so two people moving at once can't leave
  stale data behind.
- `crates/arbitrator-server/src/presence/tracker.rs`: Fixed lost room changes.
  Another phone's report or the People screen could be what settled a move, and
  that move was then never sent to Home Assistant. Each phone now remembers the
  last room it announced.
- `crates/arbitrator-server/src/automations.rs`: Rules match every name a room
  goes by (its name, its aliases and the scanners' own spelling), and occupancy
  conditions ignore case. After a room is renamed, merged or given aliases, the
  rules that use it take its new name and are sent to Home Assistant again,
  except rules deleted there.
- `crates/arbitrator-core/src/edit.rs`: Renaming a room keeps its old name as an
  alias, because the scanner still reports it.
- `crates/arbitrator-app/src/lib.rs` and `src/view.rs`: Opening a rule whose
  room, person or trigger device is gone keeps it, marked "(not found)", instead
  of picking the first one in the list.
- Added `crates/arbitrator-server/tests/automations.rs`, which checks all this
  against a stand-in Home Assistant, and an
  `automation-editor-missing-phone.png` screenshot.

### Tightened device combine compatibility

- `crates/arbitrator-api/src/lib.rs`: Added `is_combinable_kind()`,
  `can_combine_kinds()`, and `codes::INCOMPATIBLE_DEVICES` as the single source
  of truth for valid device merges (same physical controllable kind, or
  `light`/`switch`, `fan`/`light`, `cover`/`light`; never automations, scripts,
  scenes, or sensors).
- `crates/arbitrator-core/src/edit.rs` and `crates/arbitrator-server/src/lib.rs`:
  Added `EditError::IncompatibleDevices` (`422 incompatible_devices`), enforced
  `can_combine_kinds()` in `merge_devices()`, and reused
  `is_combinable_kind()` in `find_duplicates()`.
- `crates/arbitrator-app/src/view.rs` and `ui/widgets.slint`: Fixed
  `room_mates()` so the device menu's **Combine with** list excludes routines,
  non-combinable kinds, and incompatible pairs instead of offering every device
  sharing `room_id`. Added the `incompatible_devices` error label.

### Standing conventions and verification commands

- Never use em dashes in code comments, docs, or UI strings.
- Never commit real IP addresses, hostnames, or port numbers.
- Keep every user-visible Slint string wrapped in `@tr(...)`.
- Keep `AboutSlint` in Settings.
- Keep network traffic minimal: pull on open and manual refresh only (People
  and Debug panels are the only views that refresh on an interval while open).
- Useful commands:
  - `cargo clippy -p arbitrator-app --all-targets`
  - `cargo test -p arbitrator-app --lib`
  - `cargo run -p arbitrator-app --example screenshot -- target/shots`
  - `ANDROID_HOME=<sdk> ANDROID_NDK_HOME=<sdk>/ndk/29.0.13846066 JAVA_HOME=<jdk> cargo ndk -t arm64-v8a --platform 28 check -p arbitrator-app --lib --release`
  - `cd android && JAVA_HOME=<jdk> ./gradlew :app:compileDebugKotlin -x cargoBuild --offline`
