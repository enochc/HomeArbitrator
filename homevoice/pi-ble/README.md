# HomeVoice Pi BLE Room Scanners

Turns your existing **MeatHandler Pi** (in the Office) and **Raspberry Pi Zero W / Zero 2 W** boards into low-maintenance Bluetooth room scanners that feed **Home Assistant** (`sensor.homevoice_room`) through MeatHandler — with **zero SD-card log writes** on the Pi Zeros.

## 1. Enable BLE Transmitter on your phone

1. Open the official **Home Assistant** Android app.
2. Go to **Settings → Companion App → Manage Sensors → BLE Transmitter**.
3. Turn it **On** (Balanced / Low power uses almost no battery).
4. Copy the **UUID** shown there (format `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`).

*(You can also run `python3 ble_scanner.py --discover 10` on any Pi to verify the UUID it hears from your phone.)*

## 2. Deploy updated MeatHandler

From the repo root on your Mac:

```bash
scripts/meathandler-deploy.sh
```

This adds `POST /api/voice/presence` and `GET /api/voice/presence`. Whenever the strongest room changes (with a 4 dB hysteresis margin and 2 s hold so doorways don't flicker), MeatHandler updates **`sensor.homevoice_room`** in Home Assistant.

## 3. Install the Office scanner on your MeatHandler Pi

```bash
scp -r homevoice/pi-ble enoch@MeatHandler.local:~/pi-ble
ssh -t enoch@MeatHandler.local 'cd ~/pi-ble && chmod +x install.sh && sudo BEACON_UUID="YOUR-UUID-HERE" ./install.sh --office'
```

`--office` sets `ROOM=Office`, posts locally to `http://127.0.0.1:8080`, reads `MH_VOICE_TOKEN` from `/etc/meathandler/env`, and leaves MeatHandler's own logging/database untouched.

## 4. Install on each Pi Zero (SD-card safe)

```bash
scp -r homevoice/pi-ble pi@pizero-family.local:~/pi-ble
ssh -t pi@pizero-family.local 'cd ~/pi-ble && chmod +x install.sh && sudo ROOM="Family Room" BEACON_UUID="YOUR-UUID-HERE" MH_VOICE_TOKEN="YOUR-TOKEN" ./install.sh'
```

On Pi Zeros, `install.sh` automatically protects the SD card by:
- Switching `systemd-journald` to **RAM-only** (`Storage=volatile`, max 16 MB) and removing `/var/log/journal`
- Disabling `rsyslog` and swap (`dphys-swapfile`)
- Mounting `/var/log` and `/tmp` in RAM (`tmpfs`)

After verifying it works and rebooting once, you can lock the entire root filesystem read-only with:

```bash
sudo raspi-config nonint enable_overlayfs && sudo reboot
```

## 5. Verify & automate in Home Assistant

Check live scanner RSSIs from MeatHandler:

```bash
curl -H "Authorization: Bearer $MH_VOICE_TOKEN" http://10.43.1.57:8080/api/voice/presence
```

Example Home Assistant automation (Settings → Automations → Create Automation → Edit in YAML):

```yaml
alias: Office lights on when entering Office
trigger:
  - platform: state
    entity_id: sensor.homevoice_room
    to: Office
action:
  - service: light.turn_on
    target:
      entity_id: light.office_lights
```

To trigger Alexa music on room entry (with *Alexa Media Player* installed in Home Assistant), add a `media_player.play_media` action targeting your room's Echo device.
