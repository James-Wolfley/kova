#!/usr/bin/env bash
set -euo pipefail
source "$(dirname -- "${BASH_SOURCE[0]}")/cross/base.sh"
cd "$CROSS_ROOT"
case "$CROSS_BACKEND" in
    cpu|vulkan|cuda) ;;
    *) echo "CROSS_BACKEND must be cpu, vulkan or cuda" >&2; exit 2 ;;
esac
cross_prepare
CROSS_FEATURES=
if [[ $CROSS_BACKEND != cpu ]]; then
    source "scripts/cross/$CROSS_BACKEND.sh"
fi
cross_build "$CROSS_FEATURES"
if [[ -f scripts/cross/package.py ]]; then
    python3 scripts/cross/package.py --backend "$CROSS_BACKEND" --bin "$CROSS_BIN" \
        --dll-dir "$CROSS_DLL_DIR" --out "$CARGO_TARGET_DIR/packages"
fi
