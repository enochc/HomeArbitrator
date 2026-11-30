#!/usr/bin/env bash
# Set up and control the local LLM on the NXP EVK. Run on the Mac.
#
#   evk/llm-setup.sh            # same as install
#   evk/llm-setup.sh install    # build llama-server if needed, install the
#                               # HomeVoice LLM app, put the model in it, start it
#   evk/llm-setup.sh status     # is it up, and what does the app say
#   evk/llm-setup.sh restart    # stop and start the server
#   evk/llm-setup.sh stop       # stop until the next boot or start
#   evk/llm-setup.sh start
#   evk/llm-setup.sh build      # only build evk/bin/llama-server
#
# The HomeVoice LLM app (this folder's Android module) runs llama-server as a
# foreground service. It starts at boot and restarts the server if it exits,
# so after install nothing needs running by hand.
#
# Model: Qwen2.5-1.5B-Instruct in Q4_0. On the EVK's A53 cores Q4_0 reads
# prompts about 4x faster than Q4_K_M (no dotprod, so the K-quant kernels
# crawl). Measured Nov 30, 2026: about 4 s per command once warm, about 45 s
# for the first command after a start while it reads the device list.
set -euo pipefail

EVK="${EVK:-10.43.1.211:5555}"
HERE="$(cd "$(dirname "$0")" && pwd)"
SRC="${LLAMA_SRC:-$HOME/src/llama.cpp}"
MODEL_URL="https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/resolve/main/qwen2.5-1.5b-instruct-q4_0.gguf"
CACHE="${CACHE:-$HOME/.cache/homevoice}"
PKG=com.enoch.homevoice.evk
ADB=(adb -s "$EVK")

wait_healthy() {
  echo "Waiting for the model to load..."
  for _ in $(seq 60); do
    if curl -sf -m 3 "http://${EVK%:*}:8080/health" >/dev/null; then
      echo "llama-server is up at http://${EVK%:*}:8080"
      return 0
    fi
    sleep 2
  done
  echo "Not up after 2 minutes."; status; return 1
}

status() {
  if curl -sf -m 3 "http://${EVK%:*}:8080/health" >/dev/null; then echo "Health: ok"; else echo "Health: not answering"; fi
  "${ADB[@]}" shell "su 0 sh -c 'grep status /data/data/$PKG/shared_prefs/llm_status.xml; echo; tail -5 /data/data/$PKG/files/server.log'" || true
}

start() { "${ADB[@]}" shell am start -n "$PKG/.StatusActivity" >/dev/null; wait_healthy; }

build() {
  [ -x "$HERE/bin/llama-server" ] && return 0
  NDK="${ANDROID_NDK_HOME:-$(ls -d "$HOME"/Library/Android/sdk/ndk/* 2>/dev/null | sort -V | tail -1)}"
  [ -d "$NDK" ] || { echo "No NDK found. Install one in Android Studio (SDK Manager > SDK Tools > NDK)."; exit 1; }
  [ -d "$SRC" ] || git clone --depth 1 https://github.com/ggml-org/llama.cpp "$SRC"
  cmake -S "$SRC" -B "$SRC/build-android" \
    -DCMAKE_TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake" \
    -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-28 \
    -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF \
    -DLLAMA_CURL=OFF -DGGML_OPENMP=OFF -DGGML_NATIVE=OFF
  cmake --build "$SRC/build-android" --target llama-server -j
  mkdir -p "$HERE/bin"
  "$NDK"/toolchains/llvm/prebuilt/*/bin/llvm-strip -o "$HERE/bin/llama-server" "$SRC/build-android/bin/llama-server"
}

install() {
  adb connect "$EVK" >/dev/null
  build
  # The app: llama-server is packed inside it.
  (cd "$HERE/.." && ./gradlew -q :evk:assembleDebug)
  "${ADB[@]}" install -r "$HERE/build/outputs/apk/debug/evk-debug.apk"

  # The model goes in the app's own storage; Android won't let the app read
  # files from the shell's /data/local/tmp. Downloaded once to the Mac.
  if ! "${ADB[@]}" shell "su 0 test -f /data/data/$PKG/files/model.gguf"; then
    mkdir -p "$CACHE"
    local m="$CACHE/$(basename "$MODEL_URL")"
    [ -f "$m" ] || curl -L --fail -o "$m" "$MODEL_URL"
    "${ADB[@]}" push "$m" /data/local/tmp/model.gguf
    "${ADB[@]}" shell "su 0 sh -c '
      d=/data/data/$PKG/files; u=\$(stat -c %u /data/data/$PKG)
      mkdir -p \$d && mv /data/local/tmp/model.gguf \$d/model.gguf &&
      chown -R \$u:\$u \$d && chmod 700 \$d && chmod 600 \$d/model.gguf &&
      chcon \$(stat -c %C /data/data/$PKG) \$d \$d/model.gguf'"
  fi

  # Keep Android's battery saving from pausing it, then start it once (Android
  # only sends the boot signal to apps that have been opened at least once).
  "${ADB[@]}" shell dumpsys deviceidle whitelist +$PKG >/dev/null
  start
}

case "${1:-install}" in
  install) install ;;
  build) build ;;
  start) start ;;
  stop) "${ADB[@]}" shell am force-stop $PKG; echo "Stopped until the next boot or start." ;;
  restart) "${ADB[@]}" shell am force-stop $PKG; start ;;
  status) status ;;
  *) echo "usage: $0 [install|status|start|stop|restart|build]"; exit 1 ;;
esac
