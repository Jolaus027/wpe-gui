#!/usr/bin/env bash
# Remove what ./install.sh installed, and the autostart entry. Settings and caches are kept.
set -euo pipefail

if pgrep -x wpe-gui >/dev/null; then
    echo "wpe-gui is running: quit it from the tray icon first." >&2
    exit 1
fi
rm -f "$HOME/.local/bin/wpe-gui" \
    "$HOME/.local/share/icons/hicolor/scalable/apps/wpe-gui.svg" \
    "$HOME/.local/share/applications/wpe-gui.desktop" \
    "$HOME/.config/autostart/wpe-gui.desktop"
command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true
echo "Removed. Settings are still in ~/.config/wpe-gui, caches in ~/.cache/wpe-gui, the log in ~/.local/state/wpe-gui."
