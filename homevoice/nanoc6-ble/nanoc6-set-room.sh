#!/usr/bin/env bash
# Change the room a NanoC6 scanner reports, over Wi-Fi. No cable, no reflash.
#
#   ./nanoc6-set-room.sh <address> "<Room Name>"
#   ./nanoc6-set-room.sh nanoc6-1a2b "Family Room"
#   ./nanoc6-set-room.sh <address>              # show its current room
#
# <address> is the unit's IP or hostname (nanoc6-xxxx, printed on the serial
# log and shown in the router's client list). The new room is saved on the
# board and used from the next report. Use the exact room name you use in
# Arbitrator and Home Assistant (capitals and spaces matter).
set -euo pipefail
cd "$(dirname "$0")"

if [ $# -lt 1 ] || [ $# -gt 2 ]; then
  sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
fi
HOST="$1"

if [ $# -eq 1 ]; then
  curl -fsS --max-time 5 "http://$HOST/"; echo
  exit 0
fi

# Not called ROOM: lib.sh loads nanoc6.env, whose ROOM would replace it.
new_room="$2"
if ! [[ "$new_room" =~ ^[A-Za-z0-9][A-Za-z0-9\ \'.-]{0,59}$ ]]; then
  echo "Room names may use letters, digits, spaces, ' . and - (up to 60 characters)." >&2
  exit 2
fi

. ./lib.sh
load_token

old=$(curl -fsS --max-time 5 "http://$HOST/" || true)
curl -sS --fail-with-body --max-time 10 -X PUT \
  -H "Authorization: Bearer $MH_VOICE_TOKEN" \
  -H "Content-Type: text/plain" \
  --data-binary "$new_room" "http://$HOST/room"
echo
[ -n "$old" ] && echo "(was: $old)"
