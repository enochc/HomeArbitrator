#!/usr/bin/env bash
# Build the room scanner firmware and flash it to a NanoC6 on USB.
#
#   ./flash.sh                               # flash, then show the serial log
#   ./flash.sh --port /dev/cu.usbmodem1101   # pick the port
#   RSSI_OFFSET=5 ./flash.sh                 # this unit reads 5 dB weak
#
# Every unit gets the same firmware. Set each one's room afterwards with
# ./nanoc6-set-room.sh. Settings come from nanoc6.env (see nanoc6.env.example).
# Arguments go to espflash.
set -euo pipefail
cd "$(dirname "$0")"
case "${1:-}" in -h|--help) sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;; esac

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
