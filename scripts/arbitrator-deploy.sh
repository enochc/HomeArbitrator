#!/usr/bin/env bash
# Build the arbitrator server, deploy it to the MeatHandler Pi and restart it.
#
#     scripts/arbitrator-deploy.sh               # test, build, deploy, restart
#     scripts/arbitrator-deploy.sh --skip-tests  # same, without cargo test
#     scripts/arbitrator-deploy.sh --restart     # only restart the service
#     scripts/arbitrator-deploy.sh --logs        # only show the recent log
#     scripts/arbitrator-deploy.sh --token NAME  # make a client token on the Pi
#     scripts/arbitrator-deploy.sh --import      # copy MeatHandler's house facts,
#                                                # answer rules and voice log in
#     scripts/arbitrator-deploy.sh --import-phones  # copy MeatHandler's saved
#                                                # phone names (room presence)
#
# Needs Docker running (cross builds inside a container) and ssh access to the
# Pi. sudo on the Pi asks for your password.
#
# Deploying copies the binary and deploy/* to ~/arbitrator-install on the Pi
# and runs install.sh there, which keeps /etc/arbitrator/env and the database.
#
# Override the target with ARB_HOST (default enoch@MeatHandler.local).
# Real addresses and ports live in the repo's gitignored .env (.env.example).
set -euo pipefail

TARGET=armv7-unknown-linux-gnueabihf
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# ARB_LISTEN, ARB_HA_URL and ARB_LLM_URL from .env are handed to install.sh,
# which only uses them for settings the Pi doesn't have yet.
if [ -f "$ROOT/.env" ]; then set -a; . "$ROOT/.env"; set +a; fi
HOST="${ARB_HOST:-enoch@MeatHandler.local}"

tests=1
mode=deploy
name=""
while [ $# -gt 0 ]; do
  case "$1" in
    --skip-tests) tests=0 ;;
    --restart) mode=restart ;;
    --logs) mode=logs ;;
    --token) mode=token; name="${2:?--token needs a client name}"; shift ;;
    --import) mode=import ;;
    --import-phones) mode=import-phones ;;
    -h|--help) sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "Unknown option: $1 (try --help)" >&2; exit 2 ;;
  esac
  shift
done

step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }

# Arbitrator listens on the Pi's loopback only, so check it over ssh.
check() {
  step "Waiting for the service"
  : "${ARB_LISTEN:?Set ARB_LISTEN in .env (the address Arbitrator listens on, on the Pi)}"
  if ssh "$HOST" "for i in \$(seq 20); do curl -sf -m 2 http://$ARB_LISTEN/v1/health >/dev/null && exit 0; sleep 1; done; exit 1"; then
    echo "Up: /v1/health answers on the Pi."
    ssh -t "$HOST" 'sudo journalctl -u arbitrator -n 10 --no-pager'
  else
    echo "No answer from /v1/health after 20 s. Recent log:" >&2
    ssh -t "$HOST" 'sudo journalctl -u arbitrator -n 40 --no-pager'
    return 1
  fi
}

case "$mode" in
  logs)
    ssh -t "$HOST" 'sudo journalctl -u arbitrator -n 40 --no-pager'
    exit 0
    ;;
  restart)
    step "Restarting arbitrator on $HOST"
    ssh -t "$HOST" 'sudo systemctl restart arbitrator'
    check
    exit $?
    ;;
  import)
    step "Importing MeatHandler's facts, answer rules and voice log (sudo asks for your password)"
    # Safe to repeat: facts and rules are replaced, voice log lines already
    # imported are skipped. A missing file is left alone rather than imported
    # as empty.
    ssh -t "$HOST" 'sudo -v && D=/var/lib/meathandler &&
      A="sudo -u arbitrator env ARB_DB=/var/lib/arbitrator/arbitrator.db /usr/local/bin/arbitrator import" &&
      if sudo test -f $D/house-facts.md; then sudo cat $D/house-facts.md | $A facts -; else echo "No $D/house-facts.md"; fi &&
      if sudo test -f $D/answer-rules.json; then sudo cat $D/answer-rules.json | $A rules -; else echo "No $D/answer-rules.json"; fi &&
      for f in voice-log.jsonl.3 voice-log.jsonl.2 voice-log.jsonl.1 voice-log.jsonl; do
        if sudo test -f $D/$f; then sudo cat $D/$f | $A voice-log - | sed "s/^-/$f/"; fi
      done'
    exit 0
    ;;
  import-phones)
    step "Importing MeatHandler's phone names (sudo asks for your password)"
    # Safe to repeat: a phone already named here keeps its name.
    ssh -t "$HOST" 'sudo -v && F=/var/lib/meathandler/presence-beacons.json &&
      if sudo test -f $F; then
        sudo cat $F | sudo -u arbitrator env ARB_DB=/var/lib/arbitrator/arbitrator.db /usr/local/bin/arbitrator import phones -
      else echo "No $F: nothing to import"; fi'
    exit 0
    ;;
  token)
    step "Making a client token for $name (shown once)"
    ssh -t "$HOST" "sudo -u arbitrator env ARB_DB=/var/lib/arbitrator/arbitrator.db /usr/local/bin/arbitrator client add '$name'"
    exit 0
    ;;
esac

cd "$ROOT"

if ! docker info >/dev/null 2>&1; then
  echo "Docker isn't running. Start Docker Desktop (cross builds inside a container) and try again." >&2
  exit 1
fi
command -v cross >/dev/null || { echo "cross isn't installed: cargo install cross" >&2; exit 1; }

COMMIT="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
if [ -n "$(git status --porcelain -- crates Cargo.toml Cargo.lock 2>/dev/null)" ]; then
  COMMIT="$COMMIT + uncommitted changes"
fi

if [ "$tests" = 1 ]; then
  step "cargo test"
  cargo test --quiet
fi

step "Building for the Pi ($TARGET)"
cross build --release --target "$TARGET" -p arbitrator-server
BIN="$ROOT/target/$TARGET/release/arbitrator"
[ -f "$BIN" ] || { echo "Build finished but $BIN is missing." >&2; exit 1; }

step "Copying to $HOST:~/arbitrator-install"
ssh "$HOST" 'mkdir -p ~/arbitrator-install'
scp -q "$BIN" "$ROOT"/deploy/arbitrator.service "$ROOT"/deploy/install.sh "$HOST:arbitrator-install/"

step "Installing and restarting (sudo asks for your password)"
ssh -t "$HOST" "cd ~/arbitrator-install && chmod +x install.sh && sudo ARB_LISTEN='${ARB_LISTEN:-}' ARB_HA_URL='${ARB_HA_URL:-}' ARB_LLM_URL='${ARB_LLM_URL:-}' ./install.sh"

check
echo
echo "Deployed $COMMIT to $HOST."
