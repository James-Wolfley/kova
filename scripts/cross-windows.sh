#!/usr/bin/env bash
set -euo pipefail
source "$(dirname -- "${BASH_SOURCE[0]}")/cross/base.sh"
cd "$CROSS_ROOT"
[[ ${CROSS_BACKEND:-vulkan} == vulkan ]] || { echo 'Only Vulkan is supported' >&2; exit 2; }
cross_prepare
source scripts/cross/vulkan.sh
cross_build
./scripts/cargo build --release --locked --target "$CROSS_TARGET" \
    --manifest-path scripts/cross/stub/Cargo.toml || exit 1
stub="$CARGO_TARGET_DIR/$CROSS_TARGET/release/kova-setup.exe"
llvm-readobj --file-headers "$stub" | grep -F 'Machine: IMAGE_FILE_MACHINE_AMD64' || exit 1
if [[ -f scripts/cross/package.py ]]; then
    python3 scripts/cross/package.py --bin "$CROSS_BIN" \
        --dll-dir "$CROSS_DLL_DIR" --stub "$stub" \
        --out "$CARGO_TARGET_DIR/packages"
fi
