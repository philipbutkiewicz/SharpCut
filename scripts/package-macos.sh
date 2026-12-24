#!/bin/sh
# Builds SharpCut.app and a .dmg (Apple Silicon) with FFmpeg bundled, ad-hoc signed. FFmpeg comes
# from the build-ffmpeg-macos.sh prefix (SHARPCUT_FFMPEG_PREFIX, default target/ffmpeg) if there,
# else from Homebrew. With a video file, also runs an export with the bundled app and Homebrew hidden.
# Usage: scripts/package-macos.sh <output folder> [test video]
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$1"
OUT=$(cd "$1" && pwd)
TEST=${2:-}
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml")
COMMIT=$(git -C "$ROOT" rev-parse --short HEAD)
TARGET=${CARGO_TARGET_DIR:-$ROOT/target}
APP=$OUT/SharpCut.app
DMG=$OUT/SharpCut-$VERSION-macos-arm64.dmg
for tool in cargo python3 git sips iconutil codesign otool install_name_tool hdiutil; do
	command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 1; }
done
BREW=$(brew --prefix 2>/dev/null || echo /opt/homebrew)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

FFPREFIX=${SHARPCUT_FFMPEG_PREFIX:-$ROOT/target/ffmpeg}
if [ -f "$FFPREFIX/lib/pkgconfig/libavcodec.pc" ]; then
	# The prebuilt ONNX Runtime needs 13.4.
	export PKG_CONFIG_PATH="$FFPREFIX/lib/pkgconfig" MACOSX_DEPLOYMENT_TARGET=13.4
elif [ -n "${SHARPCUT_FFMPEG_PREFIX:-}" ]; then
	echo "no FFmpeg in $SHARPCUT_FFMPEG_PREFIX" >&2
	exit 1
else
	command -v brew >/dev/null || { echo "no FFmpeg: set SHARPCUT_FFMPEG_PREFIX (scripts/build-ffmpeg-macos.sh) or install Homebrew ffmpeg" >&2; exit 1; }
	FFPREFIX=
	echo "bundling Homebrew FFmpeg"
fi

cargo build --release -p sharpcut-app --manifest-path "$ROOT/Cargo.toml"

rm -rf "$APP" "$DMG"
RES=$APP/Contents/Resources
mkdir -p "$APP/Contents/MacOS" "$RES/licenses" "$WORK/icon.iconset"
cp "$TARGET/release/sharpcut-app" "$APP/Contents/MacOS/SharpCut"

for size in 16 32 128 256 512; do
	sips -z $size $size "$ROOT/crates/sharpcut-app/assets/icon.png" --out "$WORK/icon.iconset/icon_${size}x$size.png" >/dev/null
done
for size in 16 128 256; do
	cp "$WORK/icon.iconset/icon_$((size * 2))x$((size * 2)).png" "$WORK/icon.iconset/icon_${size}x$size@2x.png" 2>/dev/null ||
		sips -z $((size * 2)) $((size * 2)) "$ROOT/crates/sharpcut-app/assets/icon.png" --out "$WORK/icon.iconset/icon_${size}x$size@2x.png" >/dev/null
done
iconutil -c icns "$WORK/icon.iconset" -o "$RES/SharpCut.icns"

python3 -I "$ROOT/scripts/bundle-dylibs.py" "$APP" "$RES/licenses" ${FFPREFIX:+"$FFPREFIX"}
# The licence list reads `cargo metadata --offline`, which wants dev-dependencies too: a build does not fetch them.
cargo fetch --manifest-path "$ROOT/Cargo.toml" --target aarch64-apple-darwin
python3 -I "$ROOT/scripts/third-party-licenses.py" aarch64-apple-darwin "$RES/licenses/RUST-CRATES.txt"
cp "$ROOT/LICENSE" "$RES/licenses/LICENSE.txt"
cp "$ROOT/NOTICE" "$RES/licenses/NOTICE.txt"
cp "$ROOT/docs/THIRD_PARTY.md" "$RES/licenses/"
sed "s/@VERSION@/$VERSION/;s/@COMMIT@/$COMMIT/" "$ROOT/packaging/SOURCE.txt" >"$RES/licenses/SOURCE.txt"

# The bundled libraries set the oldest macOS the app runs on.
MINOS=$(for f in "$APP"/Contents/MacOS/* "$APP"/Contents/Frameworks/*; do otool -l "$f" | awk '$1 == "minos" {print $2}'; done | sort -t. -k1,1n -k2,2n | tail -1)
sed "s/@VERSION@/$VERSION/;s/@MINOS@/$MINOS/" "$ROOT/packaging/macos/Info.plist" >"$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist" >/dev/null

for f in "$APP"/Contents/Frameworks/*; do codesign --force -s - "$f"; done
codesign --force -s - "$APP"
codesign --verify --deep --strict "$APP"

for f in "$APP"/Contents/MacOS/* "$APP"/Contents/Frameworks/*; do
	if { otool -L "$f" | tail -n +2; otool -l "$f" | grep -A2 LC_RPATH; } | grep -E "$BREW|/opt/homebrew|/usr/local"; then
		echo "$f still refers to Homebrew" >&2
		exit 1
	fi
done

mkdir "$WORK/dmg"
cp -R "$APP" "$WORK/dmg/"
ln -s /Applications "$WORK/dmg/Applications"
hdiutil create -quiet -volname SharpCut -srcfolder "$WORK/dmg" -format UDZO "$DMG"

if [ -n "$TEST" ]; then
	mkdir "$WORK/mnt" "$WORK/home" "$WORK/run" "$WORK/export"
	hdiutil attach -quiet -nobrowse -readonly -mountpoint "$WORK/mnt" "$DMG"
	cp -R "$WORK/mnt/SharpCut.app" "$WORK/run/"
	hdiutil detach -quiet "$WORK/mnt"
	cp "$TEST" "$WORK/export/input.${TEST##*.}"
	sandbox-exec -p "(version 1)(allow default)(deny file-read* (subpath \"$BREW\") (subpath \"/opt/homebrew\") (subpath \"/usr/local\"))" \
		/usr/bin/env -i HOME="$WORK/home" PATH=/usr/bin:/bin \
		"$WORK/run/SharpCut.app/Contents/MacOS/SharpCut" --export-smoke "$WORK/export/out" "$WORK/export/input.${TEST##*.}"
	ls -l "$WORK/export/out"
fi

echo "ad-hoc signed, not notarized (no Developer ID): Gatekeeper blocks a downloaded copy until allowed."
echo "needs macOS $MINOS or later"
du -sh "$APP" "$DMG"
