# Shared by flash.sh and nanoc6-set-room.sh: load nanoc6.env and the token.
[ -f nanoc6.env ] || { echo "Copy nanoc6.env.example to nanoc6.env and fill it in." >&2; exit 1; }
set -a; . ./nanoc6.env; set +a

load_token() {
  [ -n "${MH_VOICE_TOKEN:-}" ] && return
  : "${MH_SSH:?Set MH_VOICE_TOKEN, or MH_SSH so the token can be fetched, in nanoc6.env}"
  echo "== Fetching MH_VOICE_TOKEN from $MH_SSH" >&2
  MH_VOICE_TOKEN="$(ssh "$MH_SSH" "sudo -n grep ^MH_VOICE_TOKEN= /etc/meathandler/env" | cut -d= -f2- | tr -d '\r"')"
  [ -n "$MH_VOICE_TOKEN" ] || { echo "Could not read the token; put it in nanoc6.env." >&2; exit 1; }
}
