# HomeVoice Pi BLE Room Scanners

Turns your existing **MeatHandler Pi** (in the Office) and **Raspberry Pi Zero W / Zero 2 W** boards into zero-config Bluetooth room scanners.

> New rooms should use an M5Stack NanoC6 instead of a Pi Zero; see [`../nanoc6-ble`](../nanoc6-ble). It sends the same reports, so the two can run side by side.

- **No UUIDs to configure on any Pi:** Every phone with the Arbitrator app broadcasts a shared HomeVoice beacon type with its own unique phone ID (only while on home Wi-Fi). Sharing the app with a family member works immediately without touching the Pis.
- **Room tracking runs in Home Arbitrator:** The scanners only report what they hear. Which room a phone is in, floors and stairs, and the per-person Home Assistant sensors (`sensor.homevoice_room_<person>`) are decided there; see the [main README](../../README.md).
- **SD-card friendly:** On Pi Zeros, `install.sh` keeps the system journal in RAM (`Storage=volatile`). Swap, `/var/log` and `/tmp` are left alone, since turning them off hung the desktop image on a 512 MB Zero. Raspberry Pi OS Lite is recommended for scanner-only Zeros.

## 1. Deploy MeatHandler and Arbitrator

The scanners post to MeatHandler's `/api/voice/presence`
(`meathandler-server/src/presence.rs` in [meatpi](https://github.com/enochc/meatpi)),
which passes each report on to Arbitrator. MeatHandler needs
`MH_ARBITRATOR_URL` and `MH_ARBITRATOR_TOKEN` set for that. Deploy with
`scripts/meathandler-deploy.sh` there and `scripts/arbitrator-deploy.sh` here.

## 2. Install on your MeatHandler Pi (Office)

```bash
scp -r homevoice/pi-ble enoch@MeatHandler.local:~/pi-ble
ssh -t enoch@MeatHandler.local 'cd ~/pi-ble && chmod +x install.sh && sudo ./install.sh --office'
```

## 3. Install on each Pi Zero

Works on a Pi Zero W (use the 32-bit Raspberry Pi OS Lite image) or a Pi Zero 2 W.
In Raspberry Pi Imager set a hostname (e.g. `pizero-family`), your username, SSH,
and the home Wi-Fi, so it can reach MeatHandler's plain HTTP port on the LAN
(`MEATHANDLER_URL` in your local `.env`). Recent images have no default `pi` user, so use the
username you set.

Run these and the step 2 commands on your Mac from the HomeArbitrator folder (or
`home-arbitrator/` inside meatpi), not inside an ssh session on the Zero).
Get the voice token from MeatHandler, copy the scanner over, and install
(with `MEATHANDLER_URL=http://<meathandler-host>:<port>` in the repo's `.env`):

```bash
set -a; . ./.env; set +a
TOKEN=$(ssh -t enoch@MeatHandler.local "sudo grep ^MH_VOICE_TOKEN= /etc/meathandler/env | cut -d= -f2" | tee /dev/tty | tail -1 | tr -d '\r"')
scp -r homevoice/pi-ble enoch@pizero-family.local:~/pi-ble
ssh -t enoch@pizero-family.local "cd ~/pi-ble && sudo ROOM='Family Room' MH_VOICE_TOKEN='$TOKEN' MEATHANDLER_URL='$MEATHANDLER_URL' bash ./install.sh"
```

Then check it:

```bash
ssh -t enoch@pizero-family.local 'sudo journalctl -u homevoice-ble -n 20 --no-pager'
```

You want `Presence report accepted: room='Family Room' ...` once your phone is nearby.
The room name is what Home Assistant and the voice assistant will use, so match the
room names you already use in Arbitrator.

If a Zero reads your phone noticeably weaker or stronger than the Office Pi at the
same distance, re-run the installer with `RSSI_OFFSET=<dB>` (e.g. `RSSI_OFFSET=5`
to add 5 dB). Re-running the installer is also how you update the scanner: it
always restarts the service.

To change the room a Pi reports without reinstalling, run this from the same folder:

```bash
homevoice/pi-ble/ble-set-room.sh enoch@pizero-family.local "Family Room"
```

## 4. Enable on each phone

1. Install the Arbitrator app on your phone (or a family member's phone).
2. Open **Settings**, optionally enter **Your name** (`Enoch`), and make sure **Room presence beacon** is switched **On** (granting *Nearby devices* when prompted). It broadcasts in low-power mode (about once a second) by default; **Faster room changes** switches to medium power (about 4 times a second).
3. Verify on any Pi with `/usr/local/bin/homevoice-ble-scanner.py --discover 8` or check MeatHandler:
   ```bash
   curl -H "Authorization: Bearer $MH_VOICE_TOKEN" "$MEATHANDLER_URL/api/voice/presence"
   ```
