#!/bin/sh
# Builds the Linux packages of SharpCut with FFmpeg and its libraries bundled:
#   SharpCut-<version>-linux-<arch>.AppImage
#   sharpcut_<version>~<distribution><release>_<arch>.deb
# <arch> is that of the build machine: x86_64 or arm64, for the .deb amd64 or arm64.
# Needs a Debian or Ubuntu system; packaging/linux/Dockerfile has every package. The glibc of the
# build system is the oldest the result runs on: build the AppImage on the oldest release supported,
# and one .deb on each release it is for (its Depends are those of the build system).
# Usage: scripts/package-linux.sh <output folder> [test video]
# With a video file, also runs an export with each package's unpacked program, from an empty environment.
# SHARPCUT_LINUX_FORMATS: "appimage deb" (default), "appimage" or "deb".
# SHARPCUT_FFMPEG_PREFIX: the FFmpeg to bundle (default /usr/local, as built by the Dockerfile).
# SHARPCUT_APPIMAGETOOL: appimagetool from a release you checked (default: on PATH; the Dockerfile
# installs a pinned one).
# SHARPCUT_APPIMAGE_RUNTIME: the AppImage runtime named in packaging/linux/appimage-runtime/SOURCES.txt
# (default: where the Dockerfile puts it).
# SHARPCUT_COMMIT: commit named in SOURCE.txt, for a source tree without Git. Without either it is "unknown",
# and the packages should not be published.
set -eu
umask 022
ROOT=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$1"
OUT=$(cd "$1" && pwd)
TEST=${2:-}
FORMATS=${SHARPCUT_LINUX_FORMATS:-appimage deb}
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml")
COMMIT=${SHARPCUT_COMMIT:-}
if [ -z "$COMMIT" ]; then
	# Without .git it is a source copy. A checkout that Git cannot read stops the build.
	if [ -e "$ROOT/.git" ]; then
		COMMIT=$(git -C "$ROOT" rev-parse --short HEAD) ||
			{ echo "no Git commit for SOURCE.txt: set SHARPCUT_COMMIT" >&2; exit 1; }
	else
		COMMIT=unknown
		echo "no Git commit for SOURCE.txt (set SHARPCUT_COMMIT): do not publish these packages" >&2
	fi
fi
TARGET=${CARGO_TARGET_DIR:-$ROOT/target}
ARCH=$(uname -m)
case $ARCH in
aarch64) NAME_ARCH=arm64 ;;
*) NAME_ARCH=$ARCH ;;
esac

need() {
	for tool in "$@"; do
		command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 1; }
	done
}
need cargo python3 ldd patchelf objdump strip sha256sum dpkg dpkg-query
APPIMAGE=
DEB=
for format in $FORMATS; do
	case $format in
	appimage)
		TOOL=${SHARPCUT_APPIMAGETOOL:-$(command -v appimagetool || true)}
		[ -n "$TOOL" ] || { echo "missing tool: appimagetool (set SHARPCUT_APPIMAGETOOL)" >&2; exit 1; }
		need file
		APPIMAGE=$OUT/SharpCut-$VERSION-linux-$NAME_ARCH.AppImage
		RUNTIME=${SHARPCUT_APPIMAGE_RUNTIME:-/usr/local/lib/appimage/runtime-$ARCH}
		# The licence texts and versions shipped are those of this one file.
		grep -qs "sha256 of runtime-$ARCH: $(sha256sum "$RUNTIME" | cut -d' ' -f1)$" "$ROOT/packaging/linux/appimage-runtime/SOURCES.txt" ||
			{ echo "$RUNTIME is not the runtime named in packaging/linux/appimage-runtime/SOURCES.txt (set SHARPCUT_APPIMAGE_RUNTIME)" >&2; exit 1; }
		;;
	deb)
		need dpkg-deb dpkg-shlibdeps gzip
		DISTRO=$(. /etc/os-release && echo "$ID${VERSION_ID:-}")
		CODENAME=$(. /etc/os-release && echo "${VERSION_CODENAME:-unstable}")
		DEB_ARCH=$(dpkg --print-architecture)
		# A pre-release (2.1.0-beta.1) must sort below its release: `~` does, `-` does not.
		DEB_VERSION=$(echo "$VERSION" | sed 's/-/~/')~$DISTRO
		DEB=$OUT/sharpcut_${DEB_VERSION}_$DEB_ARCH.deb
		;;
	*) echo "unknown format $format in SHARPCUT_LINUX_FORMATS" >&2; exit 1 ;;
	esac
done
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

FFPREFIX=${SHARPCUT_FFMPEG_PREFIX:-/usr/local}
[ -f "$FFPREFIX/lib/pkgconfig/libavcodec.pc" ] || { echo "no FFmpeg in $FFPREFIX (set SHARPCUT_FFMPEG_PREFIX)" >&2; exit 1; }
export PKG_CONFIG_PATH="$FFPREFIX/lib/pkgconfig"
if "$FFPREFIX/bin/ffmpeg" -hide_banner -buildconf 2>&1 | grep -q -- --enable-nonfree; then
	echo "this FFmpeg build is --enable-nonfree and must not be distributed" >&2
	exit 1
fi

cargo build --release -p sharpcut-app --manifest-path "$ROOT/Cargo.toml"

# The tree both packages carry.
TREE=$WORK/tree
APP=$TREE/usr/lib/sharpcut
LIB=$APP/lib
DOC=$TREE/usr/share/doc/sharpcut
ID=co.conflagrate.sharpcut
mkdir -p "$TREE/usr/bin" "$LIB" "$DOC" "$TREE/usr/share/applications" "$TREE/usr/share/mime/packages" \
	"$TREE/usr/share/icons/hicolor/512x512/apps"
# Stripped before patchelf: the other order can break the program. Panic messages keep their source line.
strip -o "$APP/sharpcut" "$TARGET/release/sharpcut-app"
ln -s ../lib/sharpcut/sharpcut "$TREE/usr/bin/sharpcut"
# Detection on the GPU. The program loads it at run time, so ldd does not name it.
[ "$ARCH" != x86_64 ] || strip -o "$LIB/libwebgpu_dawn.so" "$TARGET/release/libwebgpu_dawn.so"
# The program looks for its licences in a `licenses` folder next to itself.
ln -s ../../share/doc/sharpcut "$APP/licenses"

# Every library the program needs that is not part of the base system, then theirs in turn. The
# base system is what the packages take from the user's machine: glibc, the loader, the GPU and
# window system libraries (they must match the user's drivers).
python3 -I "$ROOT/scripts/bundle-libs-linux.py" "$APP/sharpcut" "$LIB" "$DOC" "$FFPREFIX"
patchelf --set-rpath '$ORIGIN/lib' "$APP/sharpcut"
for f in "$LIB"/*.so*; do patchelf --set-rpath '$ORIGIN' "$f"; done

# The licence list reads `cargo metadata --offline`, which wants dev-dependencies too: a build does not fetch them.
cargo fetch --manifest-path "$ROOT/Cargo.toml" --target "$ARCH-unknown-linux-gnu"
python3 -I "$ROOT/scripts/third-party-licenses.py" "$ARCH-unknown-linux-gnu" "$DOC/RUST-CRATES.txt"
cp "$ROOT/LICENSE" "$DOC/LICENSE.txt"
cp "$ROOT/NOTICE" "$DOC/NOTICE.txt"
cp "$ROOT/docs/THIRD_PARTY.md" "$DOC/"
sed "s/@VERSION@/$VERSION/;s/@COMMIT@/$COMMIT/" "$ROOT/packaging/SOURCE.txt" >"$DOC/SOURCE.txt"

cp "$ROOT/packaging/linux/$ID.desktop" "$TREE/usr/share/applications/"
cp "$ROOT/packaging/linux/$ID.xml" "$TREE/usr/share/mime/packages/"
cp "$ROOT/crates/sharpcut-app/assets/icon.png" "$TREE/usr/share/icons/hicolor/512x512/apps/$ID.png"
chmod -R u=rwX,go=rX "$TREE"
chmod 755 "$APP/sharpcut"
chmod 644 "$LIB"/*.so*

# Nothing may point outside the package or at the build machine's FFmpeg.
for f in "$APP/sharpcut" "$LIB"/*.so*; do
	if ldd "$f" | grep -E "$FFPREFIX|not found"; then
		echo "$f needs a library that is not bundled" >&2
		exit 1
	fi
done

# Runs an export with the unpacked program. The environment is empty, but the loader cache still lists
# the build machine's libraries: for a real check run the package on a machine without them.
smoke() {
	[ -n "$TEST" ] || return 0
	mkdir -p "$WORK/$1-test/home"
	cp "$TEST" "$WORK/$1-test/input.${TEST##*.}"
	env -i HOME="$WORK/$1-test/home" PATH=/usr/bin:/bin \
		"$2" --export-smoke "$WORK/$1-test/out" "$WORK/$1-test/input.${TEST##*.}"
	ls -l "$WORK/$1-test/out"
}

checksum() {
	(cd "$OUT" && sha256sum "$(basename "$1")" >"$(basename "$1").sha256")
}

if [ -n "$APPIMAGE" ]; then
	APPDIR=$WORK/SharpCut.AppDir
	rm -f "$APPIMAGE"
	cp -a "$TREE" "$APPDIR"
	cp "$ROOT/packaging/linux/$ID.desktop" "$APPDIR/"
	cp "$ROOT/crates/sharpcut-app/assets/icon.png" "$APPDIR/$ID.png"
	cp -r "$ROOT/packaging/linux/appimage-runtime/licenses" "$APPDIR/usr/share/doc/sharpcut/appimage-runtime"
	cat "$ROOT/packaging/linux/appimage-runtime/SOURCES.txt" >>"$APPDIR/usr/share/doc/sharpcut/LIBRARY-SOURCES.txt"
	# A stock 24.04 desktop has no libva. AppRun adds ours only there: a newer system driver needs its own.
	python3 -I "$ROOT/scripts/bundle-libs-linux.py" --fallback "$APPDIR/usr/lib/sharpcut/sharpcut" \
		"$APPDIR/usr/lib/sharpcut/va" "$APPDIR/usr/share/doc/sharpcut" libva.so.2 libva-drm.so.2
	cat >"$APPDIR/AppRun" <<'RUN'
#!/bin/sh
HERE=$(dirname "$(readlink -f "$0")")
APP=$HERE/usr/lib/sharpcut/sharpcut
# The loader only lists what the program would load.
needs=$(LD_TRACE_LOADED_OBJECTS=1 "$APP" 2>/dev/null)
for lib in libva libva-drm; do
	case $needs in
	*"$lib.so.2 => not found"*)
		export LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$HERE/usr/lib/sharpcut/va/$lib"
		;;
	esac
done
# A terminal shows errors itself, and so does whoever runs the command line.
if [ -t 0 ] || [ -t 1 ] || [ -t 2 ]; then exec "$APP" "$@"; fi
for arg; do
	case $arg in
	--version | --help | --list-presets | --export | --export-smoke) exec "$APP" "$@" ;;
	esac
done

# Started from the desktop: what the program says before its window is up is shown if it fails.
tmp=$(mktemp -d) || exec "$APP" "$@"
mkfifo "$tmp/pipe" || { rm -rf "$tmp"; exec "$APP" "$@"; }
# Opened here: a program that ends at once must not get this folder removed before tee has its file.
exec 4>"$tmp/error"
# It outlives a logout: without a reader the program could not write its last messages.
(trap '' HUP INT TERM PIPE && exec tee /dev/fd/4 <"$tmp/pipe" >&2) &
tee=$!
# The program creates the mark when its window is up, and takes descriptor 3 back as its stderr.
SHARPCUT_WINDOW_MARK=$tmp/window "$APP" "$@" 3>&2 2>"$tmp/pipe" 4>&- &
pid=$!
# TERM for INT too: a background job ignores INT.
trap 'sig=1; kill -TERM "$pid" 2>/dev/null' INT TERM
trap 'sig=1; kill -HUP "$pid" 2>/dev/null' HUP
while :; do
	sig=
	wait "$pid"
	code=$?
	[ -n "$sig" ] || break
done

markup() {
	printf '%s' "$1" | sed 's/&/\&amp;/g;s/</\&lt;/g;s/>/\&gt;/g'
}
# 129, 130, 137, 143: ended from outside.
case $code in
0 | 129 | 130 | 137 | 143) ;;
*)
	if [ ! -e "$tmp/window" ]; then
		wait "$tee"
		text=$(cat "$tmp/error")
		text=${text:-exit status $code}
		# The text may name files: it is only ever one value, never a command or an option.
		if command -v zenity >/dev/null; then
			zenity --error --no-markup --title=SharpCut --text="$text"
		elif command -v kdialog >/dev/null; then
			# Rich text as a whole, or kdialog decides by the text's tags.
			kdialog --title SharpCut --error="<qt><pre style=\"white-space: pre-wrap\">$(markup "$text")</pre></qt>"
		elif command -v notify-send >/dev/null; then
			notify-send -u critical -- SharpCut "$(markup "$text")"
		fi
	fi
	;;
esac
rm -rf "$tmp"
exit "$code"
RUN
	chmod 755 "$APPDIR/AppRun"
	ARCH=$ARCH "$TOOL" --runtime-file "$RUNTIME" "$APPDIR" "$APPIMAGE"
	checksum "$APPIMAGE"
	if [ -n "$TEST" ]; then
		# Unpacked, so the test needs no FUSE.
		(cd "$WORK" && "$APPIMAGE" --appimage-extract >/dev/null)
		smoke appimage "$WORK/squashfs-root/AppRun"
	fi
fi

if [ -n "$DEB" ]; then
	PKG=$WORK/deb
	cp -a "$TREE" "$PKG"
	mkdir "$PKG/DEBIAN"
	MAINTAINER="Conflagrate <34864928+philipbutkiewicz@users.noreply.github.com>"
	printf 'sharpcut (%s) %s; urgency=medium\n\n  * SharpCut %s, commit %s.\n\n -- %s  %s\n' \
		"$DEB_VERSION" "$CODENAME" "$VERSION" "$COMMIT" "$MAINTAINER" "$(date -R)" |
		gzip -9n >"$PKG/usr/share/doc/sharpcut/changelog.gz"
	mkdir -p "$PKG/usr/share/lintian/overrides"
	cp "$ROOT/packaging/linux/lintian-overrides" "$PKG/usr/share/lintian/overrides/sharpcut"
	chmod 644 "$PKG/usr/share/doc/sharpcut/changelog.gz" "$PKG/usr/share/lintian/overrides/sharpcut"

	# dpkg-shlibdeps wants a source package around it.
	mkdir -p "$WORK/shlibs/debian"
	printf 'Source: sharpcut\n\nPackage: sharpcut\nArchitecture: any\n' >"$WORK/shlibs/debian/control"
	SHLIBS=$(cd "$WORK/shlibs" && dpkg-shlibdeps -O -l"$PKG/usr/lib/sharpcut/lib" \
		"$PKG/usr/lib/sharpcut/sharpcut" "$PKG"/usr/lib/sharpcut/lib/*.so*)
	SHLIBS=$(printf '%s\n' "$SHLIBS" | sed -n 's/^shlibs:Depends=//p')
	[ -n "$SHLIBS" ] || { echo "dpkg-shlibdeps found no dependencies" >&2; exit 1; }
	# curl is run, the rest is loaded at run time (dlopen): dpkg-shlibdeps sees none of them. mesa-vulkan-drivers draws
	# without a GPU driver; the VA drivers are Recommends. No "va-driver-all | va-driver": on 26.04 Mesa satisfies va-driver and Intel gets no driver.
	DLOPEN="curl, libdbus-1-3, libegl1, libgl1, libvulkan1, mesa-vulkan-drivers, libwayland-client0, libwayland-egl1, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxext6, libxfixes3, libxi6, libxkbcommon-x11-0, libxkbcommon0, libxrender1"

	cat >"$PKG/DEBIAN/control" <<CONTROL
Package: sharpcut
Version: $DEB_VERSION
Architecture: $DEB_ARCH
Maintainer: $MAINTAINER
Installed-Size: $(du -sk "$PKG/usr" | cut -f1)
Depends: $SHLIBS, $DLOPEN
Recommends: va-driver-all, xdg-desktop-portal, xdg-desktop-portal-gtk | xdg-desktop-portal-backend, zenity, pipewire-pulse | pulseaudio, xdg-utils
Section: video
Priority: optional
Homepage: https://github.com/philipbutkiewicz/SharpCut
Description: lossless video trimmer
 Cuts, merges and exports video without re-encoding where possible.
 FFmpeg is bundled in /usr/lib/sharpcut.
CONTROL
	(cd "$PKG" && find usr -type f -print0 | LC_ALL=C sort -z | xargs -0 md5sum >DEBIAN/md5sums)
	chmod 644 "$PKG/DEBIAN/control" "$PKG/DEBIAN/md5sums"
	rm -f "$DEB"
	dpkg-deb --root-owner-group --build "$PKG" "$DEB"
	checksum "$DEB"
	if [ -n "$TEST" ]; then
		dpkg-deb -x "$DEB" "$WORK/unpacked"
		smoke deb "$WORK/unpacked/usr/bin/sharpcut"
	fi
fi

echo "glibc needed: $(for f in "$APP/sharpcut" "$LIB"/*.so*; do objdump -T "$f"; done | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1)"
du -sh "$TREE" ${APPIMAGE:+"$APPIMAGE"} ${DEB:+"$DEB"}
