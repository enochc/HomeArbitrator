# Home Arbitrator

Dec 13, 2026, updated Dec 31, 2026 · @Enoch Carter

Home Arbitrator is one Rust service that owns the house's data. It keeps its own SQLite database of rooms, devices, state, people, facts and history, fills it from Home Assistant and future sources through connectors, and serves two clients: the voice LLM and a cross-platform Slint app. The name covers both the service and the assistant that speaks for it.

It runs on the MeatHandler Pi as its own binary, next to MeatHandler, and moves to the NUC later by copying one binary and one database file.

**Where it stands (Dec 31, 2026):** sync, naming, voice, room presence, invite/setup, home-and-away watch, and structured Home Assistant-backed automations (When / If / Then wizard + legacy `homevoice_*` cleanup) run in Arbitrator. The voice model runs on a Raspberry Pi 5 (with the EVK as fallback), MeatHandler's old voice, weather, facts and automation modules have been removed from the `meatpi` repo, and the Slint app runs on desktop and Android with a redesigned warm-modern dark UI (custom controls, vector device icons, three tabs on the phone). Still to come: voice/text drafting for automations, activity and facts screens in the app, a second connector, and moving to the NUC. Setup, commands and API details are in [README.md](README.md); recent change notes are in [CHANGES.md](CHANGES.md); this doc is the design and the decisions.

**Scope of v1:** everything the voice path in MeatHandler does today (voice route, house facts, answer gate, automations, command log), rehomed onto the Arbitrator database, plus a Slint app for Android and desktop. Car and WiCAN data stay in MeatHandler.

## Goals and non-goals

The database is the product: Home Assistant becomes one source feeding it, not the thing the LLM and the app talk to.

**Goals**

- One database that the LLM, the app and future automations all read.
- A connector trait, so new sources (Bond, the Z-Wave garage controller, Tuya lights, Alexa Devices, an online model) plug in without touching the core. Home Assistant is the only one so far.
- Arbitrator's own names and aliases for devices and rooms, so "Main Thermostat Main Thermostat" becomes "living room thermostat" without a trip to Composer.
- Fits the Pi 3 next to MeatHandler: 32-bit armv7, 1 GB RAM shared. Target under 50 MB resident (about 10 MB on Dec 20).
- Portable: one static binary and one database file.
- Minimal data traffic: the app loads the home on open and on manual refresh, never polls. While it is on screen it holds one request open (`GET /v1/changes`) and hears only what changed; off screen it asks nothing. Coming back to the phone app after 30 seconds counts as opening it. The one exception is the People page, which refreshes every few seconds while it (or Room tracking, or a room's edge or sensor values) is open.
- Ready to open source: translatable strings from day one.

**Not in v1**

- Speaking Zigbee, Z-Wave or Control4 directly. Home Assistant keeps doing that.
- Car and WiCAN data. They can become a connector later.
- Wake word and room microphones (Phase 5 of the voice assistant).
- An iOS release. The app should build for iOS, but Android and desktop ship first.
- Multiple households or user accounts. One household, one token per client.

## Architecture

&#91;embedded content: Home Arbitrator architecture · clients, service, sources\]

Every client goes through MeatHandler's TLS to Arbitrator, and Arbitrator alone talks to Home Assistant, the LLM and future sources. The BLE scanners still post to MeatHandler's old `/api/voice/presence` route, which it passes on.

## Arbitrator service

A Cargo workspace with a shared API crate, so the server and the Slint app compile against the same request and response types.

### Crates

| Crate | Role |
| --- | --- |
| `arbitrator-core` | Domain types, schema, migrations, queries. No network code. |
| `arbitrator-api` | Shared request and response types (serde). Used by the server and the app, which has its own small client. |
| `arbitrator-connectors` | The `Connector` trait and one module per source, starting with Home Assistant. |
| `arbitrator-server` | The binary: axum HTTP API, connector runtime, voice pipeline, LLM client, room presence, Alexa endpoint. |
| `arbitrator-app` | The Slint app for Android and desktop. |

Stack: tokio, axum, rusqlite (bundled SQLite, WAL mode, numbered SQL migrations), ureq with rustls, tokio-tungstenite for the Home Assistant websocket. Cross-build with `cross` for `armv7-unknown-linux-gnueabihf`, as MeatHandler does today; `x86_64` for the NUC.

### Database

| Table | Holds |
| --- | --- |
| `houses`, `floors` | The home is House > Floors > Rooms > Devices. One house until a second is needed |
| `sources` | Each connector instance (`ha_main`, later `bond`), its status and last sync time |
| `rooms` | Name, floor, spoken aliases |
| `devices` | Arbitrator's name, aliases, room, kind, hidden flag, preferred route |
| `entities` | Link from a device to a source's ID (`light.office_color_lamp`), its domain, allowed actions and how the source reaches it |
| `state` | Latest state per entity, one row each |
| `events` | What devices did (state changes, without sensors, sun and weather), append-only, trimmed to a retention window |
| `facts` | House facts (replaced `house-facts.md`) |
| `rules` | The answer gate, later rules made by voice |
| `commands` | Voice log (replaced `voice-log.jsonl`) |
| `phones` | The name of each phone's beacon |
| `room_merges`, `not_duplicates` | Rooms merged by hand, and device pairs marked "not the same", so a sync doesn't undo them |
| `clients` | App installs and other clients, hashed token |

Which room a phone is in, and when it was last heard, live in memory only and start empty after a restart.

The split between `devices` and `entities` is what lets one physical device have a clean name and room in Arbitrator while its IDs come from Home Assistant, and lets a device be reachable by more than one route. Names, rooms, aliases and floors set in Arbitrator are never overwritten by a sync.

SD card care: write `state` in place, log to `events` only when a device really changed and never for sensors, write sensor changes in batches, and keep 30 days of events by default.

### Connectors

```rust
#[async_trait]
pub trait Connector: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> &'static str;
    /// Full list of what this source exposes. Run at start and on refresh.
    async fn discover(&self) -> Result<Discovery, ConnectorError>;
    /// Carry out one action on one of this source's entities.
    async fn execute(&self, action: &Action) -> Result<Outcome, ConnectorError>;
    /// Several actions that belong together, such as "off" for every light in
    /// a room. One by one unless the source can do better.
    async fn execute_all(&self, actions: &[Action]) -> Vec<Result<Outcome, ConnectorError>> { /* ... */ }
    /// Live updates, for sources that push them. Others are refreshed on demand.
    fn push(&self) -> Option<&dyn PushSource> { None }
    /// Layout write-back, for sources that keep their own rooms and floors.
    fn layout(&self) -> Option<&dyn LayoutSync> { None }
}
```

The Home Assistant connector uses the websocket API: `get_states` and the registries for discovery, `call_service` for actions, and `subscribe_events` for `state_changed`. That subscription is push over the LAN, with no polling, and only an app on screen hears of it. It is on by default (`ARB_HA_PUSH=0` turns it off). Actions go out on the same connection, and a room's lights in one message.

Room and floor edits made in Arbitrator are written back to Home Assistant (`ARB_HA_WRITE_LAYOUT=0` turns it off). Write-back is best effort: the edit is saved in Arbitrator either way.

### API

Arbitrator listens on the Pi's loopback (`ARB_LISTEN`). MeatHandler already terminates TLS on its public port with the No-IP certificate, so it proxies `/v1/*` to Arbitrator: no new port forward and no second certificate.

The main routes; the README covers most of them in more detail:

| Route | Purpose |
| --- | --- |
| `GET /v1/home` | Rooms, devices and current state in one response, with an ETag so an unchanged refresh costs almost nothing |
| `POST /v1/refresh` | Re-run discovery on every source and report what changed |
| `POST /v1/devices/{id}/action` | Turn on, set brightness, set temperature and so on |
| `GET`, `PATCH /v1/devices/{id}` | Read or change name, aliases, room, hidden, preferred route |
| `POST /v1/devices/{id}/merge`, `GET /v1/duplicates` | One thing reached two ways: find and merge |
| `PATCH /v1/rooms/{id}`, `/v1/floors/{id}`, `/v1/houses/{id}` | Names, aliases and layout; rooms can be merged too |
| `POST /v1/voice` | Text plus room or beacon in, spoken reply out (`/api/voice` is passed on here) |
| `GET`, `PATCH /v1/voice/gate` | Read or switch the answer gate |
| `GET`, `PUT /v1/facts` | House facts |
| `GET /v1/presence` | Who is in which room, the scanners and recent moves |
| `GET /v1/changes` | Held open until something the app shows changes, then answers with just that |
| `GET /v1/presence/watch` | Held open until one phone's room changes |
| `POST /v1/presence/report`, `/register`, `/motion`, `/away`, `/room`, `/mark`, `/unmark`, `/name`, `/forget`, `/scanner`, `/scanner/dismiss`, `/edge`, `/edge/try` | Scanner sightings, and what phones and people report |
| `POST /v1/alexa` | A private Alexa skill, "Alexa, tell Arbi to ...". Off unless set up; see [docs/alexa/README.md](docs/alexa/README.md) |
| `PUT /v1/rooms/{id}/rules/{rule}` | Switch a ready-made rule on or off in one room (`lights_follow`: from sunset to sunrise, lights on when someone comes in, off when the last person leaves, and on at sunset for someone already there unless `lights_at_sunset` is off for the room; with `tv_welcome` on, a TV that is on keeps them off and welcomes whoever comes in by name, day or night; `lights_follow` on a device puts it in or takes it out) |
| `GET`, `POST /v1/automations`, `PUT`, `DELETE /v1/automations/{id}`, `POST /v1/automations/{id}/state`, `/run` | Structured When / If / Then automations compiled to Home Assistant (`arbitrator_*`), plus listing/removing legacy `homevoice_*` automations and toggling/running other HA automations |

Not built yet: `GET /v1/events?since=` (activity feed).

Auth: one bearer token per client, stored hashed in `clients`, so a lost phone can be revoked on its own. A new device gets its token by typing a one-time code that a signed-in device shows (Settings > Add a device); any signed-in device can make one, since every client has the same rights. An invite is that code in a link: the phone's own messaging app opens with the text written, and the person sends it. The code sits after the link's `#`, so it reaches no server log or link preview, and the phone number stays on the phone. The link opens a page on the server whose button opens the app (`homearbitrator://join`), because Android's direct links need a site on port 443. The app shows which server an invite is for and waits for a tap, and asks before replacing a login. The scanners still use MeatHandler's token, since they post to its old route.

### Room presence

BLE scanners (NanoC6 boards and Pi Zeros) hear each phone's beacon and post sightings, which MeatHandler passes to `/v1/presence/report`. Arbitrator picks the room and writes changes to Home Assistant as `sensor.homevoice_room_<person>`.

- **A still phone keeps its room.** The phone reports when it starts and stops moving, so a noisy signal can't move it.
- **A room is kept for at least 5 seconds.** Walking past or between two scanners can't flip rooms and their lights; a room still louder after that is taken right then.
- **Floors need stairs.** The phone's barometer reports the climb; a walk without stairs stays on its floor, and one flight only reaches the next floor.
- **Marked rooms go by the whole picture.** Tap a room on the Room tracking page while walking in, and what every scanner hears there is saved (up to five times per room). From then on the marked room whose saved readings are closest wins, not the loudest scanner. Rooms nobody marked still go by the loudest. A mark holds no person, phone or time.
- **A scanner with a problem shows up in the app.** A quiet scanner may just have nobody near it, so the server learns how each one hears a phone compared with the others. One that says nothing for 12 minutes where it practically always hears a phone, or that drops out for 6 minutes or more three times in two hours, gets a warning on Home with details on the People page. No scanner is contacted and nothing more is sent. It can't tell while no other scanner hears a phone, and it needs about 80 minutes of a phone in a spot before it knows what to expect there.
- **A room's edge can be moved.** Between two rooms on one floor the line is where both scanners hear a phone equally well, which may be some steps from the door. The room's settings have a slider for it: so many dB are added to one of the two when they are compared. The lead and the time a change needs stay the same, stairs still decide between floors, and it is off (in the middle) until someone sets it. It no longer fits once a scanner is moved.
- **The phone hears at once.** While its owner walks, the phone holds one request open (`GET /v1/presence/watch`) that answers when the room changes. No always-on connection and no Google push service: the room can't change while the phone is still, so nothing is open then.
- **Faster beacon while walking.** Ten a second instead of one, because the scanners listen only a quarter of the time and otherwise took 5 to 15 seconds to notice a move.
- **Home Assistant says who left.** Its phone app knows by GPS when someone leaves home, and Home Assistant pushes that. They are taken out of their room once no scanner hears their phone. Each person's phone is picked on the People page and saved in Home Assistant. Only home or away is used, never a location.
- **The app can say it itself.** With "Tell when I leave and come home" on, Android wakes the app when the phone crosses a circle around the house (Home Assistant's home zone, 150 m at least), so nobody needs the Home Assistant app. The phone sends only "left" or "came home", how it came (driving, biking, walking or not sure) and whether it was connected to the car picked on it. Home Assistant gets a tracker per phone, `<name> (Arbitrator ....)`, and an "Arrived by" sensor with an `own_car` attribute, set just before the tracker turns to home so rules can use it.
- **No false arrivals.** A phone the scanners hear can't have left, so GPS drifting indoors is turned away and never becomes "left, then came home". An arrival the server hears more than 3 minutes late says "unsure" for how. Someone followed by another phone or tracker in Home Assistant stays with that until this one is picked under **Home and away**, so two sources never take turns.
- **Noticing takes a while.** Android says 2 to 3 minutes on average in the background, less while moving. Joining a home Wi-Fi named in Settings counts as an arrival too. If it is too slow for a garage door, brief GPS near home while connected to the car is the next step.
- **People can correct it.** "I'm here" in the app overrides the scanners, and phones can be renamed or removed.
- **Voice uses it.** "Turn off the lights" acts on the speaker's room, looked up from the phone's beacon.

## The LLM

The model is Qwen2.5-1.5B-Instruct Q4\_0 under llama-server on a Raspberry Pi 5. It moved there from the EVK on Dec 30, 2026; the EVK is the fallback. Arbitrator builds everything it sees from the database.

- **Prompt from the database.** The device list uses Arbitrator's short names, not Control4's joined ones. Shorter names cut the cold read (about 560 tokens and 45 s before the move) and make choices more reliable.
- **Grammar from capabilities.** The one-line action grammar is generated from `entities`, so each device still only gets the actions that fit it.
- **State questions skip the model.** "Is the porch light on" or "what's the loft at" are answered straight from `state`, in milliseconds and without guessing.
- **Keep-warm follows the data.** A warm-up request runs when llama-server comes up, or when devices, names or facts change the prompt.
- **Pipeline order:** music for an Echo and messages for the TV, direct answers (memory, clock, sun, weather, "what room am I in", device state), then the phrase matcher, then Home Assistant Assist, then the model.
- **Common commands skip the model.** On/off, brightness, color, warm or cool white and thermostat settings are matched directly, by device name or by room.
- **The answer gate is a switch.** It is open by default, so the model may answer anything except date arithmetic, which it gets wrong. Closed, it answers only math, unit conversions, house facts and small talk. The app marks replies the model wrote.
- **Words live in a language file.** What voice listens for and the replies it builds come from `voice/lang/en.json`; `ARB_VOICE_LEXICON` points at a translation. That includes how a question is recognized (by its opening or its ending) and how it is written for the model (`{text}?`, `¿{text}?`).
- **Room for routing later.** A model connector type lets non-house questions go to an online model such as the Gemini API, chosen by command type rather than keywords.

## Mobile and desktop app

Decided and built: a Slint app with a Rust core, plus a thin Kotlin shell on Android (`android/`) for the parts Slint can't reach.

Slint now targets Android, iOS and desktop from one Rust codebase. [Slint 1.15](https://slint.dev/blog/slint-1.15-released) added safe area and virtual keyboard handling for both phone platforms, and [Slint 1.17](https://slint.dev/blog/slint-1.17-released) added system tray icons, which suits a desktop build. Its iOS support runs through the [Winit backend and Skia renderer](https://docs.slint.dev/latest/docs/slint/guide/platforms/mobile/ios/) and needs a Mac to build.

What Slint does not wrap is the Android platform work, so it is split like this:

| Feature | Where it lives |
| --- | --- |
| Rooms, devices, controls, People, talk, settings | Slint UI |
| API client, network thread, settings file | Rust (`arbitrator-app`) |
| Speech to text (Android `SpeechRecognizer`) | Kotlin shell, called over JNI |
| Text to speech, reply volume | Kotlin shell |
| Server address and token (Android Keystore) | Kotlin shell |
| BLE beacon, motion and stairs | Kotlin shell, reported straight to Arbitrator |
| Room change notification | Kotlin shell |
| Home screen push-to-talk widget | Kotlin only (Android widgets can't be Slint) |

On desktop the same Slint app runs with no shell. Talk uses Whisper on the computer (a one-time model download) and the system voice, or typed text. The token is kept in the OS keychain.

**Android permissions:** ask for each one only when something in use needs it, never ahead of time.

| Permission | Asked for when | Why |
| --- | --- | --- |
| Microphone | The app first listens | Voice commands |
| Nearby devices, physical activity | Room tracking is turned on, in setup or in Settings | Broadcast the beacon, notice walking |
| Location, then "All the time" | A Home Wi-Fi name is set | Android treats the Wi-Fi name as location. The beacon never looks up where the phone is |
| Location all the time, physical activity | "Tell when I leave and come home" is turned on | Android watches the circle around home while the app is closed. Physical activity tells driving, biking and walking apart, and may be refused |
| Nearby devices | A car is picked | To list paired Bluetooth devices and see when the car connects. Which car stays on the phone |
| Notifications | "Tell me when my room changes" is turned on | Show the new room |

The beacon itself runs without notifications.

**Screens:** Home, which is one room's devices or the list of all rooms by floor (it opens on your room when presence knows it, matched by your name in Settings, and on the list otherwise), device and room editing, Talk, People (who is where; correcting, renaming and signals behind each person), Automations (one line and a switch per rule with its When / If / Then behind it, "Lights follow people", an editor wizard with starter templates, and the scripts and scenes in no room), Devices (find new ones, look-alikes, hidden ones), Floors and stairs (floor order and stair heights, for room presence), Settings, Room tracking (walk test, live presence telemetry and event log), and App log (the errors this device kept; nothing is sent). Facts and Activity screens are not built yet. Data loads on open and on Refresh (and once after a voice command changes a device), using the ETag.

**UI and navigation:** custom warm-modern dark theme (`ui/theme.slint`) with crisp 24x24 vector icons (`ui/icons.slint`) and custom switches, sliders, and buttons (`ui/widgets.slint`) replacing stock `fluent-dark` styling. Active lights, heat, and open covers glow warm amber, while navigation and presence accents use sky blue and LLM replies use high-contrast dark violet cards. Every screen is a `Page` (`ui/nav.slint`) under the same header: the way back, a title, and a line such as "You're here". On phones (`< 640px`) three tabs, `Home`, `Talk` and `More`, lead to them; `More` lists everything that isn't a room. On desktop (`>= 640px`) a sidebar has every room with who is there and what is on, then People, Automations, Set up and Talk. A room with lights starts with its main light switch (`RoomLightCard`), and each room in the phone's list has a bulb for the same. A tile shows the controls people use; a light's colored circle opens a color wheel with the last six picked colors (kept on the device), and everything else is in the "⋯" menu: the device's other controls first, then "Device settings" for its name, room and the like. What is set once and left alone waits behind a button there, in a room's settings and in Settings. Pages start with what is looked at most, and longer lists open from a line of their own (`ListRow` with `folds`). Sensors are plain lines after the tiles. The first launch goes through setup one step at a time (`ui/setup.slint`): a login, your name, and on phones room tracking and home and away, which can be skipped. Settings are grouped cards, including a compact `AboutSlint` card.

**Translation:** write every UI string with Slint's `@tr()`, which keeps the open source option open. No translations exist yet.

**License:** Slint is free under [GPLv3 for open source apps](https://raw.githubusercontent.com/slint-ui/slint/HEAD/LICENSE.md), or under its royalty-free license for desktop, mobile and web apps if the app shows the Slint attribution (the `AboutSlint` widget works). Our own code is MIT or Apache-2.0, and `AboutSlint` is in Settings, which keeps both paths open.

## Moving off MeatHandler

1. **Done.** Run Arbitrator beside MeatHandler on loopback: Home Assistant connector, database, `GET /v1/home`.
2. **Done.** Import `house-facts.md`, `answer-rules.json` and `voice-log.jsonl` into the database.
3. **Done in Arbitrator.** Voice, house facts, weather, room presence, and structured Home Assistant-backed automations (`/v1/automations`) run in Arbitrator. MeatHandler still passes the scanners' `/api/voice/presence` reports on, so they need no change.
4. **Done.** Ship the Slint app against `/v1`, on desktop and Android.
5. **Done.** The old HomeVoice phone app is removed, and so are MeatHandler's own voice, weather, facts and automation modules in the `meatpi` repo. MeatHandler keeps the car, WiCAN ingest, the Home Assistant proxy, its TLS front and the scanners' route. The 4 old `homevoice_*` rules are recreated in Arbitrator and removed from Home Assistant.
6. **To do.** Move to the NUC: copy the binary and `arbitrator.db`, point MeatHandler's upstream at the NUC.

## Milestones

Each milestone ends with something usable on its own.

- [x] **M1: Core and sync.** Database filled from Home Assistant; `curl /v1/home` returns rooms and devices with state.
- [x] **M2: Naming and data import.** Rename a device and give it aliases through the API; facts, rules and the voice log imported.
- [x] **M3: Voice moved.** `/v1/voice` live, prompt and grammar built from the database, old app working through the forwarded route.
- [x] **M4: Desktop app.** Slint app on the Mac: rooms, devices, on/off and dimming, refresh.
- [x] **M5: Android app.** Same app on the phone with the Kotlin shell: talk, spoken replies, room presence. Widget still Kotlin.
- [ ] **M6: Second connector.** Bond added through the connector trait, proving the core needs no change.
- [ ] **M7: NUC.** Arbitrator running on the NUC; Pi left with MeatHandler only.

## Decisions made

- **Repo:** its own repo, `HomeArbitrator`, apart from the car code in `meatpi`. The scanners and the EVK's LLM app (the fallback) live in it too, under `homevoice/`.
- **Live state:** subscribe to Home Assistant's `state_changed` push. It stays on the LAN and keeps the database current; an app on screen hears what changed.
- **App shape:** Slint with a Kotlin shell on Android.
- **Presence:** the BLE scanners report to Arbitrator (through MeatHandler's old route), not through Home Assistant. Arbitrator writes the result to Home Assistant.
- **Alexa:** a private custom skill through an AWS Lambda relay, because Alexa only calls port 443. It uses the voice pipeline, so Arbitrator's names apply there.
- **Permissions:** the Android app asks for a permission only when it is needed.
- **Private details:** real addresses, ports and tokens never go in the repo, only in gitignored files.

## Open decisions

- **Names:** when an Arbitrator name and a Composer name disagree, Arbitrator's wins for voice, the app and the Alexa skill. Should Alexa's own device names follow too?
- **Event retention:** 30 days is the default for the SD card (`ARB_EVENT_DAYS`); longer once on the NUC's disk?

## Setting up the Claude Project

1. In claude.ai, create a Project named Home Arbitrator.
2. Export this doc as Markdown and add it to the Project's files. Add the Home Automation Voice Assistant reference too, for hardware, IPs and entity IDs.
3. Paste this into the Project instructions:

```text
Home Arbitrator is a Rust service (axum, SQLite) that owns the home's database. It runs on the MeatHandler Pi (armv7, 1 GB RAM) behind MeatHandler's TLS, syncs from Home Assistant through connectors, feeds the voice LLM on a Raspberry Pi 5 (the EVK is the fallback), and backs a Slint app for Android and desktop with a thin Kotlin shell. Use the Home Arbitrator doc for design and decisions, and the Home Automation Voice Assistant doc for hardware, IPs and entity IDs. Prefer Rust. Keep data traffic minimal: manual refresh, no polling. Car and WiCAN work stays in MeatHandler and is out of scope here.
```

4. Check the Project's memory setting, which decides whether it shares memory with Home Automation.
