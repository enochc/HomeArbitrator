#!/usr/bin/env bash
# Configure and build the local LLM runtime (llama.cpp's llama-server and
# llama-bench) and fetch the model the voice path uses.
#
#   scripts/llm-build.sh evk         # cross-build for the NXP EVK (Android arm64)
#                                    # into homevoice/evk/bin/
#   scripts/llm-build.sh host        # build for this machine into build/llm/bin/;
#                                    # run it on the Pi 5, where the model lives
#   scripts/llm-build.sh model       # download the model to the cache
#   scripts/llm-build.sh serve-host  # run llama-server here with the EVK's flags
#   scripts/llm-build.sh bench-host  # llama-bench on this machine
#   scripts/llm-build.sh all         # evk + model, then install on the EVK
#                                    # with homevoice/evk/llm-setup.sh
#
# Add --force to rebuild binaries that already exist.
#
# The EVK runs Android on Cortex-A53 cores, which lack the dotprod
# instructions, so the build targets plain armv8-a and the model is Q4_0: the
# K-quants are about 4x slower there. The server flags below match what the
# HomeVoice LLM app (homevoice/evk) passes: 4 threads, 4096 context, no web UI,
# and the port in LLM_PORT.
#
# A host build is for working on the Arbitrator voice path without the EVK:
# point the voice LLM URL at http://127.0.0.1:$LLM_PORT while serve-host runs.
#
# Settings (environment, defaults shown):
#   LLAMA_SRC=$HOME/src/llama.cpp   where llama.cpp is cloned
#   LLAMA_REF=b13250                llama.cpp release tag to build
#   ANDROID_NDK_HOME=<newest NDK under the Android SDK>
#   ANDROID_PLATFORM=android-28
#   CACHE=$HOME/.cache/homevoice    where the model is kept
#   MODEL_URL=<Qwen2.5-1.5B-Instruct Q4_0 GGUF on Hugging Face>
#   LLM_PORT THREADS=4 CTX=4096     for serve-host (LLM_PORT has no default;
#                                   set it in the repo's .env, which is gitignored)
#
# Needs git, cmake and a C++ compiler; the evk target also needs the Android
# NDK (Android Studio > SDK Manager > SDK Tools > NDK).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# Local settings (real ports and addresses) live in the gitignored .env.
if [ -f "$ROOT/.env" ]; then set -a; . "$ROOT/.env"; set +a; fi
LLAMA_SRC="${LLAMA_SRC:-$HOME/src/llama.cpp}"
LLAMA_REF="${LLAMA_REF:-b13250}"
ANDROID_PLATFORM="${ANDROID_PLATFORM:-android-28}"
CACHE="${CACHE:-$HOME/.cache/homevoice}"
MODEL_URL="${MODEL_URL:-https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/resolve/main/qwen2.5-1.5b-instruct-q4_0.gguf}"
MODEL="$CACHE/$(basename "$MODEL_URL")"
PORT="${LLM_PORT:-}"
THREADS="${THREADS:-4}"
CTX="${CTX:-4096}"
EVK_BIN="$ROOT/homevoice/evk/bin"
HOST_BIN="$ROOT/build/llm/bin"
TARGETS=(llama-server llama-bench)

FORCE=0
ARGS=()
for a in "$@"; do
  case "$a" in
    --force) FORCE=1 ;;
    *) ARGS+=("$a") ;;
  esac
done
CMD="${ARGS[0]:-evk}"

jobs() { getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4; }

have_all() {
  local dir="$1"
  for t in "${TARGETS[@]}"; do [ -x "$dir/$t" ] || return 1; done
}

# Clone llama.cpp if needed and check out the pinned tag.
source_tree() {
  if [ ! -d "$LLAMA_SRC/.git" ]; then
    git clone --filter=blob:none https://github.com/ggml-org/llama.cpp "$LLAMA_SRC"
  fi
  if [ "$(git -C "$LLAMA_SRC" describe --tags --exact-match 2>/dev/null || true)" != "$LLAMA_REF" ]; then
    git -C "$LLAMA_SRC" fetch --depth 1 origin tag "$LLAMA_REF"
    git -C "$LLAMA_SRC" -c advice.detachedHead=false checkout "$LLAMA_REF"
  fi
}

# Options shared by both builds: static, no HTTPS client (the model is a local
# file), no OpenMP (Android's libomp is not on the EVK), and no web UI (the
# server runs with --no-webui, and fetching the prebuilt UI needs Hugging Face).
COMMON=(
  -DCMAKE_BUILD_TYPE=Release
  -DBUILD_SHARED_LIBS=OFF
  -DLLAMA_OPENSSL=OFF
  -DGGML_OPENMP=OFF
  -DLLAMA_BUILD_TESTS=OFF
  -DLLAMA_BUILD_EXAMPLES=OFF
  -DLLAMA_USE_PREBUILT_UI=OFF
)

find_ndk() {
  local ndk="${ANDROID_NDK_HOME:-}"
  if [ -z "$ndk" ]; then
    ndk="$(ls -d "$HOME"/Library/Android/sdk/ndk/* "$HOME"/Android/Sdk/ndk/* 2>/dev/null | sort -V | tail -1 || true)"
  fi
  [ -d "$ndk" ] || { echo "No Android NDK found. Install one in Android Studio (SDK Manager > SDK Tools > NDK) or set ANDROID_NDK_HOME." >&2; exit 1; }
  echo "$ndk"
}

build_evk() {
  if [ "$FORCE" = 0 ] && have_all "$EVK_BIN"; then
    echo "EVK binaries already in $EVK_BIN (use --force to rebuild)."
    return 0
  fi
  local ndk; ndk="$(find_ndk)"
  source_tree
  local out="$LLAMA_SRC/build-android"
  cmake -S "$LLAMA_SRC" -B "$out" "${COMMON[@]}" \
    -DCMAKE_TOOLCHAIN_FILE="$ndk/build/cmake/android.toolchain.cmake" \
    -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM="$ANDROID_PLATFORM" \
    -DGGML_NATIVE=OFF -DGGML_CPU_ARM_ARCH=armv8-a
  cmake --build "$out" --target "${TARGETS[@]}" -j "$(jobs)"
  mkdir -p "$EVK_BIN"
  local strip; strip="$(ls "$ndk"/toolchains/llvm/prebuilt/*/bin/llvm-strip | head -1)"
  for t in "${TARGETS[@]}"; do
    "$strip" -o "$EVK_BIN/$t" "$out/bin/$t"
  done
  echo "Built llama.cpp $LLAMA_REF for the EVK:"
  ls -l "$EVK_BIN"
}

build_host() {
  if [ "$FORCE" = 0 ] && have_all "$HOST_BIN"; then
    echo "Host binaries already in $HOST_BIN (use --force to rebuild)."
    return 0
  fi
  source_tree
  local out="$LLAMA_SRC/build-host"
  # GGML_NATIVE stays on here: the binary only runs on the machine that built it.
  cmake -S "$LLAMA_SRC" -B "$out" "${COMMON[@]}"
  cmake --build "$out" --target "${TARGETS[@]}" -j "$(jobs)"
  mkdir -p "$HOST_BIN"
  for t in "${TARGETS[@]}"; do
    cp "$out/bin/$t" "$HOST_BIN/$t"
  done
  echo "Built llama.cpp $LLAMA_REF for this machine:"
  ls -l "$HOST_BIN"
}

fetch_model() {
  if [ -s "$MODEL" ]; then
    echo "Model already at $MODEL"
    return 0
  fi
  mkdir -p "$CACHE"
  curl -L --fail -o "$MODEL.part" "$MODEL_URL"
  mv "$MODEL.part" "$MODEL"
  echo "Model saved to $MODEL"
  if command -v shasum >/dev/null; then shasum -a 256 "$MODEL"; elif command -v sha256sum >/dev/null; then sha256sum "$MODEL"; fi
}

serve_host() {
  build_host
  fetch_model
  [ -n "$PORT" ] || { echo "Set LLM_PORT in .env (see .env.example)." >&2; exit 1; }
  echo "llama-server on http://127.0.0.1:$PORT (Ctrl-C to stop)"
  exec "$HOST_BIN/llama-server" -m "$MODEL" --host 127.0.0.1 --port "$PORT" \
    -t "$THREADS" -c "$CTX" --no-webui
}

bench_host() {
  build_host
  fetch_model
  exec "$HOST_BIN/llama-bench" -m "$MODEL" -t "$THREADS"
}

case "$CMD" in
  evk) build_evk ;;
  host) build_host ;;
  model) fetch_model ;;
  serve-host) serve_host ;;
  bench-host) bench_host ;;
  all)
    build_evk
    fetch_model
    # llm-setup.sh packs evk/bin/llama-server into the HomeVoice LLM app,
    # pushes the model from the same cache and starts it.
    CACHE="$CACHE" "$ROOT/homevoice/evk/llm-setup.sh" install
    ;;
  *)
    sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'
    exit 1
    ;;
esac
