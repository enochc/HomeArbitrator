# HomeVoice

Push-to-talk voice control for the house, using a local LLM.

```
phone (HomeVoice app) --text--> MeatHandler /api/voice --> llama-server on the EVK
                                       |
                                       +--> Home Assistant --> Control4
```

The phone turns speech into text with Android's own recognizer and sends it to
`https://meathandler.ddns.net:8443/api/voice`. MeatHandler
(`../meathandler-server/src/voice.rs`) handles plain "turn on/off <device>"
itself, sends everything else to the LLM on the NXP EVK, and calls Home
Assistant. The reply is spoken on the phone.

## Layout

| Path | What |
| --- | --- |
| `app/` | Android app (Kotlin, Compose). Settings: server URL, voice token (`MH_VOICE_TOKEN`), reply volume and voice. |
| `evk/` | "HomeVoice LLM", a second Android app that runs on the EVK (10.43.1.211). It keeps llama-server with Qwen2.5-1.5B-Instruct (Q4_0) running on port 8080: starts at boot, restarts it if it exits, shows status in a notification. |
| `evk/llm-setup.sh` | Builds and installs that app, puts the model in it, and starts it. Also `status`, `restart`, `stop`. |
| `tools/make-icon.py` | Regenerates the launcher icon and mic drawables from one set of shapes. |
| `tools/voice-test.sh` | End-to-end test from the Mac: lists the devices voice sees, drives a light through Home Assistant, then runs the voice path. Needs `HA_TOKEN`. |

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
