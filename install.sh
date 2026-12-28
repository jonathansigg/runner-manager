#!/usr/bin/env bash
# Installs Runner Manager for the current user (no sudo).
#   ./install.sh              build and install
#   ./install.sh --uninstall  remove again
set -euo pipefail

APP=runner-manager
BIN_DIR="${XDG_BIN_HOME:-$HOME/.local/bin}"
DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}"
ICON_DIR="$DATA_DIR/icons/hicolor/512x512/apps"
DESKTOP_DIR="$DATA_DIR/applications"
DESKTOP="$DESKTOP_DIR/$APP.desktop"

if [ "${1:-}" = "--uninstall" ]; then
  rm -fv "$BIN_DIR/$APP" "$ICON_DIR/$APP.png" "$DESKTOP"
  command -v update-desktop-database >/dev/null && update-desktop-database "$DESKTOP_DIR" 2>/dev/null || true
  echo "Uninstalled. Runner folders (~/actions-runner) were not touched."
  exit 0
elif [ $# -gt 0 ]; then
  echo "Usage: $0 [--uninstall]" >&2; exit 2
fi

cd "$(dirname "$(readlink -f "$0")")"
[ "$(uname -s)" = Linux ] || { echo "Linux only." >&2; exit 1; }

missing=0
if ! command -v cargo >/dev/null; then
  echo "MISSING: cargo (Rust). Arch: sudo pacman -S rust  or  https://rustup.rs" >&2; missing=1
fi
if ! command -v gh >/dev/null; then
  echo "MISSING: GitHub CLI. Arch: sudo pacman -S github-cli, then: gh auth login" >&2; missing=1
elif ! gh auth status >/dev/null 2>&1; then
  echo "WARNING: gh is not signed in. Run: gh auth login" >&2
fi
if ! { command -v ldconfig >/dev/null && ldconfig -p 2>/dev/null | grep -q 'libvulkan\.so'; } \
   && ! ls /usr/lib/libvulkan.so* /usr/lib64/libvulkan.so* /usr/lib/*/libvulkan.so* >/dev/null 2>&1; then
  echo "MISSING: Vulkan loader. Arch: sudo pacman -S vulkan-icd-loader plus your GPU driver (vulkan-radeon, vulkan-intel or nvidia-utils)" >&2; missing=1
fi
command -v systemctl >/dev/null || echo "WARNING: systemd not found; the 'at sign-in' start mode will not work." >&2
[ "$missing" -eq 0 ] || exit 1

cargo build --release
install -Dm755 "target/release/$APP" "$BIN_DIR/$APP"
install -Dm644 icons/icon.png "$ICON_DIR/$APP.png"
mkdir -p "$DESKTOP_DIR"
cat > "$DESKTOP" <<DESK
[Desktop Entry]
Type=Application
Name=Runner Manager
Comment=Manage self-hosted GitHub Actions runners
Exec=$BIN_DIR/$APP
Icon=$APP
Terminal=false
Categories=Development;Utility;
StartupWMClass=$APP
DESK
command -v update-desktop-database >/dev/null && update-desktop-database "$DESKTOP_DIR" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$DATA_DIR/icons/hicolor" 2>/dev/null || true

echo "Installed: $BIN_DIR/$APP (+ app menu entry)"
case ":$PATH:" in *":$BIN_DIR:"*) ;; *) echo "NOTE: $BIN_DIR is not in your PATH." ;; esac
