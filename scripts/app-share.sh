#!/usr/bin/env bash
# Build the Android app to share with family, and put it in Google Drive.
#
#     scripts/app-share.sh           # into My Drive/Home Arbitrator on this Mac
#     scripts/app-share.sh FOLDER    # into another folder
#
# The app file is always HomeArbitrator.apk and is written over in place, so
# its Drive link stays the same from one version to the next. This never
# shares it: who can open the link is set in Drive.
#
# This copy leaves out ARB_APP_SERVER, as anyone with the file could read the
# address in it. The invite fills it in, or it is typed during setup.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
NAME=HomeArbitrator.apk

case "${1:-}" in
  -h|--help) sed -n '2,/^set /{/^#/s/^# \{0,1\}//p;}' "$0"; exit 0 ;;
esac

if [ $# -gt 0 ]; then
  DEST=$1
  [ -d "$DEST" ] || { echo "No folder $DEST." >&2; exit 1; }
else
  shopt -s nullglob
  drives=("$HOME"/Library/CloudStorage/GoogleDrive-*/"My Drive")
  [ ${#drives[@]} -eq 1 ] || {
    echo "Found ${#drives[@]} Google Drives on this Mac. Give the folder: $0 FOLDER" >&2; exit 1; }
  DEST="${drives[0]}/Home Arbitrator"
fi

# Android Studio's own Java, when the shell has none.
STUDIO="/Applications/Android Studio.app/Contents/jbr/Contents/Home"
if [ -z "${JAVA_HOME:-}" ] && [ -d "$STUDIO" ]; then export JAVA_HOME=$STUDIO; fi

(cd "$ROOT/android" && ARB_APP_SERVER="" ./gradlew --console=plain :app:assembleRelease)
APK="$ROOT/android/app/build/outputs/apk/release/app-release.apk"

# Make sure the address really is left out.
if [ -f "$ROOT/.env" ]; then
  host=$(sed -n 's/^ARB_APP_SERVER=//p' "$ROOT/.env" | tr -d '"' | sed -E 's#^[a-z]+://##; s#[:/].*##')
  # Counted rather than grep -q, which would stop unzip early and fail the pipe.
  if [ -n "$host" ]; then
    found=$(unzip -p "$APK" 'lib/*/libarbitrator_app.so' | LC_ALL=C grep -acF -- "$host" || true)
    [ "$found" = 0 ] || { echo "The server address is in the app; not sharing it." >&2; exit 1; }
  fi
fi

mkdir -p "$DEST"
# Written into the file that is there: a new file would get a new link.
cat "$APK" > "$DEST/$NAME"
cmp "$APK" "$DEST/$NAME"
echo "Built from $(git -C "$ROOT" log -1 --format='%h, %s')"
echo "Saved to $DEST/$NAME"

# Drive names the file on its side a few seconds after it is first written.
if [[ "$DEST" == */CloudStorage/GoogleDrive-* ]]; then
  id=""
  for _ in $(seq 30); do
    id=$(xattr -p 'com.google.drivefs.item-id#S' "$DEST/$NAME" 2>/dev/null || true)
    case "$id" in ""|local-*) sleep 1 ;; *) break ;; esac
  done
  case "$id" in
    ""|local-*) echo "Drive hasn't uploaded it yet. Get the link in Drive: Share > Copy link." ;;
    *) echo "Link: https://drive.google.com/file/d/$id/view" ;;
  esac
fi
