#!/usr/bin/env bash
# Build the room scanner firmware and flash it to a NanoC6 on USB.
# ./flash.sh --help lists the options and settings.
set -euo pipefail
cd "$(dirname "$0")"

usage() {
  cat <<'EOF'
Build the room scanner firmware and flash it to a NanoC6 on USB.

Usage: ./flash.sh [options]

  ./flash.sh                               flash, then show the serial log
  ./flash.sh --port /dev/cu.usbmodem1101   pick the board when several are plugged in
  ROOM="Family Room" ./flash.sh            starting room for this board
  RSSI_OFFSET=5 ./flash.sh                 this board reads 5 dB weak

Options:
  -h, --help, help, man   show this help; nothing is built or flashed
  -p, --port <port>       USB port of the board (ls /dev/cu.usbmodem*)
  -B, --baud <rate>       flashing speed
  Other options go to espflash as they are: espflash flash --help

Settings, one KEY=value per line in nanoc6.env (copy nanoc6.env.example):
  WIFI_SSID         required   2.4 GHz network name
  WIFI_PASSWORD     required   its password
  MEATHANDLER_URL   required   http://<meathandler-host>:<port>, not https
  MH_VOICE_TOKEN    required, unless MH_SSH is set
  MH_SSH            optional   user@host to fetch the token from over ssh
  ROOM              optional   room a board starts with, e.g. Family Room
  RSSI_OFFSET       optional   dB added to each reading, -40 to 40, default 0

Any setting can also go in front of the command, as with ROOM above. It then
wins over nanoc6.env for that run. ROOM= ./flash.sh builds with no room.

These are starting values. A setting saved on the board, including its room,
wins and survives flashing. To change a running board over Wi-Fi:
  ./nanoc6-set-room.sh <address> "Family Room"
  ./nanoc6-config.sh <address> rssi_offset=5

Ctrl+C leaves the serial log. If the board is not found, hold its button while
plugging it in.
EOF
}
for arg in "$@"; do
  case "$arg" in -h|--help) usage; exit 0 ;; esac
done
case "${1:-}" in help|man|-help) usage; exit 0 ;; esac

. ./lib.sh
: "${WIFI_SSID:?Set WIFI_SSID in nanoc6.env}"
: "${WIFI_PASSWORD:?Set WIFI_PASSWORD in nanoc6.env}"
: "${MEATHANDLER_URL:?Set MEATHANDLER_URL in nanoc6.env}"
case "$MEATHANDLER_URL" in
  http://*) MEATHANDLER_URL="${MEATHANDLER_URL%/}" ;;
  *) echo "MEATHANDLER_URL must be MeatHandler's plain http:// LAN address (the one the Pi scanners use), not https." >&2; exit 1 ;;
esac
load_token

command -v espflash >/dev/null || { echo "Install espflash first: cargo install espflash --locked" >&2; exit 1; }

export WIFI_SSID WIFI_PASSWORD MH_VOICE_TOKEN MEATHANDLER_URL RSSI_OFFSET ROOM
echo "== Building"
cargo build --release
espflash flash --chip esp32c6 --monitor "$@" target/riscv32imac-unknown-none-elf/release/nanoc6-ble
