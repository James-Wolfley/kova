#!/usr/bin/env bash
set -euo pipefail
source "$(dirname -- "${BASH_SOURCE[0]}")/cross/base.sh"
cd "$CROSS_ROOT"
[[ ${CROSS_BACKEND:-vulkan} == vulkan ]] || { echo 'Only Vulkan is supported' >&2; exit 2; }
cross_prepare
source scripts/cross/vulkan.sh
cross_build
if [[ -f scripts/cross/package.py ]]; then
    python3 scripts/cross/package.py --bin "$CROSS_BIN" \
        --dll-dir "$CROSS_DLL_DIR" --out "$CARGO_TARGET_DIR/packages"
fi
