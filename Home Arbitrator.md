# Home Arbitrator

Dec 13, 2026 · @Enoch Carter

Home Arbitrator is one Rust service that owns the house's data. It keeps its own SQLite database of rooms, devices, state, people, facts and history, fills it from Home Assistant and future sources through connectors, and serves two clients: the voice LLM and a new cross-platform Slint app. The name covers both the service and the assistant that speaks for it.

It starts on the MeatHandler Pi (10.43.1.57) as its own binary, next to MeatHandler, and moves to the NUC later by copying one binary and one database file.

**Scope of v1:** everything the voice path in MeatHandler does today (voice route, house facts, answer gate, automations, command log), rehomed onto the Arbitrator database, plus a Slint app for Android and desktop. Car and WiCAN data stay in MeatHandler.

## Goals and non-goals

The database is the product: Home Assistant becomes one source feeding it, not the thing the LLM and the app talk to.

**Goals**

- One database that the LLM, the app and future automations all read.
- A connector trait, so new sources (Bond, the Z-Wave garage controller, Tuya lights, the BLE room scanners, Alexa Devices, an online model) plug in without touching the core.
- Arbitrator's own names and aliases for devices and rooms, so "Main Thermostat Main Thermostat" becomes "living room thermostat" without a trip to Composer.
- Fits the Pi 3 next to MeatHandler: 32-bit armv7, 1 GB RAM shared. Target under 50 MB resident.
- Portable: one static binary and one database file.
- Minimal data traffic: the app pulls on open and on manual refresh, never polls.
- Ready to open source: translatable strings from day one.

**Not in v1**

- Speaking Zigbee, Z-Wave or Control4 directly. Home Assistant keeps doing that.
- Car and WiCAN data. They can become a connector later.
- Wake word and room microphones (Phase 5 of the voice assistant).
- An iOS release. The app should build for iOS, but Android and desktop ship first.
- Multiple households or user accounts. One household, one token per client.

## Architecture

&#91;embedded content: Home Arbitrator architecture · clients, service, sources\]

Every client goes through MeatHandler's TLS to Arbitrator, and Arbitrator alone talks to Home Assistant, the LLM and future sources. Dashed boxes are where things live for now or are still to come.

## Arbitrator service

A Cargo workspace with a shared API crate, so the server and the Slint app compile against the same request and response types.

### Crates

| Crate | Role |
| --- | --- |
| `arbitrator-core` | Domain types, schema, migrations, queries. No network code. |
| `arbitrator-api` | Shared request and response types (serde) plus a typed client. Used by the server and the app. |
| `arbitrator-connectors` | The `Connector` trait and one module per source, starting with Home Assistant. |
| `arbitrator-server` | The binary: axum HTTP API, connector runtime, voice pipeline, LLM client. |
| `arbitrator-app` | The Slint app for Android and desktop. |

Stack: tokio, axum, rusqlite (bundled SQLite, WAL mode), refinery for migrations, reqwest with rustls, tokio-tungstenite for the Home Assistant websocket. Cross-build with `cross` for `armv7-unknown-linux-gnueabihf`, as MeatHandler does today; `x86_64` for the NUC.

### Database

| Table | Holds |
| --- | --- |
| `sources` | Each connector instance (`ha_main`, later `bond`), its config, status and last sync time |
| `rooms` | Name, floor, spoken aliases |
| `devices` | Arbitrator's name, aliases, room, kind, hidden flag |
| `entities` | Link from a device to a source's ID (`light.office_color_lamp`), its domain and allowed actions |
| `state` | Latest state per entity, one row each |
| `events` | State changes and commands, append-only, trimmed to a retention window |
| `facts` | House facts (replaces `house-facts.md`) |
| `presence` | Person, room, how it was detected (Wi-Fi map, BLE, GPS), time |
| `rules` | The answer gate, later rules made by voice |
| `commands` | Voice log (replaces `voice-log.jsonl`) |
| `clients` | App installs and scanners, hashed token, last seen |

The split between `devices` and `entities` is what lets one physical device have a clean name and room in Arbitrator while its IDs come from Home Assistant, and later lets a device be reachable through two sources.

SD card care: write `state` in place, log to `events` only on real changes, batch writes, and keep 30 days of events by default.

### Connectors

```rust
#[async_trait]
pub trait Connector: Send + Sync {
    fn id(&self) -> &str;
    /// Full list of what this source exposes. Run at start and on refresh.
    async fn discover(&self) -> Result<Vec<DiscoveredEntity>>;
    /// Carry out one action on one of this source's entities.
    async fn execute(&self, action: &Action) -> Result<Outcome>;
    /// Optional push updates. Sources without it are refreshed on demand.
    async fn subscribe(&self, tx: mpsc::Sender<StateChange>) -> Result<()> { Ok(()) }
}
```

The Home Assistant connector uses the websocket API: `get_states` for discovery, `call_service` for actions, and optionally `subscribe_events` for `state_changed`. That subscription is push over the LAN between two Pis, with no polling and nothing sent to the phone.

### API

Arbitrator listens on `127.0.0.1:8095`. MeatHandler already terminates TLS on 8443 with the No-IP certificate, so it proxies `/v1/*` to Arbitrator: no new port forward and no second certificate.

| Route | Purpose |
| --- | --- |
| `GET /v1/home` | Rooms, devices and current state in one response, with an ETag so an unchanged refresh costs almost nothing |
| `POST /v1/refresh` | Re-run discovery on every source and report what changed |
| `POST /v1/devices/{id}/actions` | Turn on, set brightness, set temperature and so on |
| `GET`, `PATCH /v1/devices/{id}` | Read or change name, aliases, room, hidden |
| `POST /v1/voice` | Text plus room in, spoken reply out (replaces `/api/voice`) |
| `GET`, `PUT /v1/facts` | House facts |
| `GET /v1/events?since=` | Activity feed |
| `POST /v1/presence` | Room sightings from the phone or the BLE scanners |
| `GET`, `POST`, `DELETE /v1/automations/{id}` | Wraps Home Assistant's automation config, limited to IDs starting `arbitrator_` |

Auth: one bearer token per client, stored hashed in `clients`, so a lost phone or a scanner can be revoked on its own.

## The LLM

The model stays where it is (Qwen2.5-1.5B-Instruct Q4\_0 under llama-server on the EVK, 10.43.1.211:8080). What changes is that Arbitrator builds everything it sees from the database.

- **Prompt from the database.** The device list uses Arbitrator's short names, not Control4's joined ones. Shorter names cut the cold read (about 560 tokens and 45 s today) and make choices more reliable.
- **Grammar from capabilities.** The one-line action grammar is generated from `entities`, so each device still only gets the actions that fit it.
- **State questions skip the model.** "Is the porch light on" or "what's the loft at" are answered straight from `state`, in milliseconds and without guessing.
- **Keep-warm follows the data.** Every change to devices, names or facts bumps a prompt version; the warm-up request runs when that version changes.
- **Same pipeline order:** local handlers (clock, facts, weather, sun), then the phrase matcher, then Home Assistant Assist, then the model behind the answer gate.
- **Room for routing later.** A model connector type lets non-house questions go to an online model such as the Gemini API, chosen by command type rather than keywords.

## Mobile and desktop app

Recommendation: a Slint app with a Rust core, plus a thin Kotlin shell on Android for the parts Slint can't reach.

Slint now targets Android, iOS and desktop from one Rust codebase. [Slint 1.15](https://slint.dev/blog/slint-1.15-released) added safe area and virtual keyboard handling for both phone platforms, and [Slint 1.17](https://slint.dev/blog/slint-1.17-released) added system tray icons, which suits a desktop build. Its iOS support runs through the [Winit backend and Skia renderer](https://docs.slint.dev/latest/docs/slint/guide/platforms/mobile/ios/) and needs a Mac to build.

What Slint does not wrap is the Android platform work HomeVoice depends on today:

| Feature | Where it lives |
| --- | --- |
| Rooms, devices, controls, facts, activity, settings | Slint UI |
| API client, local cache, room matching logic | Rust core (`arbitrator-api`) |
| Speech to text (Android `SpeechRecognizer`) | Kotlin shell, called over JNI |
| Text to speech, reply volume | Kotlin shell |
| Wi-Fi scans, BLE beacon | Kotlin shell, results handed to Rust |
| Home screen widget and listening card | Kotlin only (Android widgets can't be Slint) |

On desktop the same Slint app runs with no shell; talk falls back to typed text.

**Screens for v0:** Home (rooms), Room (devices with controls), Device (rename, aliases, room), Talk, Facts, Activity, Settings. Data loads on open and on pull to refresh, using the ETag.

**Translation:** write every string with Slint's `@tr()` from the start, which keeps the open source option open.

**License:** Slint is free under [GPLv3 for open source apps](https://raw.githubusercontent.com/slint-ui/slint/HEAD/LICENSE.md), or under its royalty-free license for desktop, mobile and web apps if the app shows the Slint attribution (the `AboutSlint` widget works). Either way your own code can stay MIT or Apache-2.0. Putting `AboutSlint` in Settings keeps both paths open.

## Moving off MeatHandler

The current HomeVoice app keeps working at every step, because MeatHandler forwards the old routes until the new app replaces it.

1. Run Arbitrator beside MeatHandler on `127.0.0.1:8095`, read-only: Home Assistant connector, database, `GET /v1/home`.
2. Import `house-facts.md`, `answer-rules.json` and `voice-log.jsonl` into the database.
3. Move `voice.rs`, `house.rs`, `weather.rs` and `automations.rs` into Arbitrator. MeatHandler forwards `/api/voice` to `/v1/voice`, so the Kotlin app sees no change.
4. Ship the Slint app against `/v1`.
5. Remove the voice modules from MeatHandler. It keeps the car, WiCAN ingest, the Home Assistant proxy on 8444 and TLS on 8443.
6. Move to the NUC: copy the binary and `arbitrator.db`, point MeatHandler's upstream at the NUC.

## Milestones

Each milestone ends with something usable on its own.

- [ ] **M1: Core and sync.** Database filled from Home Assistant; `curl /v1/home` returns rooms and devices with state.
- [ ] **M2: Naming and data import.** Rename a device and give it aliases through the API; facts, rules and the voice log imported.
- [ ] **M3: Voice moved.** `/v1/voice` live, prompt and grammar built from the database, old app working through the forwarded route.
- [ ] **M4: Desktop app.** Slint app on the Mac: rooms, devices, on/off and dimming, refresh.
- [ ] **M5: Android app.** Same app on the phone with the Kotlin shell: talk, spoken replies, room detection. Widget still Kotlin.
- [ ] **M6: Second connector.** Bond added through the connector trait, proving the core needs no change.
- [ ] **M7: NUC.** Arbitrator running on the NUC; Pi left with MeatHandler only.

## Open decisions

- **Repo:** a new `home-arbitrator` repo, or a workspace inside `meatpi`? A new repo keeps the scope tight and is easier to open source apart from the car code.
- **Live state:** subscribe to Home Assistant's `state_changed` push, or refresh only on demand? Push is LAN only and keeps the database current for the LLM; on-demand matches the minimal-traffic rule most strictly.
- **App shape:** Slint with a Kotlin shell (recommended), a full Slint app that drops the widget, or keep the Kotlin app and use Slint for desktop only?
- **Presence:** do the BLE scanners post to `/v1/presence` directly, or go through Home Assistant (Bermuda, ESPresense) and arrive as entities?
- **Names:** when an Arbitrator name and a Composer name disagree, Arbitrator's wins for voice and the app. Is that right for the Alexa side too?
- **Event retention:** 30 days is the starting guess for the SD card; longer once on the NUC's disk?

## Setting up the Claude Project

1. In claude.ai, create a Project named Home Arbitrator.
2. Export this doc as Markdown and add it to the Project's files. Add the Home Automation Voice Assistant reference too, for hardware, IPs and entity IDs.
3. Paste this into the Project instructions:

```text
Home Arbitrator is a Rust service (axum, SQLite) that owns the home's database. It runs on the MeatHandler Pi (10.43.1.57, armv7, 1 GB RAM) behind MeatHandler's TLS, syncs from Home Assistant (10.43.1.77) through connectors, feeds the voice LLM on the EVK (10.43.1.211:8080), and backs a Slint app for Android and desktop with a thin Kotlin shell. Use the Home Arbitrator doc for design and decisions, and the Home Automation Voice Assistant doc for hardware, IPs and entity IDs. Prefer Rust. Keep data traffic minimal: manual refresh, no polling. Car and WiCAN work stays in MeatHandler and is out of scope here.
```

4. Check the Project's memory setting, which decides whether it shares memory with Home Automation.
