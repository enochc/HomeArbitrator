# Shared by flash.sh, nanoc6-set-room.sh and nanoc6-config.sh: load nanoc6.env and the token.
[ -f nanoc6.env ] || { echo "Copy nanoc6.env.example to nanoc6.env and fill it in." >&2; exit 1; }

# Read KEY=value lines as plain text instead of running the file as a script, so
# a value with spaces works with or without quotes (ROOM=Family Room) and
# characters such as $ stay as typed. Values are exported, as cargo needs them.
# A value given on the command (ROOM=Office ./flash.sh) wins over the file's.
load_env() {
  local line key value from_command n=0
  local dq='^"([^"]*)"[[:space:]]*(#.*)?$' sq="^'([^']*)'[[:space:]]*(#.*)?\$"
  # Names already in the environment, before the file adds its own.
  from_command=" $(compgen -e | tr '\n' ' ')"
  while IFS= read -r line || [ -n "$line" ]; do
    n=$((n + 1))
    line="${line%$'\r'}"
    [[ "$line" =~ ^[[:space:]]*(#.*)?$ ]] && continue
    # Never print the line itself: it may hold the token or Wi-Fi password.
    if ! [[ "$line" =~ ^[[:space:]]*(export[[:space:]]+)?([A-Za-z_][A-Za-z0-9_]*)=(.*)$ ]]; then
      echo "$1 line $n is not KEY=value." >&2
      return 1
    fi
    key="${BASH_REMATCH[2]}"
    value="${BASH_REMATCH[3]}"
    [[ "$from_command" == *" $key "* ]] && continue
    if [[ "$value" =~ $dq ]] || [[ "$value" =~ $sq ]]; then
      value="${BASH_REMATCH[1]}"
    else
      # No quotes: drop a trailing " # comment" and spaces around the value.
      [[ "$value" =~ ^[[:space:]]*# ]] && value=""
      value="${value%%[[:space:]]#*}"
      value="${value#"${value%%[![:space:]]*}"}"
      value="${value%"${value##*[![:space:]]}"}"
    fi
    export "$key=$value"
  done < "$1"
}
load_env nanoc6.env || exit 1

load_token() {
  [ -n "${MH_VOICE_TOKEN:-}" ] && return
  : "${MH_SSH:?Set MH_VOICE_TOKEN, or MH_SSH so the token can be fetched, in nanoc6.env}"
  echo "== Fetching MH_VOICE_TOKEN from $MH_SSH" >&2
  MH_VOICE_TOKEN="$(ssh "$MH_SSH" "sudo -n grep ^MH_VOICE_TOKEN= /etc/meathandler/env" | cut -d= -f2- | tr -d '\r"')"
  [ -n "$MH_VOICE_TOKEN" ] || { echo "Could not read the token; put it in nanoc6.env." >&2; exit 1; }
}
