#!/usr/bin/env bash
# Source from bash with set -euo pipefail. No downloads until cross_prepare.
CROSS_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
export CROSS_ROOT CROSS_TARGET=x86_64-pc-windows-msvc
CROSS_TOOLS="$(realpath -m "${CROSS_TOOLS:-$CROSS_ROOT/target/cross-tools}")"
CARGO_TARGET_DIR="$(realpath -m "${CARGO_TARGET_DIR:-$CROSS_ROOT/target}")"
export CROSS_TOOLS CARGO_TARGET_DIR
export CROSS_BIN="$CARGO_TARGET_DIR/$CROSS_TARGET/release"
export CROSS_BACKEND="${CROSS_BACKEND:-cpu}"
export CARGO_BUILD_JOBS=4 CMAKE_BUILD_PARALLEL_LEVEL=4
export RUSTUP_HOME="$CROSS_ROOT/.toolchain/rustup" CARGO_HOME="$CROSS_ROOT/.toolchain/cargo"
export PATH="$CARGO_HOME/bin:$CROSS_TOOLS/bin:$PATH"

CROSS_SHERPA=sherpa-onnx-v2.0.3-win-x64-shared-MD-Release-lib
export CROSS_DLL_DIR="${KOVA_REVIEWED_LIB_DIR:-$CROSS_TOOLS/$CROSS_SHERPA/lib}"
export SHERPA_ONNX_LIB_DIR="$CROSS_DLL_DIR" ORT_LIB_PATH="$CROSS_DLL_DIR" ORT_PREFER_DYNAMIC_LINK=1

# clang-cl and lld-link use semicolon-separated Windows search paths on Linux.
export CROSS_XWIN="$CROSS_TOOLS/xwin"
export INCLUDE="$CROSS_XWIN/crt/include;$CROSS_XWIN/sdk/include/ucrt;$CROSS_XWIN/sdk/include/shared;$CROSS_XWIN/sdk/include/um;$CROSS_XWIN/sdk/include/winrt"
export LIB="$CROSS_XWIN/crt/lib/x86_64;$CROSS_XWIN/sdk/lib/ucrt/x86_64;$CROSS_XWIN/sdk/lib/um/x86_64"
export CC_x86_64_pc_windows_msvc=clang-cl CXX_x86_64_pc_windows_msvc=clang-cl
export AR_x86_64_pc_windows_msvc=llvm-lib CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=lld-link

cross_fetch() {
    local url=$1 digest=$2 file="$CROSS_TOOLS/${1##*/}"
    if [[ ! -f $file ]]; then
        curl --fail --location --retry 3 --show-error --silent "$url" -o "$file.part"
        printf '%s  %s\n' "$digest" "$file.part" | sha256sum --check --quiet
        mv "$file.part" "$file"
    fi
    printf '%s  %s\n' "$digest" "$file" | sha256sum --check --quiet
}

cross_prepare() (
    cd "$CROSS_ROOT"
    mkdir -p "$CROSS_TOOLS/bin"
    exec 9>"$CROSS_TOOLS/.setup.lock"
    flock 9
    for tool in clang-cl llvm-lib lld-link llvm-readobj; do
        command -v "$tool" >/dev/null || { echo "Missing tool: $tool" >&2; exit 1; }
    done
    if [[ ! -f $CROSS_XWIN/.complete ]]; then
        if [[ ${XWIN_ACCEPT_LICENSE:-} != 1 ]]; then
            echo "Review https://go.microsoft.com/fwlink/?LinkId=2086102 and set XWIN_ACCEPT_LICENSE=1 only if you accept Microsoft's terms." >&2
            exit 1
        fi
        local xwin=xwin-0.10.0-x86_64-unknown-linux-musl
        cross_fetch "https://github.com/Jake-Shadle/xwin/releases/download/0.10.0/$xwin.tar.gz" \
            d870eb4b2f390878af6da1ccd3cf321d22fcb72720984853b4be732ae597fc88
        tar xzf "$CROSS_TOOLS/$xwin.tar.gz" -C "$CROSS_TOOLS/bin" --strip-components=1 "$xwin/xwin"
        RAYON_NUM_THREADS=4 "$CROSS_TOOLS/bin/xwin" --accept-license \
            --cache-dir "$CROSS_TOOLS/xwin-cache" --http-retry 3 --arch x86_64 \
            --crt-version 14.44.17.14 --sdk-version 10.0.26100 splat --output "$CROSS_XWIN"
        touch "$CROSS_XWIN/.complete"
    fi
    if ! "$CARGO_HOME/bin/rustup" target list --installed | grep -Fxq "$CROSS_TARGET"; then
        "$CARGO_HOME/bin/rustup" target add "$CROSS_TARGET"
    fi
    if [[ -n ${KOVA_REVIEWED_LIB_DIR:-} ]]; then
        [[ -d $CROSS_DLL_DIR ]] || exit 1
        exit 0
    fi
    cross_fetch "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.3/$CROSS_SHERPA.tar.bz2" \
        4c5f21e6c72ae45cb66138bfe953f573413461a2d45553baf7843f3bec1db288
    # Never rewrite DLLs while another backend is linking or packaging them.
    local stage
    stage=$(mktemp -d "$CROSS_TOOLS/.sherpa.XXXXXXXX")
    trap 'rm -rf -- "$stage"' EXIT
    tar xjf "$CROSS_TOOLS/$CROSS_SHERPA.tar.bz2" -C "$stage"
    if [[ -d $CROSS_DLL_DIR ]]; then
        diff -qr "$stage/$CROSS_SHERPA/lib" "$CROSS_DLL_DIR"
    else
        mv -T "$stage/$CROSS_SHERPA" "$CROSS_TOOLS/$CROSS_SHERPA"
    fi
)

cross_build() (
    cd "$CROSS_ROOT"
    ./scripts/cargo build --release --locked --target "$CROSS_TARGET" -p kova-app \
        --no-default-features --features "ui,windows-voice${1:+,$1}" || exit 1
    llvm-readobj --file-headers "$CROSS_BIN/kova.exe" | grep -F 'Machine: IMAGE_FILE_MACHINE_AMD64' || exit 1
    echo "Built $CROSS_BIN/kova.exe"
)
