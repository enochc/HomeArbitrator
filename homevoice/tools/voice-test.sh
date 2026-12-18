#!/usr/bin/env bash
# End-to-end test of the voice path against the real house, run on the Mac.
#
#   HA_TOKEN=<long-lived token> tools/voice-test.sh            # tests "color lamp"
#   HA_TOKEN=<long-lived token> tools/voice-test.sh "porch"    # another device
#
# 1. Lists what Home Assistant can control (what the voice model will see).
# 2. Turns the device on, dims it, and turns it off straight through Home
#    Assistant's API, printing the state after each step.
# 3. Runs meathandler-server locally (same code as on the Pi) pointed at the
#    LLM on the EVK and at Home Assistant, and sends it spoken-style commands.
#
# The token is only read from the environment; nothing is written to disk.
set -euo pipefail

: "${HA_TOKEN:?Set HA_TOKEN to a Home Assistant long-lived access token}"
# HA_URL and LLM_URL can also come from the repo's gitignored .env.
HERE="$(cd "$(dirname "$0")" && pwd)"
if [ -f "$HERE/../../.env" ]; then set -a; . "$HERE/../../.env"; set +a; fi
HA="${HA_URL:-${ARB_HA_URL:?Set HA_URL (or ARB_HA_URL in .env) to Home Assistant base URL}}"
LLM="${LLM_URL:-${ARB_LLM_URL:?Set LLM_URL (or ARB_LLM_URL in .env) to llama-server base URL}}"
SERVER_DIR="${SERVER_DIR:-$HOME/meatpi/meathandler-server}"
NAME="${1:-color lamp}"
AUTH="Authorization: Bearer $HA_TOKEN"

ha_get() { curl -sf -m 10 -H "$AUTH" "$HA$1"; }
# Prints Home Assistant's answer when a service call fails, then carries on,
# so one bad step doesn't hide the rest of the test.
ha_call() {
  local out code
  out="$(curl -s -m 30 -w '\n%{http_code}' -H "$AUTH" -H 'Content-Type: application/json' \
    -d "$3" "$HA/api/services/$1/$2")" || { echo "    $1.$2: no answer within 30 s"; return 0; }
  code="${out##*$'\n'}"
  [ "$code" = 200 ] || echo "    $1.$2 failed: HTTP $code: $(printf '%s' "${out%$'\n'*}" | head -c 300)"
}

echo "== 1. Devices the voice model will see"
STATES="$(ha_get /api/states)" || { echo "Home Assistant at $HA refused the request. Check HA_TOKEN."; exit 1; }
printf '%s' "$STATES" | python3 -c '
import json, sys
domains = {"light","switch","fan","cover","lock","climate","media_player","scene","script"}
rows = sorted((s["entity_id"], s["attributes"].get("friendly_name", "")) for s in json.load(sys.stdin)
              if s["entity_id"].split(".")[0] in domains)
for eid, name in rows:
    print(f"  {eid:45} {name}")
print(f"  ({len(rows)} devices)")'

IDS="$(printf '%s' "$STATES" | NAME="$NAME" python3 -c '
import json, os, sys
want = os.environ["NAME"].lower()
for s in json.load(sys.stdin):
    if s["entity_id"].startswith("light.") and want in s["attributes"].get("friendly_name", "").lower():
        print(s["entity_id"])')"
[ -n "$IDS" ] || { echo "No light named like \"$NAME\". Pick one from the list above."; exit 1; }
ID="$(printf '%s\n' "$IDS" | head -1)"
if [ "$(printf '%s\n' "$IDS" | wc -l)" -gt 1 ]; then
  echo
  echo "  Note: more than one light matches \"$NAME\":"; printf '    %s\n' $IDS
  echo "  Testing $ID. If the lamp shows up twice (Control4 and the Hue integration),"
  echo "  disable one in Home Assistant so voice commands aren't ambiguous."
fi

state() {
  ha_get "/api/states/$ID" | python3 -c '
import json, sys
s = json.load(sys.stdin); a = s["attributes"]
b = a.get("brightness")
pct = "%d%%" % round(b * 100 / 255) if b is not None else "-"
print("    state=%s  brightness=%s  color_mode=%s  modes=%s" % (s["state"], pct, a.get("color_mode"), a.get("supported_color_modes")))'
}

echo
echo "== 2. Direct Home Assistant control of $ID"
echo "  before:"; state
echo "  turn on:"; ha_call light turn_on "{\"entity_id\":\"$ID\"}"; sleep 3; state
echo "  30 percent:"; ha_call light turn_on "{\"entity_id\":\"$ID\",\"brightness_pct\":30}"; sleep 3; state
echo "  turn off:"; ha_call light turn_off "{\"entity_id\":\"$ID\"}"; sleep 3; state

echo
echo "== 3. Voice path: MeatHandler (this Mac) -> EVK LLM -> Home Assistant"
curl -sf -m 5 "$LLM/health" >/dev/null || { echo "LLM at $LLM is not answering. Run evk/llm-setup.sh start."; exit 1; }
TMP="$(mktemp -d)"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=localhost \
  -keyout "$TMP/key.pem" -out "$TMP/cert.pem" >/dev/null 2>&1
echo "  building meathandler-server (first build takes a minute)..."
(cd "$SERVER_DIR" && cargo build -q)
VOICE_TOKEN="test-$RANDOM$RANDOM"
MH_VOICE_TOKEN="$VOICE_TOKEN" MH_HA_URL="$HA" MH_HA_TOKEN="$HA_TOKEN" MH_LLM_URL="$LLM" \
MH_DB="$TMP/mh.db" MH_HTTP_ADDR=127.0.0.1:18080 MH_HTTPS_ADDR=127.0.0.1:18443 \
MH_TLS_CERT="$TMP/cert.pem" MH_TLS_KEY="$TMP/key.pem" \
  "$SERVER_DIR/target/debug/meathandler-server" > "$TMP/mh.log" 2>&1 &
PID=$!
trap 'kill $PID 2>/dev/null; rm -rf "$TMP"' EXIT
for _ in $(seq 20); do curl -sf -m 1 http://127.0.0.1:18080/healthz >/dev/null && break; sleep 0.5; done

say() {
  printf '  "%s"\n' "$1"
  curl -s -m 150 -X POST http://127.0.0.1:18080/api/voice \
    -H "Authorization: Bearer $VOICE_TOKEN" -H 'Content-Type: application/json' \
    -d "$(python3 -c 'import json,sys; print(json.dumps({"text": sys.argv[1]}))' "$1")" |
  python3 -c '
import json, sys
r = json.load(sys.stdin)
print("    -> %s  [%s: %s %s %s, ok=%s, %s ms]" % (r.get("say"), r.get("source"), r.get("action"), r.get("entity_id"), r.get("value"), r.get("ok"), r.get("ms")))'
  sleep 2
}
LAMP="$(ha_get "/api/states/$ID" | python3 -c 'import json,sys; print(json.load(sys.stdin)["attributes"].get("friendly_name","the lamp").lower())')"
echo "  (the first LLM command reads the whole device list and can take 30 s or more)"
say "turn on the $LAMP"
say "set the $LAMP to 30 percent"
say "it's too dark in here, make the $LAMP brighter"
say "what's the capital of France"
say "turn off the $LAMP"
echo "  final state:"; state
