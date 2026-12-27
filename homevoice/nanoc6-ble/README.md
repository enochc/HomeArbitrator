# HomeVoice NanoC6 BLE Room Scanners

Rust firmware that turns an [M5Stack NanoC6](https://docs.m5stack.com/en/core/M5NanoC6)
(ESP32-C6) into a room scanner. It replaces a Pi Zero running
[`../pi-ble`](../pi-ble): it hears the same HomeVoice phone beacons and sends
the same report to MeatHandler (`POST /api/voice/presence`, body
`{"room", "beacon", "rssi", "offset"}`), so nothing changes on the server, in
Home Assistant or on the phones. Pis and NanoC6s can run side by side while you
swap rooms over.

Why it is nicer than a Zero: no SD card to wear out, no BlueZ stalls, quick to
boot, and it runs from any USB port.

## What it does

- Passive BLE scan for the HomeVoice iBeacon (UUID `484f4d45-564f-4943-4500-000000000001`),
  so any phone with the Arbitrator app and **Room presence beacon** on is picked up with no setup.
- At most one report per phone per second, smoothed 50/50 between reports like the Pi.
- Remembers at most 16 phones; the one heard longest ago makes room. Memory never grows.
- Keeps its room, MeatHandler address, token, RSSI offset and Wi-Fi in flash. Change any of
  them over Wi-Fi with `nanoc6-config.sh`; no cable or reflash. `nanoc6.env` only sets the defaults.
- The blue LED blinks on each report it sends. Turn it off per scanner in the Arbitrator app
  (the room's pencil menu), for example in a bedroom. The choice comes back in the server's
  answer to each report. `led=off` below sets the board's own default, used when nothing was
  chosen in the app. After a restart the LED stays dark until the server has answered once.
- Reboots itself if the radio hears nothing at all for 5 minutes, or if the BLE stack stops.
- Logs a one-line summary each minute on the USB serial port, including its room and IP.

## Local settings

Real addresses, ports, the Wi-Fi password and the token live only in
`nanoc6.env`, which is gitignored. Nothing in the repository holds them.

```bash
cd homevoice/nanoc6-ble
cp nanoc6.env.example nanoc6.env    # then fill it in
```

Leave `MH_VOICE_TOKEN` empty and set `MH_SSH` to have the scripts read the
token from MeatHandler over ssh.

## One-time setup on your Mac

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # if you have no Rust yet
cargo install espflash --locked
```

The first build downloads the RISC-V target and `rust-src` (pinned in
`rust-toolchain.toml`, stable Rust, no ESP-IDF or Espressif toolchain needed).

## Flash a unit

Every unit gets the same firmware. Plug a NanoC6 into USB-C and run:

```bash
./flash.sh
```

`./flash.sh --help` lists the options and the `nanoc6.env` settings.

It builds, flashes and then shows the serial log. You want:

```
nanoc6-ble starting with no room set; reports wait until one is set
Wi-Fi connected to "<your SSID>"
Got IP <address> as nanoc6-1a2b
BLE scan running
No room set. Run: ./nanoc6-set-room.sh <address> "Room Name"
```

Note the `nanoc6-xxxx` name or the address, then press `Ctrl+C` to leave the
monitor. If espflash cannot find the board, hold the button on the NanoC6 while
plugging it in to force download mode.

## Set or change a unit's room

From anywhere on the home network:

```bash
./nanoc6-set-room.sh nanoc6-1a2b "Family Room"
./nanoc6-set-room.sh nanoc6-1a2b                 # show the current room
```

Use the unit's IP if your router does not resolve the `nanoc6-xxxx` name. Use
the room name you already use in Arbitrator. The change is saved on the board
and applies from the next report. Within a few seconds of a phone being nearby
the serial log shows `Presence report accepted: room="Family Room" ...`.

Under the hood this is `PUT /room` on the board's own small web server, with
the room as the body and `Authorization: Bearer <MH_VOICE_TOKEN>`; `GET /`
returns `{"room", "mac", "version"}` with no token, plus how the board is doing:

| Field | Means |
|---|---|
| `adv_heard_s` | Seconds since it heard any Bluetooth at all. `null` or large: the radio is not scanning. |
| `phone_heard_s` | Seconds since it heard a HomeVoice phone. `null`: it has never heard one (beacon off, or out of range). |
| `sent`, `failed` | Reports MeatHandler accepted, and ones that failed, since boot. |
| `last_ok_s`, `last_fail_s` | Seconds since the last of each, `null` for never. |
| `last_post_ms` | How long the last report took. Each report gives up after 2.5 s without a word from MeatHandler, or 3.5 s in all, so a slow or lost one can't hold up the rest. |
| `last_fail_status` | HTTP status of the last failure; `0` means MeatHandler never answered (wrong address, or https). |

To watch a board's log without building or flashing:

- Over Wi-Fi: `./nanoc6-logs.sh --wifi <address>`. The board keeps its last
  4 KB of log in memory and serves it at `GET /log`; the script shows that and
  then new lines every 2 s. The board keeps running.
- Over USB: `./nanoc6-logs.sh` (add `-p <port>` when several boards are plugged
  in). It restarts the board, so the log starts from boot. It runs `espflash
  monitor --non-interactive`; without that option espflash 4 leaves the board
  stopped in its bootloader until you press `Ctrl+R` or replug it.

To see the settings of a board on USB, even one that can't join Wi-Fi, run
`./flash.sh --info`. It shows the firmware version and whether that is what this
folder would flash now, what is saved on the board, and the room,
MeatHandler address and Wi-Fi it uses when it starts. It never shows the token
or Wi-Fi password, only whether they are saved. It restarts the board twice.

A healthy board logs a `last minute ...` line every 60 s. Without an IP address
it logs `No IP address for ...` every 30 s instead (saying whether Wi-Fi joined),
gives each Wi-Fi connect 20 s, and restarts itself after two minutes with no
address, so it is never silent.

It also recovers when it has an address but MeatHandler answers none of its
reports: after 2 minutes of that it joins Wi-Fi again, and if that doesn't help
it restarts 3 minutes later. It joins again at most once an hour and restarts
at most once every 6 hours, so a lasting fault doesn't keep it reconnecting.
Reports only go out while a phone is near, so this happens only then.

So `curl http://<board-ip>/` answers "is it working": `phone_heard_s` small and
`sent` climbing means yes. The People view in the Home Arbitrator app shows the
same from MeatHandler's side.

If one unit reads your phone noticeably weaker or stronger than its neighbours
at the same distance, give it an offset: `./nanoc6-config.sh <address> rssi_offset=5`
adds 5 dB. The ESP32-C6 antenna is not the Pi's,
so expect to set this once per room when mixing Pis and NanoC6s.

## Change other settings without reflashing

Everything `flash.sh` builds in from `nanoc6.env` is only a default. Change any
of it on a running board:

```bash
./nanoc6-config.sh nanoc6-1a2b                                   # show settings and health
./nanoc6-config.sh nanoc6-1a2b meathandler_url=http://<meathandler-host>:<port>
./nanoc6-config.sh nanoc6-1a2b rssi_offset=4
./nanoc6-config.sh nanoc6-1a2b led=off                           # no blinking; led=on brings it back
./nanoc6-config.sh nanoc6-1a2b wifi_ssid="<ssid>" wifi_password="<password>"
./nanoc6-config.sh nanoc6-1a2b meathandler_url=                  # back to the built-in value
```

| Key | Takes effect |
|---|---|
| `room` | next report |
| `meathandler_url` | next report (plain `http://host:port`, no path) |
| `token` | next report, and from then on it is the token the board accepts for changes |
| `rssi_offset` | next report (dB, -40 to 40) |
| `led` | next report (`on` or `off`), unless the app's setting says otherwise |
| `wifi_ssid`, `wifi_password` | the board restarts. If it can't join after about a minute it goes back to the built-in network until its next restart, so a typo can't strand it |

Changes are all or nothing: one bad value refuses the whole request. `GET /`
lists which settings were changed this way under `saved`; it never shows the
token or Wi-Fi password. Saved settings survive a reflash. Under the hood this is
`PUT /settings` with `key=value` lines and `Authorization: Bearer <token>`.

## Retire the Pi Zero

Once the NanoC6 for a room shows `Presence report accepted`, stop the Zero so
two scanners don't report the same room:

```bash
ssh -t <user>@<pi-zero-host> 'sudo systemctl disable --now homevoice-ble'
```

## Tests

The beacon parser, smoothing table, room record and HTTP parsing are plain
Rust and run on your Mac:

```bash
cd beacon-tests && cargo test --target "$(rustc -vV | sed -n 's/^host: //p')"
```

## Notes

- The room is stored at the start of the `nvs` partition of the default
  partition table. This firmware does not use ESP-IDF's NVS format.
- Anyone on the home network can read a unit's room; changing it needs the
  MeatHandler voice token.
- `SCAN_INTERVAL_MS` / `SCAN_WINDOW_MS` in `src/main.rs` (160 / 40 ms) set how
  much radio time BLE gets (25%). Scanning pauses while Wi-Fi reconnects, and a
  hardware watchdog restarts the board if it hangs or panics. Wi-Fi shares the
  same radio and runs in modem power save, which the chip requires when both are
  on.
- Board pins used: blue LED on GPIO7. The RGB LED (GPIO20), button (GPIO9) and
  IR LED (GPIO3) are unused for now.
