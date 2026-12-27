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
  ./flash.sh --info                        show the connected board's version and settings

Options:
  -h, --help, help, man   show this help; nothing is built or flashed
  --info                  show the firmware version and settings of the board on
                          USB, without building firmware or flashing; needs no nanoc6.env or Wi-Fi.
                          Restarts the board twice; takes up to a minute or so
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

need_espflash() {
  command -v espflash >/dev/null || { echo "Install espflash first: cargo install espflash --locked" >&2; exit 1; }
}

# What a build from this folder is called: the version in Cargo.toml and the
# commit that last changed the firmware, plus "changed" for uncommitted edits.
firmware_version() {
  local files="src build.rs Cargo.toml Cargo.lock rust-toolchain.toml .cargo" number commit
  number="$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -n 1)"
  # shellcheck disable=SC2086  # a list of paths
  commit="$(git log -1 --format=%h --abbrev=7 -- $files 2>/dev/null || true)"
  [ -n "$commit" ] || { echo "$number"; return; }
  # shellcheck disable=SC2086
  [ -z "$(git status --porcelain -- $files)" ] || commit="$commit changed"
  echo "$number ($commit)"
}

# Show the board's firmware and settings: the saved ones from its flash, then what it says it
# uses when it starts. Values built into the firmware can't be read from flash.
# Arguments go to espflash.
info() {
  need_espflash
  local host reader i
  tmp="$(mktemp -d)"
  tty="$(stty -g 2>/dev/null || true)"
  pid=""
  # The copy may hold the token and Wi-Fi password, so it never outlives this.
  trap 'cleanup' EXIT
  trap 'exit 130' INT TERM

  # Built first, so a problem here doesn't restart the board.
  host="$(rustc -vV | sed -n 's/^host: //p')"
  (cd beacon-tests && cargo build -q --bin saved-settings --target "$host")
  reader="beacon-tests/target/$host/debug/saved-settings"

  echo "== Reading the board over USB"
  # espflash's default partition table: settings at 0x9000 (nvs), then the
  # firmware at 0x10000, of which this reads the version and the texts.
  if ! espflash read-flash --non-interactive --chip esp32c6 "$@" 0x9000 0x38000 "$tmp/flash" </dev/null >"$tmp/out" 2>&1; then
    cat "$tmp/out" >&2
    echo "Could not read the board. Close any open log (Ctrl+C) and check the cable; with several boards, add --port. If the board stays quiet afterwards, unplug it and plug it back in." >&2
    exit 1
  fi
  echo
  "$reader" "$tmp/flash" "$(firmware_version)"
  rm -f "$tmp/flash"

  echo
  echo "In use, from its startup log (waits up to a minute for Wi-Fi):"
  espflash monitor --non-interactive --chip esp32c6 "$@" </dev/null >"$tmp/log" 2>"$tmp/err" &
  pid=$!
  # A first Wi-Fi join can fail and take 20 seconds or more to come right.
  for ((i = 0; i < 120; i++)); do
    grep -aq 'Got IP' "$tmp/log" && break
    # Silent for 10 seconds: it isn't going to say anything.
    [ "$i" -lt 20 ] || grep -aq 'nanoc6-ble starting' "$tmp/log" || break
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.5
  done
  stop_log
  if ! grep -aq 'nanoc6-ble starting' "$tmp/log"; then
    echo "  unknown: the board printed no startup line"
    cat "$tmp/err" >&2
    exit 1
  fi
  LC_ALL=C tr -d '\r' <"$tmp/log" | LC_ALL=C sed -nE \
    -e 's/^.*(INFO|WARN|ERROR) - nanoc6-ble starting:? ?/  /p' \
    -e 's/^.*(INFO|WARN|ERROR) - Wi-Fi connected:.*ssid: ("[^"]*").*/  Wi-Fi connected to \2/p' \
    -e 's/^.*(INFO|WARN|ERROR) - (Wi-Fi connect failed.*|Wi-Fi connect gave.*|Got IP.*)/  \2/p'
  if grep -aq 'Got IP' "$tmp/log"; then
    echo
    echo "Every setting in use, over Wi-Fi: ./nanoc6-config.sh <address without the /24>"
  else
    echo "  no address yet; the board keeps trying"
    echo
    echo "To keep watching: ./nanoc6-logs.sh (add -p <port> with several boards)"
  fi
}

stop_log() {
  [ -n "$pid" ] || return 0
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  pid=""
  # espflash puts the terminal in raw mode and can't undo that when stopped.
  [ -z "$tty" ] || stty "$tty" 2>/dev/null || true
}

cleanup() {
  stop_log
  rm -rf "$tmp"
}

# --info may stand anywhere; the other arguments still go to espflash.
want_info=""
for arg in "$@"; do
  shift
  if [ "$arg" = "--info" ]; then want_info=1; else set -- "$@" "$arg"; fi
done
if [ -n "$want_info" ]; then info "$@"; exit 0; fi

. ./lib.sh
: "${WIFI_SSID:?Set WIFI_SSID in nanoc6.env}"
: "${WIFI_PASSWORD:?Set WIFI_PASSWORD in nanoc6.env}"
: "${MEATHANDLER_URL:?Set MEATHANDLER_URL in nanoc6.env}"
case "$MEATHANDLER_URL" in
  http://*) MEATHANDLER_URL="${MEATHANDLER_URL%/}" ;;
  *) echo "MEATHANDLER_URL must be MeatHandler's plain http:// LAN address (the one the Pi scanners use), not https." >&2; exit 1 ;;
esac
load_token

need_espflash

FIRMWARE_VERSION="$(firmware_version)"
export FIRMWARE_VERSION WIFI_SSID WIFI_PASSWORD MH_VOICE_TOKEN MEATHANDLER_URL RSSI_OFFSET ROOM
echo "== Building $FIRMWARE_VERSION"
cargo build --release
espflash flash --chip esp32c6 --monitor "$@" target/riscv32imac-unknown-none-elf/release/nanoc6-ble
