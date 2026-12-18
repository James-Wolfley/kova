#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_SRC="$ROOT/target/release/kova"
BIN_DST="$HOME/.local/bin/kova"
DESKTOP_DST="$HOME/.local/share/applications/kova.desktop"

if [[ ! -x "$BIN_SRC" ]]; then
    echo "Building release binary..."
    "$ROOT/scripts/cargo" build --release -p kova-app
fi

mkdir -p "$(dirname "$BIN_DST")" "$(dirname "$DESKTOP_DST")"

# Atomic binary swap so a running binary isn't truncated in place.
cp "$BIN_SRC" "$BIN_DST.new"
chmod 0755 "$BIN_DST.new"
mv -f "$BIN_DST.new" "$BIN_DST"
install -Dm644 "$ROOT/crates/kova-app/assets/kova.svg" "$HOME/.local/share/icons/hicolor/scalable/apps/dev.kova.app.svg"

cat > "$DESKTOP_DST" <<EOF
[Desktop Entry]
Type=Application
Name=Kova
Comment=Always-on voice assistant and OpenCode orchestrator
Exec=$BIN_DST
Icon=dev.kova.app
Terminal=false
Categories=Utility;Audio;Development;
StartupWMClass=dev.kova.app
EOF

echo "Installed Kova binary: $BIN_DST"
echo "Installed desktop entry: $DESKTOP_DST"
"$BIN_DST" tts install-skill
