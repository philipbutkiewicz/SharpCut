#!/bin/sh
# Registers an installed SharpCut with the desktop: the .sharpcut file type, the menu entry and the icon.
# Usage: install.sh <prefix>   (default ~/.local)
# The program must already be installed as <prefix>/bin/sharpcut; this script does not copy it.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "${1:-$HOME/.local}"
PREFIX=$(cd "${1:-$HOME/.local}" && pwd)
# The path goes into the Exec line and the sed replacement.
case $PREFIX in
*[!A-Za-z0-9._/+-]*) echo "prefix $PREFIX has characters not allowed in it (use letters, digits and . _ / + -)" >&2; exit 1 ;;
esac
SHARE=$PREFIX/share
ICON=${SHARPCUT_ICON:-$HERE/../../crates/sharpcut-app/assets/icon.png}

mkdir -p "$SHARE/mime/packages" "$SHARE/applications" "$SHARE/icons/hicolor/512x512/apps"
install -m 644 "$HERE/co.conflagrate.sharpcut.xml" "$SHARE/mime/packages/"
install -m 644 "$ICON" "$SHARE/icons/hicolor/512x512/apps/co.conflagrate.sharpcut.png"
# A full path, so the entry works where <prefix>/bin is not on the session's PATH.
sed "s|^Exec=sharpcut|Exec=$PREFIX/bin/sharpcut|" "$HERE/co.conflagrate.sharpcut.desktop" >"$SHARE/applications/co.conflagrate.sharpcut.desktop"
chmod 644 "$SHARE/applications/co.conflagrate.sharpcut.desktop"

# Each is optional: a desktop without the tool picks the files up at the next login.
if command -v update-mime-database >/dev/null; then update-mime-database "$SHARE/mime"; fi
if command -v update-desktop-database >/dev/null; then update-desktop-database "$SHARE/applications"; fi
if command -v gtk-update-icon-cache >/dev/null; then gtk-update-icon-cache -q -t -f "$SHARE/icons/hicolor" || true; fi
