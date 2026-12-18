#!/usr/bin/env bash
# Install the HomeVoice BLE room scanner on a Raspberry Pi (Pi Zero W/2W or
# the MeatHandler Pi in the Office). No phone UUIDs needed — every HomeVoice
# phone install is detected automatically.
#
# Usage on the MeatHandler Pi (Office):
#   sudo ./install.sh --office
#
# Usage on a Pi Zero (keeps the system journal in RAM to spare the SD card):
#   sudo ROOM="Family Room" MH_VOICE_TOKEN="..." ./install.sh
set -euo pipefail

SD_HARDEN=1
OFFICE=0
for arg in "$@"; do
  case "$arg" in
    --office) OFFICE=1; SD_HARDEN=0 ;;
    --no-sd-harden) SD_HARDEN=0 ;;
    -h|--help) sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "Unknown option: $arg" >&2; exit 2 ;;
  esac
done

[ "$(id -u)" -eq 0 ] || { echo "Run with sudo." >&2; exit 1; }

if [ "$OFFICE" = 1 ]; then
  : "${ROOM:=Office}"
  if [ -f /etc/meathandler/env ]; then
    if [ -z "${MH_VOICE_TOKEN:-}" ]; then
      MH_VOICE_TOKEN="$(grep -E '^MH_VOICE_TOKEN=' /etc/meathandler/env | head -1 | cut -d= -f2- | tr -d '"')"
    fi
    # MeatHandler's plain HTTP port on this Pi, from its own settings.
    if [ -z "${MEATHANDLER_URL:-}" ]; then
      HTTP_PORT="$(grep -E '^MH_HTTP_ADDR=' /etc/meathandler/env | head -1 | cut -d= -f2- | tr -d '"' | sed 's/.*://')"
      if [ -n "$HTTP_PORT" ]; then MEATHANDLER_URL="http://127.0.0.1:$HTTP_PORT"; fi
    fi
  fi
fi

: "${MEATHANDLER_URL:?Set MEATHANDLER_URL (e.g. MEATHANDLER_URL=http://<meathandler-host>:<port>)}"

: "${ROOM:?Set ROOM (e.g. ROOM=\"Family Room\")}"
: "${MH_VOICE_TOKEN:?Set MH_VOICE_TOKEN}"
: "${RSSI_OFFSET:=0}"
: "${POST_INTERVAL:=1.0}"

SRC_DIR="$(cd "$(dirname "$0")" && pwd)"

echo "== Installing Bluetooth + Python bleak"
apt-get update -qq
if ! apt-get install -y -qq bluez python3 python3-bleak; then
  apt-get install -y -qq bluez python3 python3-venv
  python3 -m venv /opt/homevoice-ble-venv
  /opt/homevoice-ble-venv/bin/pip install --quiet bleak
  PYTHON_BIN=/opt/homevoice-ble-venv/bin/python3
else
  PYTHON_BIN=/usr/bin/python3
fi

install -m 0755 "$SRC_DIR/ble_scanner.py" /usr/local/bin/homevoice-ble-scanner.py

cat >/etc/homevoice-ble.env <<EOF
ROOM=$ROOM
MEATHANDLER_URL=$MEATHANDLER_URL
MH_VOICE_TOKEN=$MH_VOICE_TOKEN
RSSI_OFFSET=$RSSI_OFFSET
POST_INTERVAL=$POST_INTERVAL
EOF
chmod 0600 /etc/homevoice-ble.env

cat >/etc/systemd/system/homevoice-ble.service <<EOF
[Unit]
Description=HomeVoice BLE room scanner ($ROOM)
After=network-online.target bluetooth.target
Wants=network-online.target bluetooth.target

[Service]
Type=simple
EnvironmentFile=/etc/homevoice-ble.env
ExecStart=$PYTHON_BIN /usr/local/bin/homevoice-ble-scanner.py
Restart=always
RestartSec=5
StandardOutput=journal
StandardError=journal

[Install]
WantedBy=multi-user.target
EOF

if [ "$SD_HARDEN" = 1 ]; then
  # Only the system journal goes to RAM. Swap stays on and /var/log, /tmp stay
  # on disk: turning those off hung the desktop image on a 512 MB Pi Zero.
  echo "== Keeping the system journal in RAM to reduce SD card writes"
  mkdir -p /etc/systemd/journald.conf.d
  cat >/etc/systemd/journald.conf.d/volatile.conf <<'EOF'
[Journal]
Storage=volatile
RuntimeMaxUse=16M
EOF
  systemctl restart systemd-journald || true
  rm -rf /var/log/journal
  # Wi-Fi power saving makes the Zero's shared Wi-Fi/Bluetooth chip stall
  # (brcmfmac "resumed on timeout"), which can take Bluetooth down with it.
  echo "== Turning off Wi-Fi power saving"
  if command -v nmcli >/dev/null; then
    nmcli -t -f NAME,TYPE connection show | awk -F: '$2=="802-11-wireless"{print $1}' | while read -r c; do
      nmcli connection modify "$c" 802-11-wireless.powersave 2 || true
    done
  fi
  command -v iw >/dev/null && iw dev wlan0 set power_save off 2>/dev/null || true
  # Undo the RAM /var/log and /tmp mounts an earlier version of this script added.
  sed -i -e '\#^tmpfs /var/log #d' -e '\#^tmpfs /tmp #d' /etc/fstab
fi

systemctl daemon-reload
rfkill unblock bluetooth || true
systemctl enable --now bluetooth || true
bluetoothctl power on || true
systemctl enable homevoice-ble.service
# restart (not just start) so a re-install always runs the new scanner code
systemctl restart homevoice-ble.service

echo
echo "Installed homevoice-ble for room '$ROOM' -> $MEATHANDLER_URL"
echo "Check status:  sudo journalctl -u homevoice-ble -n 20 --no-pager"
if [ "$SD_HARDEN" = 1 ]; then
  echo
  echo "Fewer SD card writes: the system journal is kept in RAM (lost on reboot)."
  echo "Swap, /var/log and /tmp are unchanged and the SD card stays writable."
fi
