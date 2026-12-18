#!/usr/bin/env bash
# Change the room a HomeVoice BLE scanner Pi reports, without reinstalling.
#
#     homevoice/pi-ble/ble-set-room.sh <pi-address> "<Room Name>"
#     homevoice/pi-ble/ble-set-room.sh pizero-family.local "Family Room"
#
# Optional: MEATHANDLER_URL=http://<meathandler-host>:<port> to also change where it reports.
# Updates /etc/homevoice-ble.env and the service description on the Pi, restarts
# the scanner and shows its first log lines. Use the exact room name you use in
# HomeVoice and Home Assistant (capitals and spaces matter).
set -euo pipefail

if [ $# -ne 2 ]; then
  sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
fi
HOST="$1"
ROOM="$2"
case "$HOST" in *@*) ;; *) HOST="enoch@$HOST" ;; esac

if ! [[ "$ROOM" =~ ^[A-Za-z0-9][A-Za-z0-9\ \'.-]{0,59}$ ]]; then
  echo "Room names may use letters, digits, spaces, ' . and - (up to 60 characters)." >&2
  exit 2
fi
URL="${MEATHANDLER_URL:-}"

REMOTE_SCRIPT=$(mktemp)
trap 'rm -f "$REMOTE_SCRIPT"' EXIT
cat >"$REMOTE_SCRIPT" <<'REMOTE'
set -euo pipefail
ROOM="$1"; URL="$2"
ENV=/etc/homevoice-ble.env
UNIT=/etc/systemd/system/homevoice-ble.service
[ -f "$ENV" ] || { echo "The scanner isn't installed here (no $ENV). Run install.sh first." >&2; exit 1; }
old=$(grep '^ROOM=' "$ENV" | cut -d= -f2-)
sed -i "s|^ROOM=.*|ROOM=$ROOM|" "$ENV"
if [ -n "$URL" ]; then sed -i "s|^MEATHANDLER_URL=.*|MEATHANDLER_URL=$URL|" "$ENV"; fi
sed -i "s|^Description=HomeVoice BLE room scanner (.*)|Description=HomeVoice BLE room scanner ($ROOM)|" "$UNIT"
systemctl daemon-reload
systemctl restart homevoice-ble
echo "Room: '$old' -> '$ROOM'"
grep '^MEATHANDLER_URL=' "$ENV"
sleep 8
journalctl -u homevoice-ble -n 4 --no-pager
REMOTE
scp -q "$REMOTE_SCRIPT" "$HOST:/tmp/hv-set-room.sh"
# -t so sudo can ask for the password; the script itself comes from the file.
ssh -t "$HOST" "sudo bash /tmp/hv-set-room.sh $(printf '%q ' "$ROOM" "$URL"); rm -f /tmp/hv-set-room.sh"
