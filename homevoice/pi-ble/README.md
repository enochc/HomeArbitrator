# HomeVoice Pi BLE Room Scanners

Turns your existing **MeatHandler Pi** (in the Office) and **Raspberry Pi Zero W / Zero 2 W** boards into zero-config Bluetooth room scanners.

- **No UUIDs to configure on any Pi:** Every HomeVoice Android install automatically broadcasts a shared HomeVoice beacon type with its own unique phone ID (only while connected to Wi-Fi). Sharing the app with a family member works immediately without touching the Pis.
- **Multi-person tracking in Home Assistant:** Setting **Your name** in HomeVoice Settings (e.g. `Enoch`, `Sarah`) creates per-person sensors (`sensor.homevoice_room_enoch`, `sensor.homevoice_room_sarah`) alongside `sensor.homevoice_room`.
- **Stays in the last room:** A person stays in the last room they entered (all night on a nightstand, through Doze, even across a MeatHandler restart) until another room's scanner hears them or they leave home. Leaving home comes from their Home Assistant `person.*` entity (matched by the name set in HomeVoice, e.g. `Enoch` → `person.enoch`), or from the phone being off home Wi-Fi for 90 s.
- **SD-card safe:** On Pi Zeros, `install.sh` keeps logs in RAM (`Storage=volatile`, `tmpfs` `/var/log` & `/tmp`, swap off).

## 1. Deploy MeatHandler

```bash
scripts/meathandler-deploy.sh
```

## 2. Install on your MeatHandler Pi (Office)

```bash
scp -r homevoice/pi-ble enoch@MeatHandler.local:~/pi-ble
ssh -t enoch@MeatHandler.local 'cd ~/pi-ble && chmod +x install.sh && sudo ./install.sh --office'
```

## 3. Install on each Pi Zero

```bash
scp -r homevoice/pi-ble pi@pizero-family.local:~/pi-ble
ssh -t pi@pizero-family.local 'cd ~/pi-ble && chmod +x install.sh && sudo ROOM="Family Room" MH_VOICE_TOKEN="YOUR-TOKEN" ./install.sh'
```

After confirming a Pi Zero works and rebooting once, you can lock its entire root filesystem read-only with:

```bash
sudo raspi-config nonint enable_overlayfs && sudo reboot
```

## 4. Enable on each phone

1. Install HomeVoice on your phone (or a family member's phone).
2. Open **Settings**, optionally enter **Your name** (`Enoch`), and make sure **Room presence beacon** is switched **On** (granting *Nearby devices* when prompted).
3. Verify on any Pi with `/usr/local/bin/homevoice-ble-scanner.py --discover 8` or check MeatHandler:
   ```bash
   curl -H "Authorization: Bearer $MH_VOICE_TOKEN" http://10.43.1.57:8080/api/voice/presence
   ```
