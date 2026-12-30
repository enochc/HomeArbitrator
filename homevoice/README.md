# HomeVoice

The parts of the first voice setup that are still around: the BLE room
scanners, and the LLM app on the EVK. The voice model now runs on a Raspberry
Pi 5, and the EVK is its fallback (see [The voice LLM](../README.md#the-voice-llm)). The HomeVoice phone app that used to live here
in `app/` is gone; the Arbitrator app ([`../android`](../android) and
`../crates/arbitrator-app`) replaced it. Voice itself runs in Arbitrator; see
the [main README](../README.md).

"HomeVoice" lives on as the name of the phones' beacon and of the
`sensor.homevoice_room_*` sensors, which the scanners and Home Assistant use.

## Layout

| Path | What |
| --- | --- |
| `evk/` | "HomeVoice LLM", an Android app that runs on the EVK. It keeps llama-server with Qwen2.5-1.5B-Instruct (Q4_0) running on the port set by `homevoice.llmPort`: starts at boot, restarts it if it exits, shows status in a notification. |
| `evk/llm-setup.sh` | Builds and installs that app, puts the model in it, and starts it. Also `status`, `restart`, `stop`. |
| `nanoc6-ble/` | BLE room scanner firmware for the M5Stack NanoC6. See its [README](nanoc6-ble/README.md). |
| `pi-ble/` | The same scanner for a Raspberry Pi. See its [README](pi-ble/README.md). |
| `home-assistant/arrive-leave.yaml` | The old `homevoice_*` automations, kept for reference. Arbitrator's rules replaced them. |
| `tools/make-icon.py` | Regenerates the EVK app's launcher icon and the mic drawable from one set of shapes. |

The Gradle files here build `evk/` only.

## The EVK app

`evk/llm-setup.sh` sets up a fresh board in one go: it builds `evk/bin/llama-server`
with the NDK if it's missing, builds and installs the app (llama-server is
packed inside it, since Android only lets apps run executables shipped in
their native library folder), copies the model into the app's storage with
`su`, and starts it. From then on it starts by itself at boot (about a minute
after power on) and comes back about 10 s after a crash.

```bash
evk/llm-setup.sh status     # health, the app's status line, last lines of server.log
evk/llm-setup.sh restart
```

`evk/llm-setup.sh` passes the port from the repo's `.env` (`LLM_PORT`). To build
from Android Studio or Gradle directly, set `homevoice.llmPort=<port>` in
`homevoice/local.properties` (gitignored).

- The EVK's A53 cores have no dotprod: use Q4_0 models, not Q4_K_M (about 4x faster).

## Arriving and leaving

The automations in `home-assistant/arrive-leave.yaml` run in Home Assistant,
triggered by the official Home Assistant phone app's location tracking. The
Arbitrator app lists them as "Legacy" and can switch them off or remove them.

1. Install the Home Assistant app on the phone and sign in with
   MeatHandler's Home Assistant address (its `MH_HA_ADDR` port), which works at
   home and away.
2. When it asks, allow location "All the time" (it has to notice you crossing
   the zone edge with the phone in your pocket), and let it ignore battery
   optimization.
3. In Home Assistant, Settings > People: check your person is tracked by the
   phone. Settings > Areas, labels & zones > Zones: check the Home zone's
   position and radius (a bigger radius fires earlier when you drive up).

## "Almost home" and distance alerts

Home Assistant's Proximity integration (Settings > Devices & services > Add
integration > Proximity) watches the Home zone and your person, and adds sensors for distance from home and
direction of travel (towards, away_from, stationary). Use them as automation
triggers, for example "distance below 2 km and direction is towards" to turn
on the porch lights or send an "open the garage?" notification before you
reach the driveway.
