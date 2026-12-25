#!/usr/bin/env bash
# Show or change a NanoC6 scanner's settings over Wi-Fi. No cable, no reflash.
#
#   ./nanoc6-config.sh <address>                          # show settings and health
#   ./nanoc6-config.sh <address> key=value [key=value...] # change settings
#   ./nanoc6-config.sh nanoc6-1a2b meathandler_url=http://<meathandler-host>:<port>
#   ./nanoc6-config.sh nanoc6-1a2b rssi_offset=4 room="Family Room"
#   ./nanoc6-config.sh nanoc6-1a2b led=off                # stop the blue LED blinking
#   ./nanoc6-config.sh nanoc6-1a2b meathandler_url=       # back to the built-in value
#
# Keys: room, meathandler_url, token, rssi_offset, wifi_ssid, wifi_password, led.
# Everything built in from nanoc6.env is the default; a saved value replaces it.
# Wi-Fi changes restart the board. If it can't join the new network after about
# a minute, it goes back to the built-in one until its next restart.
# Changing the token: pass the board's current token as MH_VOICE_TOKEN.
set -euo pipefail
cd "$(dirname "$0")"

if [ $# -lt 1 ]; then
  sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
fi
HOST="$1"
shift

if [ $# -eq 0 ]; then
  curl -fsS --max-time 5 "http://$HOST/"; echo
  exit 0
fi

body=""
for kv in "$@"; do
  case "$kv" in
    *=*) ;;
    *) echo "Expected key=value, got: $kv" >&2; exit 2 ;;
  esac
  body+="$kv"$'\n'
done

given="${MH_VOICE_TOKEN:-}"
. ./lib.sh
# A token given on the command line wins over nanoc6.env's.
[ -n "$given" ] && MH_VOICE_TOKEN="$given"
load_token

curl -sS --fail-with-body --max-time 10 -X PUT \
  -H "Authorization: Bearer $MH_VOICE_TOKEN" \
  -H "Content-Type: text/plain" \
  --data-binary "$body" "http://$HOST/settings"
echo
