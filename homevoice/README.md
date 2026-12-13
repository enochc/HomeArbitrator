# HomeVoice

Push-to-talk voice control for the house, using a local LLM.

```
phone (HomeVoice app) --text--> MeatHandler /api/voice --> llama-server on the EVK
                                       |
                                       +--> Home Assistant --> Control4
```

The phone turns speech into text with Android's own recognizer and sends it to
`https://meathandler.ddns.net:8443/api/voice`. MeatHandler
([`meathandler-server/src/voice.rs`](https://github.com/enochc/meatpi/blob/main/meathandler-server/src/voice.rs)
in the meatpi repo) handles plain "turn on/off <device>"
itself, sends everything else to the LLM on the NXP EVK, and calls Home
Assistant. The reply is spoken on the phone.

## Layout

| Path | What |
| --- | --- |
| `app/` | Android app (Kotlin, Compose). Settings: server URL, voice token (`MH_VOICE_TOKEN`), reply volume and voice. |
| `evk/` | "HomeVoice LLM", a second Android app that runs on the EVK (10.43.1.211). It keeps llama-server with Qwen2.5-1.5B-Instruct (Q4_0) running on port 8080: starts at boot, restarts it if it exits, shows status in a notification. |
| `evk/llm-setup.sh` | Builds and installs that app, puts the model in it, and starts it. Also `status`, `restart`, `stop`. |
| `home-assistant/arrive-leave.yaml` | Home Assistant automations for arriving and leaving home. |
| `tools/make-icon.py` | Regenerates the launcher icon and mic drawables from one set of shapes. |
| `tools/voice-test.sh` | End-to-end test from the Mac: lists the devices voice sees, drives a light through Home Assistant, then runs the voice path. Needs `HA_TOKEN`, and a meatpi checkout for the server (`SERVER_DIR`, default `~/meatpi/meathandler-server`). |

## Build and install

```bash
cd homevoice
./gradlew assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk   # pick the phone with -s if the EVK is also connected
```

## Home screen widget

Long-press the home screen, choose Widgets, and drag out Home Voice. Tapping it
opens a small card over the home screen that starts listening at once, shows
what it heard, speaks the reply and closes itself. Tap outside the card to
cancel, or tap the card to keep it open. At 1x1 the widget is just the mic; at
2x1 and wider it also shows the last reply.

## Replies

Replies are spoken on the media stream. If the phone's media volume is below
the "Reply volume" setting (default 80%), it's raised for the reply and put
back afterwards; music playing at the time is ducked. The voice can be any
text-to-speech voice installed for the phone's language; more can be added in
Android's text-to-speech settings. Settings has a button to try both.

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

## Rooms

"Turn on the light" means the light in the room you're in. Set rooms up in the
app under Settings > Rooms: add a room, then either

- **Map this room** (best): tap Start, walk slowly around the room (walls,
  corners, where you sit), tap Complete. The app records how strongly it hears
  each access point on your home Wi-Fi; each Velop node shows up as two or
  three, one per band. "Map again" replaces the readings or adds to them, and
  the room card shows the range heard from each access point.
- **Add this Wi-Fi node**: the node the phone is connected to. Rooms near the
  same node can't be told apart this way.
- **Set location here**: a GPS point, the fallback.

Android allows an app only 4 Wi-Fi scans every 2 minutes, so mapping takes a
reading about every 30 s. Turn off Developer options > Wi-Fi scan throttling
to get one every couple of seconds while mapping.

**Rooms on different floors.** The map compares the signal from every node at
once, and a floor between you and a node costs it roughly 10 to 20 dB, more
than crossing a room. So a room and the one right above it read differently.
A node on each floor makes this more reliable. Signal strength isn't turned
into distances: indoors that's off by meters and needs each node's exact
position. The mapping screen reports whether your nodes support Wi-Fi RTT
(802.11mc), which measures real distance and could be used later.

On each command the app tries the Wi-Fi map first (a scan takes about 2 s; one
from the last 10 s is reused, and with throttling a result up to a minute old
is accepted), then the connected node, then GPS (only if the fix is within 15
m accuracy and you're within 5 m of a room's point), and sends the room along.
A map match needs the reading to be close to the room's readings and clearly
closer than to any other room's; otherwise the next method decides. MeatHandler adds it to commands that don't name a room ("turn on the
light in the office"), and only if some device's name or entity id has that
room in it, so name rooms the way the devices are named. The room used is shown
under each reply.

The line under the title shows the last room found and how ("Office (Wi-Fi
node)", "Wi-Fi map, 2.2 dB", "GPS ±8 m", or why it couldn't tell). It only updates with a command or
when you tap its refresh button; nothing checks in the background. A check
reads the phone's own Wi-Fi connection and GPS and sends nothing over the
network.

Android only gives apps the Wi-Fi node and GPS with precise location
permission; the app asks when you open the Rooms screen.

## Arriving and leaving

These run in Home Assistant, triggered by the official Home Assistant phone
app's location tracking. The automations are in `home-assistant/arrive-leave.yaml`.

1. Install the Home Assistant app on the phone and sign in with
   `https://meathandler.ddns.net:8444`, which works at home and away.
2. When it asks, allow location "All the time" (it has to notice you crossing
   the zone edge with the phone in your pocket), and let it ignore battery
   optimization.
3. In Home Assistant, Settings > People: check your person is tracked by the
   phone. Settings > Areas, labels & zones > Zones: check the Home zone's
   position and radius (a bigger radius fires earlier when you drive up).
4. In HomeVoice, Settings > Home & Away > Install on each automation.

Arriving: porch lights on if it's dark, off again after 10 minutes. Leaving:
porch lights off. The garage door parts are ready but commented out until the
door is in Home Assistant; opening asks on the phone first, closing on the way
out is automatic.

### The Home & Away screen

Settings > Home & Away in HomeVoice walks through the steps above. Each link
opens the right page in the Home Assistant app (or in the browser if the app
isn't installed).

Under "What happens" each automation in `home-assistant/arrive-leave.yaml`
(packed into the APK) gets a row with its state in Home Assistant and:

- **Install** / **Update**: sends it to Home Assistant through MeatHandler
  (`/api/voice/automations`). Its fixed `id` (`homevoice_...`) means installing
  again replaces it instead of adding a copy.
- **On/off switch** and **Run now** (runs its actions right away).
- **Edit**: opens it in Home Assistant's automation editor. Edits there stick
  until you press Update, which puts HomeVoice's copy back; the row says when
  the two differ.
- **Remove** (asks first) and **Copy YAML** (for pasting by hand).

Changing the file and rebuilding HomeVoice changes what Install and Update
send. MeatHandler only touches automations whose id starts with `homevoice_`,
and Home Assistant only allows this for an admin user's token, so
`MH_HA_TOKEN` on MeatHandler has to be one made under an admin account.

By voice: "turn off the arriving home automation", "run the leaving home
automation". The word "automation" (or "routine") has to be in the sentence,
so "I'm home" never runs one by accident.

### "Almost home" and distance alerts

Home Assistant's Proximity integration (Settings > Devices & services > Add
integration > Proximity, or the link on the Home & Away screen) watches the
Home zone and your person, and adds sensors for distance from home and
direction of travel (towards, away_from, stationary). Use them as automation
triggers, for example "distance below 2 km and direction is towards" to turn
on the porch lights or send an "open the garage?" notification before you
reach the driveway.

## House facts, the clock, and the command log

MeatHandler keeps a house facts file on the Pi
(`/var/lib/meathandler/house-facts.md`, one fact per line). Say "remember
that trash day is Tuesday", "forget about trash day" or "what do you
remember", edit it in the app (Settings > House facts), or edit the file by
hand; changes are picked up within seconds. The facts go into the part of
the model's prompt that llama-server caches, so they cost nothing per
command, only one re-read after they change. Keep them short: 4000
characters at most.

Simple clock questions ("what time is it", "what's the date", "what year is
it") are answered from the Pi's clock without the model. Other questions about
time ("how many days until Christmas") get the current time added after the
cached part. Never in the cached part: it changes every minute. Set the Pi's
time zone with `sudo timedatectl set-timezone America/Denver`.

Every command and its result is appended to
`/var/lib/meathandler/voice-log.jsonl`, one JSON object per line, for
spotting mistakes and later fine-tuning. It rotates at 5 MB, keeping 3 old
files (at most about 20 MB); set `MH_VOICE_LOG_MAX_MB` and `MH_VOICE_LOG_KEEP`
in `/etc/meathandler/env`, or `MH_VOICE_LOG_MAX_MB=0` to turn it off.

## Server settings

In `/etc/meathandler/env` on the MeatHandler Pi:

```
MH_VOICE_TOKEN=...            # created by install.sh; paste into the app
MH_LLM_URL=http://10.43.1.211:8080
MH_HA_URL=http://10.43.1.77
MH_HA_TOKEN=...               # Home Assistant long-lived token
```

## Notes

- The EVK's A53 cores have no dotprod: use Q4_0 models, not Q4_K_M (about 4x faster).
- The model answers with one line (`light.office_color_lamp set_brightness 30` or `say: ...`), held to a grammar built from Home Assistant's devices.
- Questions only ever get spoken answers. If a sentence names a room ("garage", "kitchen", ...) the device has to be in that room, and thermostat, lock and cover commands need a matching word in the sentence, or nothing happens.
- MeatHandler reads the device list from Home Assistant once at startup. When a command doesn't match a known device, the reply has a "Refresh devices and try again" button: it calls `POST /api/voice/refresh`, which reloads the list, and then re-sends the command.
- MeatHandler keeps the LLM warm: whenever llama-server comes up (MeatHandler start, EVK reboot or crash) or a refresh changes the device list, it sends a throwaway request so the model reads the device list before you speak. Without that, the first command after a restart takes about 45 s; with it, about 4 s.
- Device names come from the Control4 project. Rename them in Composer to make voice faster and more accurate.
