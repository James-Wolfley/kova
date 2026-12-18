#!/usr/bin/env bash
set -euo pipefail

# Builds Kova's optional native Vulkan Tier-3 TTS sidecar engines:
#   1. s2              (Fish Audio S2 Pro 4.6B Dual-AR, rodrigomatta/s2.cpp)
#   2. qwen-tts-server (Qwen3-TTS 1.7B 12Hz, ServeurpersoCom/qwentts.cpp)
#
# Installs executables (and any shared GGML libs) into ~/.local/share/kova/bin/.
# Parallelism is capped at 12 jobs so desktop responsiveness stays smooth.

BIN_DIR="${KOVA_BIN_DIR:-$HOME/.local/share/kova/bin}"
SRC_DIR="${KOVA_ENGINE_SRC_DIR:-$HOME/.cache/kova/tts-engines-src}"
JOBS="${CMAKE_BUILD_PARALLEL_LEVEL:-12}"

mkdir -p "$BIN_DIR" "$SRC_DIR"

build_s2() {
    echo "==> Building Fish Audio S2 Pro engine (s2.cpp, Vulkan) ..."
    local dir="$SRC_DIR/s2.cpp"
    if [[ ! -d "$dir/.git" ]]; then
        git clone --depth 1 --recurse-submodules --shallow-submodules \
            https://github.com/rodrigomatta/s2.cpp.git "$dir"
    else
        git -C "$dir" pull --ff-only || true
        git -C "$dir" submodule update --init --recursive
    fi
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

build_qwen() {
    echo "==> Building Qwen3-TTS engine (qwentts.cpp, Vulkan) ..."
    local dir="$SRC_DIR/qwentts.cpp"
    if [[ ! -d "$dir/.git" ]]; then
        git clone --depth 1 --recurse-submodules --shallow-submodules \
            https://github.com/ServeurpersoCom/qwentts.cpp.git "$dir"
    else
        git -C "$dir" pull --ff-only || true
        git -C "$dir" submodule update --init --recursive
    fi
    cmake -S "$dir" -B "$dir/build" \
        -DCMAKE_BUILD_TYPE=Release \
        -DGGML_VULKAN=ON \
        -DBUILD_SHARED_LIBS=OFF
    cmake --build "$dir/build" --target tts-server --parallel "$JOBS"
    install -Dm755 "$dir/build/tts-server" "$BIN_DIR/qwen-tts-server"
    find "$dir/build" -maxdepth 4 -name "libggml*.so*" -exec cp -P {} "$BIN_DIR/" \; 2>/dev/null || true
    echo "[ok] Installed $BIN_DIR/qwen-tts-server"
}

case "${1:-all}" in
    s2|fish)
        build_s2
        ;;
    qwen|qwen3)
        build_qwen
        ;;
    all)
        build_s2
        build_qwen
        ;;
    *)
        echo "Usage: $0 [all|s2|qwen]"
        exit 1
        ;;
esac

echo "Native Vulkan TTS engines ready in $BIN_DIR"
