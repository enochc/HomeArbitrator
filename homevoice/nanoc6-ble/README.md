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
  so any phone with HomeVoice and **Room presence beacon** on is picked up with no setup.
- At most one report per phone per second, smoothed 50/50 between reports like the Pi.
- Remembers at most 16 phones; the one heard longest ago makes room. Memory never grows.
- Keeps its room in flash. Change it over Wi-Fi with `nanoc6-set-room.sh`; no cable or reflash.
- The blue LED blinks on each report it sends.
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
the room name you already use in HomeVoice. The change is saved on the board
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
| `last_fail_status` | HTTP status of the last failure; `0` means MeatHandler never answered (wrong address, or https). |

To watch a board's log over USB without building or flashing, run
`./nanoc6-logs.sh` (it is `espflash monitor --chip esp32c6`; add
`-p <port>` when several boards are plugged in). Opening the port restarts
the board, so the log starts from boot.

So `curl http://<board-ip>/` answers "is it working": `phone_heard_s` small and
`sent` climbing means yes. The People view in the Home Arbitrator app shows the
same from MeatHandler's side.

If one unit reads your phone noticeably weaker or stronger than its neighbours
at the same distance, flash it again with an offset, e.g. `RSSI_OFFSET=5 ./flash.sh`
adds 5 dB. Its room survives the reflash. The ESP32-C6 antenna is not the Pi's,
so expect to set this once per room when mixing Pis and NanoC6s.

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
- `SCAN_INTERVAL_MS` / `SCAN_WINDOW_MS` in `src/main.rs` (100 / 80 ms) set how
  much radio time BLE gets. Wi-Fi shares the same radio and runs in modem power
  save, which the chip requires when both are on.
- Board pins used: blue LED on GPIO7. The RGB LED (GPIO20), button (GPIO9) and
  IR LED (GPIO3) are unused for now.
