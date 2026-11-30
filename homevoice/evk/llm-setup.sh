#!/usr/bin/env bash
# Build llama-server for the EVK (Android 13, arm64), push it and the model
# over ADB, and start it on port 8080. Run on the Mac:
#
#   evk/llm-setup.sh            # build, push, start
#   evk/llm-setup.sh start      # just (re)start the server
#   evk/llm-setup.sh stop
#
# The server does not survive a reboot yet; run "start" again after one.
#
# Model: Qwen2.5-1.5B-Instruct in Q4_0. On the EVK's A53 cores Q4_0 reads
# prompts about 4x faster than Q4_K_M (no dotprod, so the K-quant kernels
# crawl). Measured Nov 30, 2026: 2.5-4 s per command once warm, about 25 s
# for the first command after a start while it reads the device list.
# MeatHandler reaches it at http://10.43.1.211:8080 (MH_LLM_URL).
set -euo pipefail

EVK="${EVK:-10.43.1.211:5555}"
SRC="${LLAMA_SRC:-$HOME/src/llama.cpp}"
MODEL_URL="https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/resolve/main/qwen2.5-1.5b-instruct-q4_0.gguf"
MODEL="$(basename "$MODEL_URL")"
CACHE="${CACHE:-$HOME/.cache/homevoice}"
DIR=/data/local/tmp/llm
ADB=(adb -s "$EVK")

start() {
  "${ADB[@]}" shell 'kill $(pidof llama-server) 2>/dev/null; true'
  # -t 4: all four A53 cores. -c 4096 leaves room for a long device list.
  # setsid + nohup keeps it running after this adb shell exits.
  "${ADB[@]}" shell "cd $DIR && setsid nohup ./llama-server -m $MODEL --host 0.0.0.0 --port 8080 \
      -t 4 -c 4096 --no-webui > server.log 2>&1 < /dev/null &"
  echo "Waiting for the model to load..."
  for _ in $(seq 60); do
    if curl -sf "http://${EVK%:*}:8080/health" >/dev/null; then
      echo "llama-server is up at http://${EVK%:*}:8080"
      return 0
    fi
    sleep 2
  done
  echo "Not up after 2 minutes. Log:"; "${ADB[@]}" shell "tail -20 $DIR/server.log"; return 1
}

case "${1:-all}" in
  stop) "${ADB[@]}" shell 'kill $(pidof llama-server) 2>/dev/null; true'; exit 0 ;;
  start) start; exit 0 ;;
  all) ;;
  *) echo "usage: $0 [all|start|stop]"; exit 1 ;;
esac

adb connect "$EVK" >/dev/null

# 1. Build, unless the prebuilt binary next to this script is there.
#    Static binary so nothing else needs pushing.
BIN="$(cd "$(dirname "$0")" && pwd)/bin/llama-server"
if [ ! -x "$BIN" ]; then
NDK="${ANDROID_NDK_HOME:-$(ls -d "$HOME"/Library/Android/sdk/ndk/* 2>/dev/null | sort -V | tail -1)}"
[ -d "$NDK" ] || { echo "No NDK found. Install one in Android Studio (SDK Manager > SDK Tools > NDK)."; exit 1; }
[ -d "$SRC" ] || git clone --depth 1 https://github.com/ggml-org/llama.cpp "$SRC"
cmake -S "$SRC" -B "$SRC/build-android" \
  -DCMAKE_TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-28 \
  -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF \
  -DLLAMA_CURL=OFF -DGGML_OPENMP=OFF -DGGML_NATIVE=OFF
cmake --build "$SRC/build-android" --target llama-server -j
BIN="$SRC/build-android/bin/llama-server"
fi

# 2. Model (about 1.1 GB, downloaded once).
mkdir -p "$CACHE"
[ -f "$CACHE/$MODEL" ] || curl -L --fail -o "$CACHE/$MODEL" "$MODEL_URL"

# 3. Push and start.
"${ADB[@]}" shell "mkdir -p $DIR"
"${ADB[@]}" push "$BIN" "$DIR/"
"${ADB[@]}" shell "chmod 755 $DIR/llama-server"
"${ADB[@]}" shell "[ -f $DIR/$MODEL ]" || "${ADB[@]}" push "$CACHE/$MODEL" "$DIR/"
start
