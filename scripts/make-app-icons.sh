#!/usr/bin/env bash
# Builds target/app-icons/AppIcon.icns (macOS: needs sips and iconutil) and AppIcon.ico
# from crates/sharpcut-app/assets. Packaging itself is a later plan.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
src="$root/crates/sharpcut-app/assets"
out="$root/target/app-icons"
set=$out/AppIcon.iconset
rm -rf "$out"; mkdir -p "$set"
cp "$src/icon.ico" "$out/AppIcon.ico"
if command -v iconutil >/dev/null && command -v sips >/dev/null; then
    for s in 16 32 128 256 512; do
        sips -z $s $s "$src/icon.png" --out "$set/icon_${s}x${s}.png" >/dev/null
        sips -z $((s * 2)) $((s * 2)) "$src/icon.png" --out "$set/icon_${s}x${s}@2x.png" >/dev/null
    done
    iconutil -c icns "$set" -o "$out/AppIcon.icns"
fi
echo "wrote $out"
