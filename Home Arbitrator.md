# Home Arbitrator

Dec 13, 2026 · @Enoch Carter · updated Dec 21, 2026 to match what is built

Home Arbitrator is one Rust service that owns the house's data. It keeps its own SQLite database of houses, floors, rooms, devices, state, phones, facts and history, fills it from Home Assistant and future sources through connectors, and serves two clients: the voice pipeline and a cross-platform Slint app. The name covers both the service and the assistant that speaks for it.

It runs on the MeatHandler Pi as its own binary, next to MeatHandler, and moves to the NUC later by copying one binary and one database file.

**Status (Dec 21, 2026):** milestones M1 to M5 are done. The voice pipeline and room presence run in Arbitrator, and the Slint app runs on the Mac and on Android. Still open: removing the old voice modules and the HomeVoice app, a second connector, and the move to the NUC.

## Goals and non-goals

The database is the product: Home Assistant becomes one source feeding it, not the thing the LLM and the app talk to.

**Goals**

- One database that the voice pipeline, the app and future automations all read.
- A connector trait, so new sources (Bond, the Z-Wave garage controller, Tuya lights, Alexa Devices, an online model) plug in without touching the core.
- Arbitrator's own names and aliases for devices and rooms, so "Main Thermostat Main Thermostat" becomes "living room thermostat" without a trip to Composer.
- Fits the Pi 3 next to MeatHandler: 32-bit armv7, 1 GB RAM shared. Target under 50 MB resident. Logs, counters and debug data stay bounded.
- Portable: one static binary and one database file.
- Minimal data traffic: the app pulls on open and on manual refresh, never polls. (The one exception is the People panel, which refreshes presence every few seconds only while it is open.)
- Ready to open source: translatable strings from day one.

**Not in v1**

- Speaking Zigbee, Z-Wave or Control4 directly. Home Assistant keeps doing that.
- Car and WiCAN data. They stay in MeatHandler and can become a connector later.
- Phone distance (GPS proximity). Home and away automations, like the garage door, stay in Home Assistant.
- Wake word and room microphones (Phase 5 of the voice assistant).
- An iOS release. The app is built so iOS can be added, but Android and desktop ship first.
- Multiple user accounts. One household, one token per client. (The schema allows several houses; the app assumes one.)

## Standing rules

- No real IP addresses or port numbers in anything committed. Real values live only in gitignored `.env` files on the Mac and in `/etc/arbitrator/env` on the Pi.
- No client hardware or platform specifics in the server. Phone sensors, BLE, speech and storage live in the app and its platform shells, built so more platforms (Linux, Windows, iOS) can be added. Server code for persistent services (MeatHandler, Alexa) is fine.
- Secrets in clients go in the OS keychain (desktop) or the Android Keystore, never in plain files.
- The app asks for each permission only when a feature actually needs it, at that moment.
- No em dashes in comments or anything distributable.

## Architecture

```text
 Slint app (Mac, Android)   BLE room scanners   Alexa (Lambda relay)
            \                      |                   /
             +------ MeatHandler: TLS front, passes /v1/* on ------+
                                   |
                         Arbitrator (loopback)
                      SQLite  |  voice  |  presence
                    /              |               \
       Home Assistant        llama-server on       Home Assistant
   (websocket push, REST)        the EVK          (room sensors out)
```

Every client goes through MeatHandler's TLS to Arbitrator, and Arbitrator alone talks to Home Assistant and the LLM. MeatHandler keeps the car, WiCAN ingest and the Home Assistant proxy, and passes the scanners' and the old app's routes on to Arbitrator.

## Arbitrator service

A Cargo workspace with a shared API crate, so the server and the Slint app compile against the same request and response types.

### Crates

| Crate | Role |
| --- | --- |
| `arbitrator-core` | Domain types, schema, migrations, queries. No network code. |
| `arbitrator-api` | Shared request and response types (serde) and error codes. Used by the server and the app. |
| `arbitrator-connectors` | The `Connector` trait and one module per source, so far Home Assistant. |
| `arbitrator-server` | The `arbitrator` binary: axum HTTP API, connector runtime, push, voice pipeline, presence engine, Alexa endpoint, CLI (`client add/list/revoke`, `import facts/rules/voice-log/phones`). |
| `arbitrator-app` | The Slint app for desktop and Android. |

Outside the workspace: `android/` is the Gradle project for the Android shell, `homevoice/` is the old Compose app and Pi BLE scanner code (kept until the new app fully replaces it), `deploy/` and `scripts/` hold the Pi install and deploy scripts.

Stack: tokio, axum, rusqlite (bundled SQLite, WAL mode), hand-rolled migrations on `PRAGMA user_version` (refinery capped the rusqlite version), reqwest with rustls, tokio-tungstenite for the Home Assistant websocket. Cross-built for `armv7-unknown-linux-gnueabihf`; `x86_64` for the NUC.

### Database

| Table | Holds |
| --- | --- |
| `sources` | Each connector instance (`ha_main`), its kind, house, status and last sync |
| `houses`, `floors` | One house per Home Assistant connector; floors from Home Assistant's floor registry, with a level order set in the app |
| `rooms` | Name, aliases, house, floor, which fields the user set by hand |
| `room_merges` | Rooms merged into another (for example Living Room into Family Room), so a re-sync doesn't bring them back |
| `devices` | Arbitrator's name, aliases, room, kind, hidden flag, preferred entity |
| `entities` | Link from a device to a source's ID (`light.office_color_lamp`), its domain, allowed actions and route (`via`, such as Control4 then Tuya) |
| `not_duplicates` | Device pairs the user said are not the same device |
| `state` | Latest state per entity, one row each |
| `events` | State changes and commands, append-only, trimmed to `ARB_EVENT_DAYS` (default 30) |
| `facts` | House facts (replaced `house-facts.md`) |
| `rules` | The answer gate and future rules |
| `commands` | Voice log (replaced `voice-log.jsonl`) |
| `phones` | Phone beacon ID and the name it goes by. Which room a phone is in stays in memory only |
| `clients` | App installs, scanners and relays, hashed token, last seen |

The split between `devices` and `entities` is what lets one physical device have a clean name and room in Arbitrator while its IDs come from Home Assistant, and lets one device be reachable through two routes (duplicates are found and merged in the app).

SD card care: write `state` in place, log to `events` only on real changes, batch writes, keep 30 days of events.

### Connectors

```rust
#[async_trait]
pub trait Connector: Send + Sync {
    fn id(&self) -> &str;              // instance, e.g. "ha_main"
    fn kind(&self) -> &'static str;    // type, e.g. "home_assistant"
    async fn discover(&self) -> Result<Discovery, ConnectorError>;
    async fn execute(&self, action: &Action) -> Result<Outcome, ConnectorError>;
    /// Live updates, for sources that push them.
    fn push(&self) -> Option<&dyn PushSource> { None }
    /// Layout write-back, for sources that keep their own rooms and floors.
    fn layout(&self) -> Option<&dyn LayoutSync> { None }
}
```

The Home Assistant connector discovers through the websocket API (states plus the area, floor, device and entity registries), runs actions with `call_service`, and keeps an always-on `subscribe_events` subscription for `state_changed` (`ARB_HA_PUSH`, on by default; push covers lights, switches, sensors, sun and weather, and reconnects with backoff). That push is LAN only, between two Pis; nothing is pushed to the phone. Room, floor and device placement edits made in Arbitrator are written back to Home Assistant's registries (`ARB_HA_WRITE_LAYOUT`, needs an admin token). Proximity entities are ignored (`ARB_HA_IGNORE`).

### API

Arbitrator listens on the Pi's loopback (`ARB_LISTEN`). MeatHandler terminates TLS on its public port and proxies `/v1/*` to Arbitrator: no new port forward and no second certificate.

| Route | Purpose |
| --- | --- |
| `GET /v1/health` | Liveness, no token |
| `GET /v1/home` | Houses, floors, rooms, devices and state in one response, with an ETag |
| `POST /v1/refresh` | Re-run discovery on every source and report what changed |
| `GET`, `PATCH /v1/devices/{id}` | Read or change name, aliases, room, hidden, preferred route |
| `POST /v1/devices/{id}/action` | Turn on or off, brightness, color, temperature, cover open/close/stop |
| `POST /v1/devices/{id}/merge`, `GET /v1/duplicates`, `POST /v1/duplicates/dismiss` | Find and merge one device reached two ways |
| `PATCH /v1/rooms/{id}`, `POST /v1/rooms/{id}/merge` | Rename, aliases, floor; merge two rooms |
| `POST /v1/floors`, `PATCH /v1/floors/{id}`, `PATCH /v1/houses/{id}` | Floors and their order; house name |
| `GET`, `PUT /v1/facts` | House facts |
| `POST /v1/voice`, `/v1/voice/refresh`, `/rooms`, `/facts`, `/gate` | Text plus room or beacon in, spoken reply out; re-sync and retry; the model on/off switch |
| `GET /v1/presence`, `/v1/presence/phone` | Who is in which room, scanner readings |
| `POST /v1/presence/report` | Scanner sightings (the scanners' old MeatHandler route is passed on here) |
| `POST /v1/presence/register`, `/motion`, `/away` | Phone name, walking or still plus stairs climbed, left home |
| `POST /v1/presence/room`, `/name`, `/forget` | "I'm here" correction, rename a phone, forget a phone |
| `GET /v1/push/traffic` | Per-entity push counters, to find noisy sensors |
| `POST /v1/alexa` | The "Arbi" Alexa skill (Amazon signature or relay token), outside the bearer check |

Auth: one bearer token per client, stored hashed in `clients`, so a lost phone, a scanner or the Alexa relay can be revoked on its own (`arbitrator client add NAME`).

Automations were planned as a `/v1/automations` wrapper; they are not built. The app shows Home Assistant's automations and scripts as a Routines section, and arrive/leave automations stay in Home Assistant.

## Voice

The model stays where it is (Qwen2.5-1.5B-Instruct Q4\_0 under llama-server on the EVK). Arbitrator builds everything it sees from the database. The pipeline, in order:

1. Memory ("remember that ..."), clock, sun and weather questions are answered directly.
2. "What room am I in" comes from the phone's room; state questions ("is the porch light on") are answered from `state`, in milliseconds and without guessing.
3. A phrase matcher handles plain on/off commands. Room-less ones ("turn off the light") use the room the speaker's phone is in. Words live in a per-language lexicon file.
4. Home Assistant Assist, when `ARB_HA_ASSIST` is on.
5. The model, held to a grammar generated from the real devices and their actions, using Arbitrator's short names. Spoken answers pass the answer gate or become "I don't know". A setting can turn the model off.
6. Actions run through the device's connector; every command is logged to `commands`.

A background thread keeps the model warm whenever llama-server comes up or the prompt changes (devices, names, facts). The app marks replies the model wrote.

**Alexa:** "Alexa, tell Arbi to ..." runs the same pipeline through a private development skill. Amazon reaches it through a Lambda relay (`docs/alexa/`), since Alexa endpoints must be on port 443 and the router's 443 belongs to the mesh's admin page. After 6.5 s Alexa says "Working on it" and the command keeps running.

## Room presence

BLE room scanners (Pi Zeros and NanoC6 boards) hear each phone's beacon and report to Arbitrator. The engine (moved from MeatHandler in PR 55):

- **Motion gate:** a phone that has been still never changes room; a moving phone uses the signal rule (4 dB stronger for 2 s). This stopped about 430 false flips a day between the Family Room and Loft scanners.
- **Floor gate:** without a 1.8 m barometer climb, only rooms on the same floor; with one, only other floors (up or down from the floor levels).
- **Way out:** a much stronger signal (12 dB for 20 s) overrides the gates, and "Here" in the People panel puts a person in a room by hand.
- Room changes go to Home Assistant as `sensor.homevoice_room_<person>` and the house-wide Current Room sensor, for automations. People Home Assistant says have left home are cleared.
- Only phone names are stored (`phones`). Rooms and last-heard times are memory only.

## The app

A Slint app with a Rust core, plus thin per-platform shells for what Slint can't reach. The same UI runs on desktop and phone; Android-only settings show only on Android.

| Feature | Where it lives |
| --- | --- |
| Rooms, floors, device controls, duplicates, room edits, People panel, debug panel, talk, settings | Slint UI (`crates/arbitrator-app/ui`) |
| API client, worker threads, settings file (`settings.json`), voice history | Rust core |
| Login (server URL and token) | macOS/Windows/Linux keychain; Android Keystore (AES-GCM) |
| Speech to text | Desktop: Whisper base.en on the computer (downloaded in Settings, recording never leaves it). Android: `SpeechRecognizer` in the Kotlin shell |
| Text to speech | Desktop: system voices. Android: `TextToSpeech` in the Kotlin shell |
| BLE beacon, step sensor (motion gate), barometer (stairs), Home Wi-Fi check | Android Kotlin services; beacon ID fixed per phone from `ANDROID_ID` |
| Push-to-talk home screen widget | Android Kotlin (opens the app listening) |

The header shows the room the scanners put you in. Every string uses `@tr()`.

**Android build:** `android/` (package `com.enoch.arbitrator`), `MainActivity` extends `NativeActivity` and loads the Rust library built by cargo-ndk from a Gradle task. Gradle 9.5.1, AGP 9.2 with built-in Kotlin, compileSdk 36, NDK 29 (with a small `std::__hash_memory` shim for Skia), runs on JDK 17 to 26. The app draws edge to edge and pads by the system bar insets.

**License:** Slint is free under GPLv3 for open source apps, or under its royalty-free license if the app shows the Slint attribution; `AboutSlint` sits at the bottom of Settings, so both paths stay open.

## Moving off MeatHandler

1. ~~Run Arbitrator beside MeatHandler on loopback, read-only.~~ Done (M1).
2. ~~Import `house-facts.md`, `answer-rules.json` and `voice-log.jsonl`.~~ Done (`arbitrator import ...`, M2).
3. ~~Move voice, house facts, weather into Arbitrator; MeatHandler forwards `/api/voice`.~~ Done (M3). Room presence moved too (PR 55). Automations stay in Home Assistant.
4. ~~Ship the Slint app against `/v1`.~~ Done on Mac and Android (M4, M5).
5. **Next:** remove `voice.rs`, `house.rs`, `weather.rs`, `automations.rs` and `presence.rs` from MeatHandler, and `homevoice/` from this repo once the new app has fully replaced it. MeatHandler keeps the car, WiCAN ingest, the Home Assistant proxy and its TLS front.
6. Move to the NUC: copy the binary and `arbitrator.db`, point MeatHandler's upstream at the NUC.

## Milestones

- [x] **M1: Core and sync.** Database filled from Home Assistant; `/v1/home` returns rooms and devices with state.
- [x] **M2: Naming and data import.** Rename devices and rooms, aliases; facts, rules and the voice log imported.
- [x] **M3: Voice moved.** `/v1/voice` live, prompt and grammar from the database, live state by push.
- [x] **M4: Desktop app.** Rooms, floors, controls, duplicates, room edits, talk with Whisper, settings.
- [x] **M5: Android app.** Same app on the phone with the Kotlin shell: talk, spoken replies, beacon, motion and stairs, widget.
- [ ] **M6: Second connector.** Bond (or another source) added through the connector trait, proving the core needs no change.
- [ ] **M7: NUC.** Arbitrator running on the NUC; Pi left with MeatHandler only.

## Decisions made

- **Repo:** its own repository, HomeArbitrator, apart from meatpi (no submodule).
- **Live state:** Home Assistant `state_changed` push, always on. The phone still only pulls.
- **App shape:** Slint everywhere, with a thin Kotlin shell on Android for speech, Keystore, sensors, beacon and the widget.
- **Presence:** the scanners report to Arbitrator through MeatHandler's pass-through, not through Home Assistant (Bermuda, ESPresense). Room results are written back to Home Assistant as sensors.
- **Desktop speech:** Whisper on the computer, not server speech-to-text.
- **Layout sync:** room and floor edits in Arbitrator are written back to Home Assistant to keep the two in step.

## Open questions

- **Names and Alexa:** Arbitrator's names win for voice and the app. Should they also go to the Alexa side (Home Assistant's Alexa link is on Enoch's account; the house Echos are on his wife's)?
- **Event retention:** 30 days on the SD card; longer once on the NUC's disk?
- **Maybe later:** NanoC6 scanner firmware updates over Wi-Fi (needs a two-slot partition layout and one last USB flash per board). Not started until asked.
