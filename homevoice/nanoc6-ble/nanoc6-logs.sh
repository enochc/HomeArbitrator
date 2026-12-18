#!/usr/bin/env bash
# Tail a NanoC6's serial log over USB without building or flashing anything.
#   ./nanoc6-logs.sh                         # the one board plugged in
#   ./nanoc6-logs.sh -p /dev/cu.usbmodem1101 # pick a port when several are
# Opening the port resets the board, so the log starts from boot. Ctrl+C quits.
# Arguments go to `espflash monitor`.
set -euo pipefail
command -v espflash >/dev/null || { echo "Install espflash first: cargo install espflash --locked" >&2; exit 1; }
# With a local build, espflash decodes panic addresses; without one it still shows the log.
ELF="$(dirname "$0")/target/riscv32imac-unknown-none-elf/release/nanoc6-ble"
if [ -f "$ELF" ]; then
  exec espflash monitor --chip esp32c6 --elf "$ELF" "$@"
fi
exec espflash monitor --chip esp32c6 "$@"
