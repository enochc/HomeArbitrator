# HomeVoice Pi BLE Room Scanners

Turns your existing **MeatHandler Pi** (in the Office) and **Raspberry Pi Zero W / Zero 2 W** boards into zero-config Bluetooth room scanners.

> New rooms should use an M5Stack NanoC6 instead of a Pi Zero; see [`../nanoc6-ble`](../nanoc6-ble). It sends the same reports, so the two can run side by side.

- **No UUIDs to configure on any Pi:** Every HomeVoice Android install automatically broadcasts a shared HomeVoice beacon type with its own unique phone ID (only while connected to Wi-Fi). Sharing the app with a family member works immediately without touching the Pis.
- **Multi-person tracking in Home Assistant:** Setting **Your name** in HomeVoice Settings (e.g. `Enoch`, `Sarah`) creates per-person sensors (`sensor.homevoice_room_enoch`, `sensor.homevoice_room_sarah`) alongside `sensor.homevoice_room`.
- **Stays in the last room:** A person stays in the last room they entered (all night on a nightstand, through Doze, even across a MeatHandler restart) until another room's scanner hears them or they leave home. Leaving home comes from their Home Assistant `person.*` entity (matched by the name set in HomeVoice, e.g. `Enoch` → `person.enoch`), or from the phone being off home Wi-Fi for 90 s.
- **Room only changes while you walk:** The HomeVoice app watches the phone's step detector and significant motion sensor (both run in the low-power sensor hub) and tells MeatHandler when the phone starts moving and when it has been still for 20 s (`POST /api/voice/presence/motion`). While the phone is still, its room never changes, so sitting halfway between two scanners no longer flips the room back and forth. While it is moving, rooms switch as quickly as before. Needs the Physical activity permission (HomeVoice Settings, under Room presence beacon); without it the room follows signal strength alone, as before.
- **Stairs count:** On phones with a barometer the app also reports how far it has climbed since you started walking (the way fitness apps count floors). MeatHandler looks up each room's floor in Home Arbitrator (set it with **Edit room** in the desktop app, which also orders the floors), falling back to the Home Assistant areas. `MH_ROOM_FLOORS=Loft=2,Family Room=1,Office=0` overrides both; a number is the floor's level. Walking without taking the stairs, you only move between rooms on your floor; after the stairs, only to a room on another floor (above you after climbing, below after going down, when the levels are known), with no signal margin needed. Rooms with no floor aren't restricted.
- **SD-card friendly:** On Pi Zeros, `install.sh` keeps the system journal in RAM (`Storage=volatile`). Swap, `/var/log` and `/tmp` are left alone, since turning them off hung the desktop image on a 512 MB Zero. Raspberry Pi OS Lite is recommended for scanner-only Zeros.

## 1. Deploy MeatHandler

From the [meatpi](https://github.com/enochc/meatpi) folder, since the presence
endpoint (`meathandler-server/src/presence.rs`) lives there:

```bash
scripts/meathandler-deploy.sh
```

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
room names you already use in HomeVoice.

If a Zero reads your phone noticeably weaker or stronger than the Office Pi at the
same distance, re-run the installer with `RSSI_OFFSET=<dB>` (e.g. `RSSI_OFFSET=5`
to add 5 dB). Re-running the installer is also how you update the scanner: it
always restarts the service.

To change the room a Pi reports without reinstalling, run this from the same folder:

```bash
homevoice/pi-ble/ble-set-room.sh enoch@pizero-family.local "Family Room"
```

## 4. Enable on each phone

1. Install HomeVoice on your phone (or a family member's phone).
2. Open **Settings**, optionally enter **Your name** (`Enoch`), and make sure **Room presence beacon** is switched **On** (granting *Nearby devices* when prompted). It broadcasts in low-power mode (about once a second) by default; **Faster room changes** switches to medium power (about 4 times a second).
3. Verify on any Pi with `/usr/local/bin/homevoice-ble-scanner.py --discover 8` or check MeatHandler:
   ```bash
   curl -H "Authorization: Bearer $MH_VOICE_TOKEN" "$MEATHANDLER_URL/api/voice/presence"
   ```
