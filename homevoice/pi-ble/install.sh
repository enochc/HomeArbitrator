#!/usr/bin/env bash
# Install the HomeVoice BLE room scanner on a Raspberry Pi (Pi Zero W/2W or
# the MeatHandler Pi in the Office).
#
# Usage on a Pi Zero (enables RAM-only logging to protect the SD card):
#   sudo ROOM="Family Room" BEACON_UUID="xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx" \
#        MH_VOICE_TOKEN="..." ./install.sh
#
# Usage on the MeatHandler Pi (Office, leaves MeatHandler's own logging intact
# and reads MH_VOICE_TOKEN from /etc/meathandler/env automatically):
#   sudo BEACON_UUID="xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx" ./install.sh --office
set -euo pipefail

SD_HARDEN=1
OFFICE=0
for arg in "$@"; do
  case "$arg" in
    --office) OFFICE=1; SD_HARDEN=0 ;;
    --no-sd-harden) SD_HARDEN=0 ;;
    -h|--help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "Unknown option: $arg" >&2; exit 2 ;;
  esac
done

[ "$(id -u)" -eq 0 ] || { echo "Run with sudo." >&2; exit 1; }

if [ "$OFFICE" = 1 ]; then
  : "${ROOM:=Office}"
  : "${MEATHANDLER_URL:=http://127.0.0.1:8080}"
  if [ -z "${MH_VOICE_TOKEN:-}" ] && [ -f /etc/meathandler/env ]; then
    MH_VOICE_TOKEN="$(grep -E '^MH_VOICE_TOKEN=' /etc/meathandler/env | head -1 | cut -d= -f2- | tr -d '"')"
  fi
else
  : "${MEATHANDLER_URL:=http://10.43.1.57:8080}"
fi

: "${ROOM:?Set ROOM (e.g. ROOM=\"Family Room\")}"
: "${MH_VOICE_TOKEN:?Set MH_VOICE_TOKEN}"
if [ -z "${BEACON_UUID:-}" ] && [ -z "${BEACON_MAC:-}" ]; then
  echo "Set BEACON_UUID (from Home Assistant app -> BLE Transmitter) or BEACON_MAC." >&2
  exit 1
fi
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
BEACON_UUID=${BEACON_UUID:-}
BEACON_MAC=${BEACON_MAC:-}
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
# Minimal logging; on Pi Zeros journald is volatile (RAM only).
StandardOutput=journal
StandardError=journal

[Install]
WantedBy=multi-user.target
EOF

if [ "$SD_HARDEN" = 1 ]; then
  echo "== Configuring RAM-only logging and disabling swap to preserve SD card"
  mkdir -p /etc/systemd/journald.conf.d
  cat >/etc/systemd/journald.conf.d/volatile.conf <<'EOF'
[Journal]
Storage=volatile
RuntimeMaxUse=16M
EOF
  systemctl restart systemd-journald || true

  if systemctl list-unit-files | grep -q '^rsyslog\.service'; then
    systemctl disable --now rsyslog || true
  fi
  if systemctl list-unit-files | grep -q '^dphys-swapfile\.service'; then
    systemctl disable --now dphys-swapfile || true
  fi
  swapoff -a || true

  grep -qE '^tmpfs\s+/var/log\s' /etc/fstab || echo 'tmpfs /var/log tmpfs defaults,noatime,nosuid,size=32m 0 0' >>/etc/fstab
  grep -qE '^tmpfs\s+/tmp\s' /etc/fstab || echo 'tmpfs /tmp tmpfs defaults,noatime,nosuid,size=64m 0 0' >>/etc/fstab
  # Clear any old persistent journal files on disk.
  rm -rf /var/log/journal
fi

systemctl daemon-reload
rfkill unblock bluetooth || true
systemctl enable --now bluetooth || true
bluetoothctl power on || true
systemctl enable --now homevoice-ble.service

echo
echo "Installed homevoice-ble for room '$ROOM' -> $MEATHANDLER_URL"
echo "Check status:  sudo journalctl -u homevoice-ble -n 20 --no-pager"
if [ "$SD_HARDEN" = 1 ]; then
  echo
  echo "SD card protection enabled (RAM-only journald, swap off, tmpfs /var/log & /tmp)."
  echo "Reboot once to mount /var/log in RAM. For a 100% read-only root filesystem"
  echo "after you confirm everything works, run:"
  echo "  sudo raspi-config nonint enable_overlayfs && sudo reboot"
fi
