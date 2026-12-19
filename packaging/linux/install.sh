#!/bin/sh
# Installs TableRustin for the current user: the program in ~/.local/bin,
# plus a menu entry and an icon. Run it from the unpacked folder.
set -e
here=$(cd "$(dirname "$0")" && pwd)
bin="${XDG_BIN_HOME:-$HOME/.local/bin}"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
mkdir -p "$bin" "$data/applications" "$data/icons/hicolor/256x256/apps" "$data/icons/hicolor/512x512/apps"
install -m 755 "$here/tablerustin" "$bin/tablerustin"
install -m 644 "$here/tablerustin-256.png" "$data/icons/hicolor/256x256/apps/tablerustin.png"
install -m 644 "$here/tablerustin-512.png" "$data/icons/hicolor/512x512/apps/tablerustin.png"
sed "s|^Exec=tablerustin|Exec=$bin/tablerustin|" "$here/tablerustin.desktop" > "$data/applications/tablerustin.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$data/applications" >/dev/null 2>&1 || true
echo "Installed TableRustin to $bin/tablerustin. It is also in your applications menu."
