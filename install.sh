#!/usr/bin/env bash
# Build wpe-gui and install it for the current user (no root needed). Undo with ./uninstall.sh.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
bin="$HOME/.local/bin/wpe-gui"
icon="$HOME/.local/share/icons/hicolor/scalable/apps/wpe-gui.svg"
apps="$HOME/.local/share/applications/wpe-gui.desktop"

echo "Building (release)…"
(cd "$here" && cargo build --release --locked)

mkdir -p "$(dirname "$bin")" "$(dirname "$icon")" "$(dirname "$apps")"
# Replacing the file this way also works while the old version is running.
install -m755 "${CARGO_TARGET_DIR:-$here/target}/release/wpe-gui" "$bin.new" && mv -f "$bin.new" "$bin"
install -m644 "$here/ui/icons/app.svg" "$icon"
cat > "$apps" <<EOF
[Desktop Entry]
Type=Application
Name=Wallpaper Engine (Linux)
Comment=Pick and apply Steam Workshop wallpapers with linux-wallpaperengine
Exec=$bin
Icon=wpe-gui
Terminal=false
Categories=Utility;Settings;
StartupWMClass=wpe-gui
EOF
command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true

echo "Installed $bin. Open \"Wallpaper Engine (Linux)\" from the app menu."
if pgrep -x wpe-gui >/dev/null; then
    echo "An older wpe-gui is still running: quit it from the tray icon, then start it again."
fi
command -v linux-wallpaperengine >/dev/null || [ -x "$HOME/.local/opt/linux-wallpaperengine/bin/linux-wallpaperengine" ] \
    || echo "Note: linux-wallpaperengine was not found; install it to be able to apply wallpapers."
