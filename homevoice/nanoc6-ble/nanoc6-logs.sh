#!/usr/bin/env bash
# Tail a NanoC6's log, over USB or over Wi-Fi. Nothing to build or flash.
#   ./nanoc6-logs.sh                         # USB: the one board plugged in
#   ./nanoc6-logs.sh -p /dev/cu.usbmodem1101 # USB: pick a port when several are
#   ./nanoc6-logs.sh --wifi nanoc6-1a2b      # Wi-Fi: the board's GET /log, every 2 s
# Over USB this restarts the board, so the log starts from boot.
# Over Wi-Fi the board keeps running; you see its last few kilobytes of log,
# then new lines as they appear. Ctrl+C quits.
set -euo pipefail

if [ "${1:-}" = "--wifi" ]; then
  HOST="${2:?Usage: $0 --wifi <address>}"
  prev=""
  while true; do
    if cur=$(curl -fsS --max-time 5 "http://$HOST/log"); then
      if [ -z "$prev" ]; then
        printf '%s\n' "$cur"
      else
        # Print only the lines after the last line we already showed.
        last=$(printf '%s\n' "$prev" | tail -n 1)
        printf '%s\n' "$cur" | awk -v last="$last" 'found { print } $0 == last { found = 1 }'
      fi
      prev="$cur"
    else
      echo "(no answer from $HOST)" >&2
    fi
    sleep 2
  done
fi

command -v espflash >/dev/null || { echo "Install espflash first: cargo install espflash --locked" >&2; exit 1; }
# Without --non-interactive, espflash 4 leaves the board stopped in its
# bootloader, silent until Ctrl+R. With it, the board restarts and runs.
# With a local build, espflash decodes panic addresses; without one it still shows the log.
ELF="$(dirname "$0")/target/riscv32imac-unknown-none-elf/release/nanoc6-ble"
if [ -f "$ELF" ]; then
  exec espflash monitor --non-interactive --chip esp32c6 --elf "$ELF" "$@"
fi
exec espflash monitor --non-interactive --chip esp32c6 "$@"
