# HomeArbitrator

Home Arbitrator is a Rust service (axum, SQLite) that owns the home's
database. It syncs from Home Assistant through connectors, feeds the voice
LLM, and backs a Slint app for Android and desktop.

## Layout

| Path | What |
| --- | --- |
| `crates/arbitrator-core` | Domain types, SQLite schema, migrations and queries. No network code. |
| `crates/arbitrator-api` | Request and response types shared by the server and its clients. |
| `crates/arbitrator-connectors` | The `Connector` trait and the Home Assistant connector. |
| `crates/arbitrator-server` | The `arbitrator` binary: HTTP API and connector runtime. |
| `deploy/` | systemd unit and an example environment file for the Pi. |
| `homevoice/` | HomeVoice, the current push-to-talk Android app and the EVK LLM app (Kotlin, Gradle). Moved here from the meatpi repo with its history. See [homevoice/README.md](homevoice/README.md). |

The server side of voice (`voice.rs`, `house.rs`, `weather.rs`,
`automations.rs`, and `presence.rs` for the BLE room scanners) still runs inside MeatHandler in the
[meatpi](https://github.com/enochc/meatpi) repo and moves here as the
Arbitrator service is built. Car and WiCAN code stays in meatpi.

## Running it

```bash
cargo test
export ARB_HA_TOKEN=...            # a Home Assistant long-lived access token
cargo run -p arbitrator-server -- client add laptop   # prints a token once
cargo run -p arbitrator-server                         # serves 127.0.0.1:8095
curl -H "Authorization: Bearer <token>" http://127.0.0.1:8095/v1/home
curl -X POST -H "Authorization: Bearer <token>" http://127.0.0.1:8095/v1/refresh
```

All settings come from `ARB_*` environment variables; see
[deploy/env.example](deploy/env.example). The Home Assistant token is only
ever read from the environment.

### API so far (M1)

| Route | Auth | Purpose |
| --- | --- | --- |
| `GET /v1/health` | none | Liveness for MeatHandler or systemd checks |
| `GET /v1/home` | bearer | Rooms, devices and current state, with an `ETag`. Send `If-None-Match` to get `304` when nothing changed. |
| `POST /v1/refresh` | bearer | Re-run discovery on every source and report what changed per source |

Errors are JSON `{"code": "..."}` with stable codes (`unauthorized`,
`refresh_busy`, `source_unreachable`, `auth_failed`, ...) that clients
translate. The server sends no prose meant for people.

Clients are managed from the command line on the Pi:
`arbitrator client add <name>`, `arbitrator client list`,
`arbitrator client revoke <name>`. Only a SHA-256 of each token is stored.

### How sync works

Live state is refreshed on demand: once at start and on `POST /v1/refresh`.
Nothing polls. The Home Assistant connector opens one websocket per refresh,
reads `get_states` plus the area, floor, device and entity registries, and
closes it. Home Assistant areas become rooms, Home Assistant devices group
entities into one Arbitrator device, and config and diagnostic entities are
skipped. Push (`subscribe_events` for `state_changed`) can be added later
through `Connector::subscribe` without changing the API.

Each refresh is one SQLite transaction. State rows are rewritten only when a
value or a kept attribute changes, and only those changes go to `events`,
which are trimmed to 30 days. Names and rooms a person sets later
(`name_set_by_user`, `room_set_by_user`) are never overwritten by sync.

### Building for the Pi

The Pi 3 is 32-bit armv7. With [cross](https://github.com/cross-rs/cross)
and Docker, as MeatHandler does:

```bash
cross build --release --target armv7-unknown-linux-gnueabihf -p arbitrator-server
# target/armv7-unknown-linux-gnueabihf/release/arbitrator, about 3 MB
```

SQLite is bundled, so the binary needs nothing beyond glibc. Install it as
`/usr/local/bin/arbitrator` with [deploy/arbitrator.service](deploy/arbitrator.service),
an `arbitrator` system user, `/var/lib/arbitrator` for the database and
`/etc/arbitrator/env` for settings. It uses about 6 MB resident on x86_64
when idle.
