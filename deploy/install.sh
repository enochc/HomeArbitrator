#!/usr/bin/env bash
# Run on the Pi from the folder holding the arbitrator binary and these files:
#   sudo ./install.sh
# Safe to re-run: keeps /etc/arbitrator/env and the database, adds any new
# settings, and restarts the service.
set -euo pipefail
cd "$(dirname "$0")"
ENV=/etc/arbitrator/env
DATA=/var/lib/arbitrator

id arbitrator >/dev/null 2>&1 || useradd --system --home "$DATA" --shell /usr/sbin/nologin arbitrator
install -d -o arbitrator -g arbitrator -m 750 "$DATA"
install -d -m 755 /etc/arbitrator
install -m 755 arbitrator /usr/local/bin/arbitrator

touch "$ENV"
set_default() { grep -q "^$1=" "$ENV" || echo "$1=$2" >> "$ENV"; }
set_default ARB_DB "$DATA/arbitrator.db"
# Addresses and ports are never committed: scripts/arbitrator-deploy.sh passes
# them in from the local .env on a first install.
for key in ARB_LISTEN ARB_HA_URL ARB_LLM_URL; do
  if [ -n "${!key:-}" ]; then
    set_default "$key" "${!key}"
  elif ! grep -q "^$key=" "$ENV"; then
    echo "No $key in $ENV yet: add $key=... there and re-run."
  fi
done
set_default RUST_LOG info
# MeatHandler on this Pi already holds a Home Assistant token. Reuse it the
# first time so Arbitrator syncs straight away; replace it with a token of its
# own whenever you like.
if ! grep -q "^ARB_HA_TOKEN=." "$ENV"; then
  HA_TOKEN="$(grep '^MH_HA_TOKEN=' /etc/meathandler/env 2>/dev/null | cut -d= -f2- || true)"
  if [ -n "$HA_TOKEN" ]; then
    sed -i '/^ARB_HA_TOKEN=/d' "$ENV"
    echo "ARB_HA_TOKEN=$HA_TOKEN" >> "$ENV"
    echo "Using MeatHandler's Home Assistant token (MH_HA_TOKEN)."
  else
    echo "No Home Assistant token yet: add ARB_HA_TOKEN=... to $ENV and re-run."
  fi
fi
# Room presence (GET /v1/presence) asks MeatHandler on this Pi, over its plain
# HTTP listener, with its voice token. Both come from MeatHandler's env file the
# first time; nothing about them is committed.
if ! grep -q "^ARB_MEATHANDLER_URL=." "$ENV"; then
  MH_HTTP="$(grep '^MH_HTTP_ADDR=' /etc/meathandler/env 2>/dev/null | cut -d= -f2- || true)"
  if [ -n "$MH_HTTP" ]; then
    sed -i '/^ARB_MEATHANDLER_URL=/d' "$ENV"
    echo "ARB_MEATHANDLER_URL=http://127.0.0.1:${MH_HTTP##*:}" >> "$ENV"
    echo "Room presence: using MeatHandler's HTTP port (MH_HTTP_ADDR)."
  else
    echo "No ARB_MEATHANDLER_URL yet: room presence stays off until you add it to $ENV."
  fi
fi
if ! grep -q "^ARB_MEATHANDLER_TOKEN=." "$ENV"; then
  MH_TOKEN="$(grep '^MH_VOICE_TOKEN=' /etc/meathandler/env 2>/dev/null | cut -d= -f2- || true)"
  if [ -n "$MH_TOKEN" ]; then
    sed -i '/^ARB_MEATHANDLER_TOKEN=/d' "$ENV"
    echo "ARB_MEATHANDLER_TOKEN=$MH_TOKEN" >> "$ENV"
    echo "Room presence: using MeatHandler's voice token (MH_VOICE_TOKEN)."
  fi
fi
chown root:arbitrator "$ENV"
chmod 640 "$ENV"

install -m 644 arbitrator.service /etc/systemd/system/arbitrator.service
systemctl daemon-reload
systemctl enable arbitrator >/dev/null
systemctl restart arbitrator
sleep 1
systemctl --no-pager --lines=5 status arbitrator || true

echo
echo "Arbitrator: http://$(grep '^ARB_LISTEN=' "$ENV" | cut -d= -f2-) on this Pi (MeatHandler fronts it)."
echo "Make a client token with:"
echo "  sudo -u arbitrator env ARB_DB=$DATA/arbitrator.db arbitrator client add <name>"
echo "or from the Mac: scripts/arbitrator-deploy.sh --token <name>"
