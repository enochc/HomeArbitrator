#!/usr/bin/env bash
# Build the desktop app on macOS, sign it with a stable local identity and
# run it.
#
#     scripts/app-macos.sh --setup   # once: make the signing identity
#     scripts/app-macos.sh           # build (release), sign, run
#     scripts/app-macos.sh --debug   # same with a debug build
#
# Why: the app keeps its server token in the login keychain. macOS remembers
# "Always Allow" for a program by its code signature. A plain cargo build is
# signed ad hoc, and that signature changes with every build, so the keychain
# asked again after each rebuild. Signed with the same certificate every time,
# the app keeps its access: click "Always Allow" once and it stays.
#
# The identity is a self-signed code signing certificate named
# "Home Arbitrator Dev" (override with ARB_SIGN_IDENTITY). It is only trusted
# by this Mac and only used for this app. --setup makes it with openssl and
# imports it into the login keychain. To make it by hand instead: Keychain
# Access, Certificate Assistant, Create a Certificate, name it as above,
# Identity Type "Self Signed Root", Certificate Type "Code Signing".
set -euo pipefail

ID="${ARB_SIGN_IDENTITY:-Home Arbitrator Dev}"
BUNDLE_ID="dev.homearbitrator.app"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

if [ "$(uname)" != "Darwin" ]; then
  echo "This script is for macOS. Elsewhere: cargo run -p arbitrator-app --release" >&2
  exit 1
fi

have_identity() {
  security find-identity -p codesigning "$KEYCHAIN" 2>/dev/null | grep -q "\"$ID\""
}

setup() {
  if have_identity; then
    echo "Signing identity \"$ID\" already exists."
    return
  fi
  local tmp
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' RETURN
  cat >"$tmp/cert.cnf" <<CNF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $ID
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
CNF
  openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
    -keyout "$tmp/key.pem" -out "$tmp/cert.pem" -config "$tmp/cert.cnf" 2>/dev/null
  # A throwaway password: the file is deleted right after the import.
  local legacy=""
  if openssl version | grep -q "^OpenSSL 3"; then legacy="-legacy"; fi
  openssl pkcs12 -export $legacy -inkey "$tmp/key.pem" -in "$tmp/cert.pem" \
    -name "$ID" -out "$tmp/id.p12" -passout pass:arb
  # -T lets codesign use the key without asking each build.
  security import "$tmp/id.p12" -k "$KEYCHAIN" -P arb -T /usr/bin/codesign
  echo "Made signing identity \"$ID\" in the login keychain."
}

mode=release
case "${1:-}" in
  --setup) setup; exit 0 ;;
  --debug) mode=debug ;;
  "") ;;
  *) sed -n '2,8p' "$0"; exit 1 ;;
esac

if ! have_identity; then
  echo "No signing identity \"$ID\" yet. Run: scripts/app-macos.sh --setup" >&2
  exit 1
fi

cd "$ROOT"
if [ "$mode" = release ]; then
  cargo build -p arbitrator-app --release
else
  cargo build -p arbitrator-app
fi
BIN="$ROOT/target/$mode/arbitrator-app"
codesign --force --sign "$ID" --identifier "$BUNDLE_ID" "$BIN"
exec "$BIN"
