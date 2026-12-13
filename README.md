# HomeArbitrator

Home Arbitrator is a Rust service (axum, SQLite) that owns the home's
database. It syncs from Home Assistant through connectors, feeds the voice
LLM, and backs a Slint app for Android and desktop.

## Layout

| Path | What |
| --- | --- |
| `homevoice/` | HomeVoice, the current push-to-talk Android app and the EVK LLM app (Kotlin, Gradle). Moved here from the meatpi repo with its history. See [homevoice/README.md](homevoice/README.md). |

The server side of voice (`voice.rs`, `house.rs`, `weather.rs`,
`automations.rs`, and `presence.rs` for the BLE room scanners) still runs inside MeatHandler in the
[meatpi](https://github.com/enochc/meatpi) repo and moves here as the
Arbitrator service is built. Car and WiCAN code stays in meatpi.
