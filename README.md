# HomeArbitrator

Home Arbitrator is a Rust service (axum, SQLite) that owns the house's
database: rooms, devices, state, and later facts, people and history. It fills
that database from Home Assistant and future sources through connectors, and
serves two clients: the voice LLM path and a Slint app for Android and
desktop. The design and milestones are in [Home Arbitrator.md](Home%20Arbitrator.md).

`homevoice/` holds the room scanners and the EVK's LLM app (now the fallback),
left from the first voice setup, HomeVoice. Its phone app has been replaced by the
Arbitrator app and removed.

## The services

| Service | Runs on | Lives in | Status |
| --- | --- | --- | --- |
| **Home Arbitrator** (`arbitrator`) | MeatHandler Pi, loopback only (`ARB_LISTEN`) | `crates/` here | Running. Home Assistant sync, naming, facts, voice, automations, room presence |
| **Home Assistant** | its own box on the LAN | its own box | In use. Talks to Control4, Zigbee and Z-Wave |
| **MeatHandler** | MeatHandler Pi | [meatpi](https://github.com/enochc/meatpi) `meathandler-server/` | In use. TLS front, Home Assistant proxy, car data |
| **Voice LLM** (llama-server) | Raspberry Pi 5 | `deploy/voice-llm.service`, `scripts/llm-build.sh` | In use. The NXP EVK (`homevoice/evk/`) is the fallback |
| **BLE room scanners** | NanoC6 boards and Pi Zeros | `homevoice/nanoc6-ble/`, `homevoice/pi-ble/` | In use. Post sightings to MeatHandler, which passes them to Arbitrator |
| **Arbitrator app** (Slint) | Desktop and Android | `crates/arbitrator-app`, `android/` | In use. Rooms, devices, controls, push-to-talk, widget, room presence |

### How they connect

```
Arbitrator app --HTTPS--> MeatHandler --/v1/*--> Arbitrator (loopback)
Alexa relay ----HTTPS-------^   ^                    |  SQLite: arbitrator.db
BLE scanners ---HTTP------------+                    +--> Home Assistant ---> Control4, Zigbee, Z-Wave
             /api/voice/presence                     +--> llama-server on the Pi 5
                                                     +--> later: Bond, Z-Wave garage
```

- **Arbitrator** keeps its own database and its own names for devices and
  rooms. Home Assistant is one source that feeds it. Each connector
  implements the `Connector` trait (`discover`, `execute`, optional
  `subscribe`), so a new source does not touch the core.
- **Sync**: discovery runs once at start and on `POST /v1/refresh`. Between
  those, connectors that support push keep a subscription open, so state in
  the database stays current (Home Assistant pushes `state_changed`). Nothing
  polls, and an app on screen hears what changed (`GET /v1/changes`).
- **MeatHandler** keeps TLS and forwards `/v1/*` to Arbitrator on localhost
  when `MH_ARBITRATOR_URL` is set, so there is no new port forward and no
  second certificate. It also passes on the scanners' reports, and proxies
  Home Assistant on a second TLS port, so the Home Assistant phone app works
  at home and away.
- **The voice pipeline** runs in Arbitrator (`/v1/voice`). It answers clock,
  facts, weather and sun questions itself, matches plain "turn on the porch
  light" phrases, asks Home Assistant's Assist when it is on and knows the
  sentence (never its guesses, which can switch things), and only then asks
  the model on the Pi 5, with a prompt and grammar built from the
  database, using Arbitrator's device names, aliases and rooms.
- **Room presence**: the BLE scanners hear each phone's beacon and report it.
  Arbitrator works out the room and publishes per-person room sensors to Home
  Assistant.
- **Car and WiCAN data** stay in MeatHandler.

### Milestones

- [x] M1: Core and sync. `curl /v1/home` returns rooms and devices with state.
- [x] M2: Naming and data import (rename devices, aliases, facts, rules, voice log)
- [x] M3: Voice moved (`/v1/voice`, MeatHandler forwards `/api/voice`)
- [ ] M4: Desktop app
- [ ] M5: Android app
- [ ] M6: Second connector (Bond)
- [ ] M7: Move to the NUC

## Layout

| Path | What |
| --- | --- |
| `crates/arbitrator-core` | Domain types, SQLite schema, migrations, sync and queries. No network code. |
| `crates/arbitrator-api` | Request and response types shared by the server and its clients. |
| `crates/arbitrator-connectors` | The `Connector` trait and the Home Assistant connector. |
| `crates/arbitrator-server` | The `arbitrator` binary: HTTP API and connector runtime. |
| `crates/arbitrator-app` | The Slint app for desktop and (M5) Android. See [The app](#the-app). |
| `deploy/` | systemd unit and an example environment file for the Pi. |
| `scripts/make-app-icon.py` | Generates the app icon for Android and desktop from one set of shapes. |
| `scripts/llm-build.sh` | Builds llama.cpp (llama-server, llama-bench) for the Pi 5, the EVK or this machine and fetches the model. See [The voice LLM](#the-voice-llm). |
| `homevoice/` | The fallback EVK LLM app and the BLE scanners (Kotlin, Rust, Python). See [homevoice/README.md](homevoice/README.md). |

Voice, automations and room presence run here. MeatHandler, in the
[meatpi](https://github.com/enochc/meatpi) repo, fronts Arbitrator with TLS and
passes the scanners' `/api/voice/presence` reports on to `/v1/presence/report`.

## Running it

Real addresses and ports never go in the repo. Copy
[.env.example](.env.example) to `.env` (gitignored) and fill in your own;
the scripts and the app build read it from there. Below, `<port>` and the
`<...-host>` names stand for those values.

```bash
cargo test
# The server reads ARB_LISTEN, ARB_HA_URL, ARB_LLM_URL, ... from .env itself.
export ARB_HA_TOKEN=...            # a Home Assistant long-lived access token
cargo run -p arbitrator-server -- client add laptop   # prints a token once
cargo run -p arbitrator-server                         # serves on ARB_LISTEN
curl -H "Authorization: Bearer <token>" "http://127.0.0.1:<port>/v1/home"
curl -X POST -H "Authorization: Bearer <token>" "http://127.0.0.1:<port>/v1/refresh"
```

All settings come from `ARB_*` environment variables; see
[deploy/env.example](deploy/env.example). The Home Assistant token is only
ever read from the environment.

### API so far (M1 to M3)

| Route | Auth | Purpose |
| --- | --- | --- |
| `GET /v1/health` | none | Liveness for MeatHandler or systemd checks |
| `GET /v1/join` | none | The page an invite's link leads to, with a button that opens the app. The code is after the link's `#`, which browsers don't send. |
| `POST /v1/clients/code` | bearer | A code that lets one more device in: `{"code": "...", "valid_s": 1200}`. It works once, for 20 minutes, and is kept in memory only. |
| `POST /v1/clients/join` | none | `{"code": "...", "device": "Pixel 9"}`: trade a code for a client token of its own, `{"token": "..."}`. `403 bad_code` for one that is wrong, used or too old. After 100 wrong ones every code stops working. |
| `GET /v1/home` | bearer | Rooms, devices and current state, with an `ETag`. A room's `lights` are the ones that make up "the light" of the room: those its "Lights follow people" rule controls, one entity per device. Send `If-None-Match` to get `304` when nothing changed. `?include_hidden=true` adds hidden devices. |
| `POST /v1/refresh` | bearer | Re-run discovery on every source and report what changed per source |
| `GET /v1/devices/{id}` | bearer | One device, hidden or not |
| `PATCH /v1/devices/{id}` | bearer | Set `name`, `aliases`, `room_id`, `hidden`, `preferred_entity` (the entity id whose route is tried first), `lights_follow` (whether the "Lights follow people" rule controls it; `null` lets its kind and name decide). Leave a field out to keep it. `"name": null` goes back to the source's name; `"room_id": null` takes it out of any room. With layout write-back on, a room change goes to the device's sources too (see Layout write-back below). |
| `POST /v1/devices/{id}/action` | bearer | `{"action": "turn_on", "value": 40, "entity_id": "..."}`. Runs it through the device's connector and answers with the device once the source reports the new state (2 s at most). `entity_id` is optional: the entity matching the device's kind is used. |
| `POST /v1/devices/{id}/merge` | bearer | `{"from": 11}`: one thing reached two ways. `from`'s entities move into this device, its name becomes an alias, and it is deleted. Syncs keep them together. |
| `GET /v1/duplicates` | bearer | Device pairs that look like one thing: same room and kind, and the same name (`same_name`) or, for devices reached through different integrations, the same state and at least two equal levels such as brightness and color temperature (`same_state`) |
| `POST /v1/duplicates/dismiss` | bearer | `{"a": 10, "b": 11}`: not the same, stop suggesting it to anyone. `204`, and open apps hear of it through `GET /v1/changes` (`duplicates`) |
| `DELETE /v1/duplicates/dismissed` | bearer | Forget every such answer, for the whole home. Answers with the pairs to ask about again, as `GET /v1/duplicates` does |
| `PATCH /v1/rooms/{id}` | bearer | Set `name`, `aliases`, `floor_id`, same rules, and `lights_at_sunset` (whether "Lights follow people" also turns the lights on at sunset when someone is already there; `true` until it is switched off) and `tv_welcome` (while the room's TV is on, leave the lights off and welcome whoever comes in on its screen; `false` until it is switched on) |
| `POST /v1/rooms/{id}/merge` | bearer | `{"from": 7}`: one room known by two names. `from`'s devices move into this room, its name and aliases become aliases here, it takes `from`'s floor if it had none, and `from` is deleted. Later syncs put anything still in `from`'s source area here. With layout write-back on, Home Assistant gets the same merge: devices and entities move to the kept area, the old name joins its aliases, and the old area is deleted. |
| `POST /v1/rooms/{id}/lights` | bearer | `{"action": "turn_off"}`: switch the room's `lights` together, with `turn_on`, `turn_off` or `set_brightness` (`value` 0 to 100). On and off go to the lights not already so, since some remotes only toggle; a level goes to those that can dim and are on, or to all that can dim when none of them is. Answers `{"devices": [...], "failed": [ids]}` like a device action, without waiting for lights that were unavailable. An error only when every light failed; `422 no_lights` when the room has none picked. |
| `PUT /v1/rules/{rule}` | bearer | `{"off_after_min": 5}`: a ready-made rule's setting for the whole house. For `lights_follow`, how many minutes the lights stay on after the last person leaves (0 to 240; 0, the default, is at once). Coming back in time keeps them on. `204`. `GET /v1/automations` has it as `off_after_min`. |
| `PUT /v1/rooms/{id}/rules/{rule}` | bearer | `{"enabled": true}`: switch a ready-made rule on or off in one room. `lights_follow` turns the room's lights on when the first tracked person comes in and off when the last one leaves, from sunset to sunrise. It also turns them on at sunset when someone is already there, unless the room has `lights_at_sunset` off. With `tv_welcome` on, a TV there that is on keeps the lights from coming on, and whoever comes in is welcomed on its screen by name, day or night, once in 10 minutes. Its lights are every light there plus plugs named as one, unless a device's `lights_follow` says otherwise. `204`, or `422 no_lights`. `GET /v1/automations` lists every rule and room under `room_rules`, with each device it could control and the room's settings as `at_sunset` and `tv_welcome` (`null` without a TV that shows messages). |
| `POST /v1/floors` | bearer | Add a floor: `name`, optional `level` (0 ground, 1 up, -1 basement) and `house_id` |
| `PATCH /v1/floors/{id}` | bearer | Set `name`, `level`, `height_m` (metres up to the next floor, for room presence). Values set here win over the source. |
| `PATCH /v1/houses/{id}` | bearer | Rename a house |
| `GET`, `PUT /v1/facts` | bearer | House facts as a list, `{"facts": [...]}`, 4000 characters at most in all |
| `GET /v1/push/traffic` | bearer | What each push subscription has received since the service started, per entity, busiest first: `received`, `bytes`, `kept` (written), `dropped` (unwanted domain, or only unkept attributes changed), `last_at`. The busiest entities of each hour are also logged as `push traffic, last hour`. |
| `GET /v1/people` | bearer | Whether the people with a name in presence are home, from Home Assistant: `people` (`name`, `home`: `true`, `false` or `null` when it can't say, `phones`: the ids they are followed by) and `phones` (`id`, `name`, `home`, `of`: whose it is already). Never a location. `404 people_off` without such a source |
| `PUT /v1/people/phone` | bearer | `{"name": "...", "phone": "device_tracker..."}`: follow someone by this phone of the Home Assistant app, in place of the one before; without `phone`, by none. Saved in Home Assistant, where the person is added if missing. Answers like `GET /v1/people`. `422 unsupported_action` for a person written in its configuration file |
| `GET /v1/presence` | bearer | Who is in which room, from the BLE room scanners: `people`, each with `name`, `beacon`, `room`, `last_heard_s` and `scanners` (`room`, `rssi`, `age_s`, `fresh`, strongest first), plus `scanners` (each scanner's last report) `changes` (the last 30 moves) and `edges` (every two rooms on one floor whose edge can be set, with its `db`). With `?why=1` each person also has `choice`: the numbers their room is being decided by right now, for a debug view. Rooms and last heard times are memory only and start empty after a restart; phone names are saved. |
| `POST /v1/presence/report` | bearer | A scanner heard a phone: `{"room": "Office", "beacon": "7a3f-19b2", "rssi": -60, "offset": 0}`. Answers the phone's `room` now and whether it `changed`. A scanner with a light to switch adds its own setting as `led`; the answer has `led` when the app picked one. Room changes go to Home Assistant as `sensor.homevoice_room_<person>` and `ARB_PRESENCE_ENTITY` (default `sensor.homevoice_room`). The scanners' old MeatHandler route lands here. |
| `POST /v1/presence/register` | bearer | `{"beacon": "...", "person": "..."}`: this phone is this person. A name set by hand stays. `204` |
| `POST /v1/presence/motion` | bearer | `{"beacon": "...", "moving": true, "climb_m": 2.5}`: the phone is walking or still (`null`: can't tell) and how far it has climbed. A still phone keeps its room, except in the first 60 s after a walk; a walk without stairs stays on its floor, and one flight only reaches the next floor. `no_steps`: the walk began with a climb but no steps; `height_back`: back at the height from before it, which undoes the floor change; `pressure`: the minute before, for the log. `204` |
| `PUT /v1/presence/home-watch` | bearer | `{"beacon": "...", "on": true}`: this phone says itself when it leaves and comes home. Answers with the circle to watch, `lat`, `lon`, `radius_m`, asked from Home Assistant and not saved here. Home Assistant gets a tracker for the phone, linked to its person unless they are followed by something already. `on: false` removes it, `204`. `404 people_off` without such a source, `404 not_found` for a phone without a name |
| `POST /v1/presence/home` | bearer | `{"beacon": "...", "home": true, "by": "driving", "own_car": true}`: the phone left or came home. `by` is `driving`, `biking`, `walking` or missing when it isn't sure, `own_car` is missing when no car was picked. `204`; `409 still_heard` when it says it left but a scanner hears it, and the phone tries again |
| `POST /v1/presence/away` | bearer | `{"beacon": "..."}`: the phone left home Wi-Fi. `204` |
| `POST /v1/presence/off` | bearer | `{"beacon": "..."}`: the phone's beacon or Bluetooth was turned off. It is in no room until it is heard again, and its room sensors say `unknown`, which rules for leaving a room skip: its person may still be there. `204` |
| `POST /v1/presence/room` | bearer | `{"beacon": "...", "room": "..."}`: "I'm here", past what the scanners say. `204` |
| `POST /v1/presence/mark` | bearer | `{"room": "...", "beacon": "..."}`: "I just walked in here". What each scanner hears of that phone in the next 15 seconds is saved for the room (not whose phone, or when), and the room is recognised by it from then on. Also logs everything presence heard and did in the last and next 10 minutes; without a `beacon` that is all it does. `204`, or `404` for a phone no scanner has heard |
| `POST /v1/presence/unmark` | bearer | `{"room": "..."}`: forget what was saved for a room, such as after moving its scanner. `204` |
| `GET /v1/presence/phone` | bearer | `?beacon=...[&person=...]`: one phone's room and readings in MeatHandler's old shape, for the old phone app. |
| `GET /v1/changes` | bearer | `?cursor=...&home=...&wait_s=...`: held open until something changed after `cursor`, or for `wait_s` seconds (60 at most). Answers a new `cursor` with the changed `devices`, `presence` when someone moved, or `reload` when the home has to be fetched again. `home` is the `ETag` of the caller's `/v1/home?include_hidden=true`; without a `cursor` it says where to start from. |
| `GET /v1/presence/watch` | bearer | `?beacon=...&room=...&wait_s=...`: held open until the phone's room is no longer `room` (empty: in no room), or for `wait_s` seconds (60 at most), then `{"room": "..."}` (`null`: in no room). Without `room` it answers at once. For a client that wants to know about a move as it happens. |
| `POST /v1/presence/scanner` | bearer | `{"room": "Office", "led": false}`: switch a scanner's light, saved by room. It follows with its next report. `404` when no scanner there has said it has one. `204` |
| `POST /v1/presence/edge` | bearer | `{"room": "Bedroom", "next_to": "Hall", "db": 6}`: move the line between two rooms on one floor. The `db` (20 at most, either way) is added to `room` when the two are compared, so it wins that much sooner; 0 is the middle. Saved. `404` when they aren't two such rooms with a scanner that has reported, else `204` |
| `POST /v1/presence/edge/try` | bearer | `{"beacon": "...", "edge": {...}}`: the rooms the last 10 minutes would have given that phone with the `saved` edges and with this one (`tried`), each a list of `room` and `ago_s`. Empty without a recording, as for 10 minutes after a mark. Saves nothing |
| `POST /v1/presence/scanner/dismiss` | bearer | `{"room": "Office"}`: stop warning about a scanner listed in `troubles` of `GET /v1/presence`, such as one unplugged on purpose. It is watched again once it has reported for a while. `404` when nothing is wrong with it. `204` |
| `POST /v1/presence/forget` | bearer | `{"beacon": "..."}`. Drops a phone from the presence list (name, room, recent moves), such as one left over from an old app install. A phone that is still around comes back the next time a scanner hears it. Its saved name goes too. `204` |
| `POST /v1/presence/name` | bearer | `{"beacon": "...", "name": "..."}` (name up to 40 characters). Renames a phone by hand; the name sticks over the one the phone registers. An empty name hands naming back to the phone. Saved in the `phones` table, the only presence data kept on disk. `404` for an unknown phone, else `204` |
| `POST /v1/voice` | bearer | `{"text": "...", "room": "...", "beacon": "..."}` (without a room, the room presence puts `beacon` in). Runs the voice pipeline and answers with what MeatHandler's `/api/voice` did: `heard`, `room`, `ok`, `say`, `can_refresh`, `source`, `action`, `entity_id`, `value`, `gate`, `ms` |
| `POST /v1/voice/refresh` | bearer | Refresh every source, then warm the model if the device list changed. `devices`, `added`, `removed`, `warmed` |
| `GET /v1/voice/rooms` | bearer | Room names, `{"rooms": [...]}` |
| `GET`, `PUT /v1/voice/facts` | bearer | The same facts as one text, a fact per line, for the phone's editor |
| `POST /v1/alexa` | bearer (the Lambda relay), or Alexa signature | The endpoint of a private Alexa skill ("Alexa, tell Arbi to ..."). Runs the words through the voice pipeline and answers in Alexa's format. Off (404) unless `ARB_ALEXA_SKILL_ID` is set. Alexa reaches it through an AWS Lambda relay, since Alexa only calls port 443. Setup: [docs/alexa/README.md](docs/alexa/README.md) |

Names, rooms, aliases and floors set through the API are never overwritten by
sync. Everything else keeps following the source.

The home is House > Floors > Rooms > Devices. Home Assistant has no house, so
each source belongs to one (one Home Assistant is one house; there is one,
"Home", until a second is needed). Floors come from Home Assistant's floor
registry, with its levels, and areas become rooms on those floors. Floors a
person adds, and rooms moved between floors, stick across syncs.

Errors are JSON `{"code": "..."}` with stable codes (`unauthorized`,
`refresh_busy`, `source_unreachable`, `auth_failed`, ...) that clients
translate. The one exception is the voice reply's `say`, the English sentence
the phone speaks.

MeatHandler's `house-facts.md`, `answer-rules.json` and `voice-log.jsonl`
(with its rotated files) are copied in with
`scripts/arbitrator-deploy.sh --import`, or on the Pi with
`arbitrator import facts|rules|voice-log <file|->`. This was a one-time move:
MeatHandler no longer writes these files, and importing again would replace
the facts and rules here with its old ones (voice log lines already imported
are skipped).

A new device joins with a code from Settings > Add a device, on any device that
is signed in, and is listed under its model ("Pixel 9", "Pixel 9 2"). Clients are
also managed from the command line on the Pi:
`arbitrator client add <name>`, `arbitrator client list`,
`arbitrator client revoke <name>`. Only a SHA-256 of each token is stored.

### How sync works

Discovery runs once at start and on `POST /v1/refresh`. The Home Assistant
connector opens one websocket per refresh, reads `get_states` plus the area,
floor, device and entity registries, and closes it. Home Assistant areas
become rooms, Home Assistant devices group entities into one Arbitrator
device, and config and diagnostic entities are skipped. Besides the devices
you control, sensors, binary sensors, `sun.sun` and weather entities come in
too, so state questions and the sun times are answered from the database.
Entities of the integrations in `ARB_HA_IGNORE` (default `proximity`, the
phone's distance from home) are left out of discovery and push.

Push keeps state current between refreshes. Any connector can offer it by
implementing `PushSource` and returning it from `Connector::push`. Its
`subscribe` sends `Push::Subscribed` and then one `Push::Change` per change. The
server keeps each subscription open, reconnects with backoff (2 s doubling to
5 minutes), writes changes as they come (sensors in small batches), and
refreshes after a reconnect to catch what it missed. A source that loses power never closes its
connection, so after 5 minutes with no message the Home Assistant connector
sends one ping, and if nothing comes back within 30 seconds it drops the
connection and the server reconnects. While events keep arriving no ping is
sent. Home Assistant's subscription is one more websocket
with `subscribe_events` for `state_changed`; the connector drops other
domains and changes to attributes Arbitrator does not keep before they reach
the database. Push only updates entities Arbitrator already knows: a new
device still needs a refresh. `ARB_HA_PUSH=0` turns it off.

Actions go out on that same open connection, so a tap needs no connection and
login of its own; with push off, or while it reconnects, an action opens one.
A room command goes through `Connector::execute_all`, which for Home Assistant
is one `call_service` with every light in it. A source that doesn't implement
it gets the actions one by one. `POST /v1/devices/{id}/action` answers as soon
as the saved state shows what was asked for, or after 2 seconds, and so does
`POST /v1/rooms/{id}/lights`. "The lights" of a room are the same ones for that
request, for voice and for the "Lights follow people" rule: the ones picked in
the room's settings (`room_lights.rs`). With none picked, voice still takes
every light there.

Two actions take text, in `option`: `ask_assistant` has an Echo carry out a
request as if it had been spoken to it, and `show_message` puts a message on
an LG TV. Voice uses them for "play jazz in the family room" and "tell the TV
dinner is ready" (`voice/media.rs`). They need Home Assistant's Alexa Devices
and LG webOS TV integrations, each Echo and TV in its room, and a token of an
administrator.

Layout write-back is the other direction, and works the same way for any
source. A connector that keeps its own rooms and floors implements
`LayoutSync` and returns it from `Connector::layout`. The server then sends
it a `LayoutChange` (create or rename a room, put a room on a floor, merge
two rooms, create or update a floor, move a device to a room) in the
source's own ids, and the connector maps that onto its registries. A room or
floor made in Arbitrator is created in the source the first time something
from that source is put in it. For Home Assistant, moving a device moves every
Home Assistant device behind it as a whole, so a fan and its built-in light
always move together. Write-back is best effort: the edit is saved in Arbitrator either way.
`ARB_HA_WRITE_LAYOUT=0` turns it off (Home Assistant needs an admin token
for it).

Each refresh is one SQLite transaction. State rows are rewritten only when a
value or a kept attribute changes. `events` logs what devices did (a light went
off, a lock opened), not sensors, the sun, the weather or attribute changes,
and is trimmed to 30 days. Names and rooms a person sets later
(`name_set_by_user`, `room_set_by_user`) are never overwritten by sync.

### Building for the Pi

The Pi 3 is 32-bit armv7. With [cross](https://github.com/cross-rs/cross)
and Docker, as MeatHandler does:

```bash
cross build --release --target armv7-unknown-linux-gnueabihf -p arbitrator-server
# target/armv7-unknown-linux-gnueabihf/release/arbitrator, about 3 MB
```

SQLite is bundled, so the binary needs nothing beyond glibc. To build,
install and restart it on the MeatHandler Pi in one go (Docker running, ssh
access to the Pi):

```bash
scripts/arbitrator-deploy.sh               # cargo test, cross build, copy, install, restart
scripts/arbitrator-deploy.sh --token phone # make a client token on the Pi
scripts/arbitrator-deploy.sh --logs
```

On the Pi it runs as the `arbitrator` user under
[deploy/arbitrator.service](deploy/arbitrator.service), with the database in
`/var/lib/arbitrator` and settings in `/etc/arbitrator/env`. The first install
reuses MeatHandler's Home Assistant token (`MH_HA_TOKEN`) if there is one. It
listens on the Pi's loopback only, so test it there:
`ssh enoch@MeatHandler.local 'curl -s -H "Authorization: Bearer <token>" http://127.0.0.1:<port>/v1/home'`. Keep the single quotes: without them ssh drops the inner quotes and curl hangs.

### Connecting MeatHandler

1. Make a token for MeatHandler: `scripts/arbitrator-deploy.sh --token meathandler`.
2. On the Pi, add to `/etc/meathandler/env` and restart MeatHandler:
   `MH_ARBITRATOR_URL=http://<ARB_LISTEN>` and `MH_ARBITRATOR_TOKEN=<that token>`.

Arbitrator warms the LLM on its own (`ARB_LLM_WARM`).

## The app

`crates/arbitrator-app` is one Rust library with a Slint UI. The desktop
binary and, in M5, the Android shell load the same code:

- `client.rs`: a small blocking client for `/v1`.
- `worker.rs`: the network thread, so the UI thread never waits on a request.
- `view.rs`: turns a `Home` into floors, rooms and device tiles. Pure and tested.
- `secrets.rs`: keeps the server URL and token in the OS keychain.
- `setup.rs`: the steps of the first launch, on a device without a login.
- `prefs.rs`: everyday settings (your name, reply voice and volume, the
  phone's beacon options) in a JSON file in the OS settings folder.
- `voice.rs` and `speech/`: push-to-talk. See [Talking to the app](#talking-to-the-app).
- `ui/`: the window. Under 640 px wide it shows one page at a time and three
  tabs, Home, Talk and More (the phone layout); wider, a sidebar with every
  room sits beside the page.

Home opens on the room you're in (matched by "Your name" in Settings), and on
the list of all rooms when that isn't known. "All rooms" at the top left, the
Home tab, or Back goes from a room to that list.

A room with lights starts with its main light switch, which switches and dims
them together (`POST /v1/rooms/{id}/lights`). Each room in the list has a bulb
that does the same. The pencil at the top of a room says which lights count.
Dimming takes the ones that are on, or all of them when none is.

The "⋯" on a tile shows how the device is reached (for example "Home
Assistant → Control4 → Philips"), lets you pick the route used first, and
hides it. When two devices in a room look like one thing reached two ways, a
line under them asks about it. All such pairs, and the hidden devices, are
under More > Devices ("Set up" in a wide window).

It fetches the home when it opens and when you press Refresh, sending the
last ETag so an unchanged home costs a `304`. It never polls. Controls call
`POST /v1/devices/{id}/action` and show the state the server returns.
"Find new devices" (More > Devices) runs `POST /v1/refresh` first. On the
phone, coming back to the app after 30 seconds or more counts as opening it.

```bash
# Make a token for the desktop (prints it once):
scripts/arbitrator-deploy.sh --token desktop

cargo run -p arbitrator-app --release
# The first launch asks for the server, https://<meathandler-host>:<port>
# (MeatHandler forwards /v1), and the token above or a code from Settings >
# Add a device on another one, then for your name.
# ARB_APP_SERVER in .env fills in the server at build time, and
# ARB_APP_DOWNLOAD the link to get the app that invites carry.

# Screenshots with a made-up home, no server or display needed:
cargo run -p arbitrator-app --example screenshot -- target/shots
```

On a Mac, `cargo run` shows the app's icon only while it runs; the program file
itself can't have one. For an app with its icon in Finder and the Dock, that can
be kept in Applications:

```bash
cargo install cargo-bundle                         # once
(cd crates/arbitrator-app && cargo bundle --release)
open target/release/bundle/osx                     # drag Home Arbitrator to Applications
```

The token lives in the system keychain. On macOS a development build may
ask for your password after each rebuild; a signed release build won't.

On Linux the keychain is the Secret Service (GNOME Keyring or KWallet).
If none is running, the app still works but asks for the token each launch.

### Talking to the app

The mic button (bottom right of the home view) works like the phone's
push-to-talk: tap, speak, and it stops by itself after a pause (or tap again).
The words go to `POST /v1/voice` with the room the scanners put you in (set
"Your name" in Settings), and the reply is shown and read aloud. You can also
type a command. When a reply says a device is unknown, "Refresh devices and
try again" runs `POST /v1/voice/refresh` and resends it.

On desktop, speech-to-text is Whisper running on your computer (`whisper-rs`,
on the GPU on Macs). Settings downloads the `base.en` model once (about
148 MB) into the OS data folder; `ARB_WHISPER_MODEL=/path/to/ggml-*.bin`
uses another model file instead. Replies use the system voice (`tts`). On
Android the Kotlin shell will provide the phone's own recognizer and voice.

The first time you talk, macOS asks to allow the microphone for the app that
started it (Terminal, when run with `cargo run`). Linux builds need the ALSA
and speech-dispatcher headers: `sudo apt install libasound2-dev
libspeechd-dev libclang-dev cmake`.

### On Android

`android/` is the Android shell: a small Gradle project whose `MainActivity`
is a `NativeActivity` that hosts the same Rust library, so the phone runs the
same screens as the desktop. Kotlin does only what needs Android:

- `Speech.kt`: Android's speech recognizer and voice for push-to-talk (no
  Whisper model on the phone).
- `SecretStore.kt`: the server URL and token, encrypted with a key held in
  the Android Keystore.
- `MainActivity.kt`: the methods Rust calls through JNI (`src/android.rs`)
  and the permission prompts. Rule: ask for a permission only when something
  in use needs it. The microphone is asked for on the first voice command,
  nearby devices and physical activity once the beacon is on and a server is
  saved, location once a Home Wi-Fi name is set, notifications once "Tell me
  when my room changes" is on, location all the time once "Tell when I leave and
  come home" is on. The beacon's service itself runs without them.
- Home and away: `HomeWatch.kt` has Google Play services watch a circle around home
  and sends "left" or "came home" (`POST /v1/presence/home`) from a job that
  retries. `Trip.kt` works out how the phone came home. Both work with the beacon off.
- Room presence: `BleBeaconService.kt` advertises this phone's beacon while
  on home Wi-Fi, `MotionWatcher.kt` and `StairTracker.kt` report walking and
  stairs. They report to Arbitrator (`POST /v1/presence/register`, `/motion`,
  `/away`, `/off`), which tracks rooms itself, so the phone needs only its Arbitrator
  token. The beacon goes out once a second while the phone is still and ten
  times a second while walking, so the scanners notice a move sooner. The
  beacon uses the HomeVoice UUID the scanners look
  for, and each new install has a new beacon id.
- `RoomWatcher.kt`: while walking (and 15 s after), holds one
  `GET /v1/presence/watch` request open and shows a silent notification when
  the room changes. An open app also refreshes who is where. It runs only with
  the setting on or the app on screen, and sends nothing while the phone is
  still.
- `PttWidget.kt`: the home screen push-to-talk button. It opens the app
  listening and shows the last reply.

- `AppLog.kt`: keeps the services' warnings in a small file, for the app's
  log page (More > App log).

Settings live in `settings.json` in the app's files folder, where the
presence services will read them too.

Build and install from a Mac with Android Studio's SDK and NDK:

```bash
cargo install cargo-ndk
rustup target add aarch64-linux-android
# Android Studio > SDK Manager > SDK Tools: install NDK 29.0.13846066
cd android
./gradlew installRelease   # builds the Rust library with cargo-ndk first
```

The project uses Gradle 9.5.1 and AGP 9.2 (with AGP's built-in Kotlin). Gradle
runs on whatever JDK your setup picks (`JAVA_HOME`, `org.gradle.java.home` or
Android Studio's Gradle JDK); any JDK from 17 to 26 works. The app compiles to
Java 17 bytecode either way.

To share the app with family, build a copy into Google Drive:

```bash
scripts/app-share.sh   # My Drive/Home Arbitrator/HomeArbitrator.apk
```

It prints the file's link, which stays the same when you run it again for a new
version. Share the file in Drive with each person's address; the script never
shares it. This copy has no server address in it, so it comes from the invite
or is typed during setup. People install a new version over the old one and
stay logged in, as long as both are signed with the same key.

`local.properties` (gitignored) needs `sdk.dir`, which Android Studio writes
when you open `android/`. The release build is signed with the debug key for
now.

The build finds cargo in `~/.cargo/bin` (or `$CARGO_HOME/bin`) even when
Android Studio, started from the Dock, doesn't have your shell's PATH. If Rust
lives somewhere else, add `cargo.dir=/path/to/folder/with/cargo` to
`local.properties`.

## The voice LLM

The model is Qwen2.5-1.5B-Instruct in Q4_0, served by llama.cpp's
`llama-server` on a Raspberry Pi 5 (address in `ARB_LLM_URL`). It moved there
from the NXP EVK on Dec 30, 2026, because the EVK kept dropping off the network.
The EVK still has the same model and is the fallback.

| Model alone, same requests | Pi 5 | EVK |
| --- | --- | --- |
| Typical request | 1.4 s | 4.6 s |
| Reading the device list after a restart | 7.5 s | 49 s |

### On the Pi 5

It runs as the user service `voice-llm`, which starts at boot and restarts the
server if it exits. Two threads write the answer (more were no faster) and four
read the prompt. To set up a Pi, copy `scripts/llm-build.sh` to
`~/homevoice/scripts/` on it and run there:

```bash
cd ~/homevoice
scripts/llm-build.sh model        # download the model to ~/.cache/homevoice/
scripts/llm-build.sh host         # build into ~/homevoice/build/llm/bin/, about 10 minutes
```

It needs git, a C++ compiler and cmake (`pip install cmake` in a venv works
without sudo). Then copy `deploy/voice-llm.service` to `~/.config/systemd/user/`
on the Pi, put the real port in it there, and start it:

```bash
loginctl enable-linger            # run without anyone logged in
systemctl --user daemon-reload
systemctl --user enable --now voice-llm
systemctl --user status voice-llm # is it running
journalctl --user -u voice-llm    # its log
```

### On the EVK (fallback)

To go back to it, point `ARB_LLM_URL` in `/etc/arbitrator/env` at the EVK and
restart `arbitrator`. The EVK runs Android on Cortex-A53 cores without dotprod, so
its build targets plain armv8-a and the model stays Q4_0 (K-quants are about 4x
slower there). The server runs inside the HomeVoice LLM app (`homevoice/evk`),
which starts it at boot and restarts it if it exits.

```bash
scripts/llm-build.sh evk          # cross-build llama-server and llama-bench into homevoice/evk/bin/
scripts/llm-build.sh all          # build, fetch the model, install the app on the EVK and start it
homevoice/evk/llm-setup.sh status # is it answering
```

### On your own machine

To work on the voice path without either board, build and run the same model
locally (4 threads, 4096 context, port from `LLM_PORT`):

```bash
scripts/llm-build.sh serve-host   # builds into build/llm/bin/, downloads the model, serves 127.0.0.1:$LLM_PORT
scripts/llm-build.sh bench-host   # llama-bench with the same model
```

The llama.cpp version is pinned with `LLAMA_REF` (a release tag) so every
build is the same; bump it on purpose. The `evk` build needs the Android NDK
(Android Studio > SDK Manager > SDK Tools > NDK) and finds the newest one in
the Android SDK, or use `ANDROID_NDK_HOME`. The model is cached in
`~/.cache/homevoice/`. Binaries and models are never committed.
