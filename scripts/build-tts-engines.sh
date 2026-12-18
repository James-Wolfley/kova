#!/usr/bin/env bash
set -euo pipefail

# Builds the optional Fish Audio S2 Pro Vulkan helper (rodrigomatta/s2.cpp).
#
# Installs s2 (and any shared GGML libs) into ~/.local/share/kova/bin/.
# Parallelism is capped at 12 jobs so desktop responsiveness stays smooth.

BIN_DIR="${KOVA_BIN_DIR:-$HOME/.local/share/kova/bin}"
SRC_DIR="${KOVA_ENGINE_SRC_DIR:-$HOME/.cache/kova/tts-engines-src}"
JOBS="${CMAKE_BUILD_PARALLEL_LEVEL:-12}"
revision=2c33261938da1a41d713768b1b391b4d368d7d2c
if [[ ${1:-} != s2 && ${1:-} != fish ]] || [[ ${2:-} != --accept-fish-license || $# != 2 ]]; then
    echo "Review https://github.com/rodrigomatta/s2.cpp/blob/$revision/LICENSE.md" >&2
    echo "Usage: $0 s2 --accept-fish-license" >&2
    exit 2
fi

mkdir -p "$BIN_DIR" "$SRC_DIR"

build_s2() {
    echo "==> Building Fish Audio S2 Pro engine (s2.cpp, Vulkan) ..."
    local dir="$SRC_DIR/s2-$revision"
    git init -q "$dir"
    git -C "$dir" fetch --depth 1 https://github.com/rodrigomatta/s2.cpp.git "$revision"
    git -C "$dir" checkout --detach "$revision"
    git -C "$dir" submodule update --init --recursive
    git -C "$dir" diff --quiet HEAD || { echo "Modified helper sources" >&2; exit 1; }
    cmake -S "$dir" -B "$dir/build" \
        -DCMAKE_BUILD_TYPE=Release \
        -DS2_VULKAN=ON \
        -DBUILD_SHARED_LIBS=OFF
    cmake --build "$dir/build" --target s2 --parallel "$JOBS"
    install -Dm755 "$dir/build/s2" "$BIN_DIR/s2"
    # Copy any shared libraries if ggml built shared libs despite BUILD_SHARED_LIBS=OFF.
    find "$dir/build" -maxdepth 4 -name "libggml*.so*" -exec cp -P {} "$BIN_DIR/" \; 2>/dev/null || true
    echo "[ok] Installed $BIN_DIR/s2"
}

build_s2

echo "Native Vulkan TTS engine ready in $BIN_DIR"
