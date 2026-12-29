#!/bin/bash
# Builds FFmpeg (GPLv3, shared) from pinned sources for macOS arm64, with its libraries linked in.
# Needs Xcode, Rust (rustup), brew install cmake meson ninja pkgconf autoconf automake libtool cargo-c subversion,
# xcodebuild -downloadComponent MetalToolchain.
# Goes on where a failed run with the same work folder stopped.
# Usage: scripts/build-ffmpeg-macos.sh [prefix] [work folder, no spaces]
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
PREFIX=${1:-$ROOT/target/ffmpeg}
WORK=${2:-${TMPDIR:-/tmp}/sharpcut-ffmpeg}
case $WORK in *" "*) echo "work folder must not contain spaces: $WORK" >&2; exit 1 ;; esac
mkdir -p "$PREFIX" "$WORK"
PREFIX=$(cd "$PREFIX" && pwd)
WORK=$(cd "$WORK" && pwd)
STAGE=$WORK/stage
LIC=$STAGE/licenses
[ "$(uname -sm)" = "Darwin arm64" ] || { echo "needs macOS on Apple Silicon" >&2; exit 1; }
for tool in cc cmake meson ninja pkg-config autoreconf automake glibtoolize git svn curl gperf cargo cargo-cinstall; do
	command -v "$tool" >/dev/null || { echo "missing tool: $tool (see the header of this script)" >&2; exit 1; }
done
RUSTUP_TOOLCHAIN=$(sed -n 's/^channel = "\(.*\)"$/\1/p' "$ROOT/rust-toolchain.toml")
export RUSTUP_TOOLCHAIN
RUST_VERSION=$(rustc -vV | sed -n 's/^release: //p')
RUST_LICENCES=$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html
case $RUST_VERSION in
"$RUSTUP_TOOLCHAIN" | "$RUSTUP_TOOLCHAIN".*) ;;
*) echo "needs Rust $RUSTUP_TOOLCHAIN, not $RUST_VERSION" >&2; exit 1 ;;
esac
[ -f "$RUST_LICENCES" ] || { echo "missing $RUST_LICENCES: Rust from rustup has it" >&2; exit 1; }
xcrun -sdk macosx metal --version >/dev/null 2>&1 || { echo "missing tool: metal (see the header of this script)" >&2; exit 1; }
OS=macos
ARCH=aarch64
CONFIGURE_HOST=
CROSS_PREFIX=
JOBS=${JOBS:-$(sysctl -n hw.ncpu)}
unset PKG_CONFIG_PATH CPATH LIBRARY_PATH CPPFLAGS || true
export MACOSX_DEPLOYMENT_TARGET=13.0
export PKG_CONFIG_LIBDIR="$STAGE/lib/pkgconfig:$STAGE/share/pkgconfig"
export CC=cc CXX=c++ AR=ar RANLIB=ranlib NM=nm MAKEINFO=true
export CFLAGS="-O2 -fstack-protector-strong -D_FORTIFY_SOURCE=2 -mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET -Werror=unguarded-availability-new -ffile-prefix-map=$WORK=. -I$STAGE/include"
export CXXFLAGS="$CFLAGS" OBJCFLAGS="$CFLAGS"
export LDFLAGS="-L$STAGE/lib"
export RUSTFLAGS="--remap-path-prefix=$WORK=."

mkdir -p "$LIC"
printf 'Libraries in Contents/Frameworks: FFmpeg built from these sources by scripts/build-ffmpeg-macos.sh;\nthe other libraries are linked into it, libomp and libMoltenVK are beside it.\n' >"$LIC/LIBRARY-SOURCES.txt"
CMAKE_ARGS=(-DCMAKE_OSX_DEPLOYMENT_TARGET=$MACOSX_DEPLOYMENT_TARGET -DCMAKE_IGNORE_PREFIX_PATH='/opt/homebrew;/usr/local'
	-DCMAKE_FIND_FRAMEWORK=LAST -DPKG_CONFIG_EXECUTABLE="$(command -v pkg-config)")
# Without CMake, Meson finds libraries with pkg-config only, so none of Homebrew's.
printf "[binaries]\ncmake = '/usr/bin/false'\n" >"$WORK/meson.txt"
MESON_ARGS=(--native-file "$WORK/meson.txt" --sysconfdir=/etc --localstatedir=/var)

. "$ROOT/scripts/ffmpeg-libraries.sh"
build_libraries
fetch_ffmpeg
./configure --prefix="$STAGE" --enable-shared --disable-static "${FFMPEG_OPTIONS[@]}" \
	--datadir=/usr/share/ffmpeg --pkg-config-flags=--static --extra-ldflags="-Wl,-headerpad_max_install_names,-dead_strip_dylibs" \
	--extra-libs="-lc++ -liconv -lomp" || { tail -40 ffbuild/config.log >&2; exit 1; }
make -j"$JOBS"
make install-progs install-libs install-headers
record rust-std "$RUST_VERSION" "MIT or Apache-2.0" https://github.com/rust-lang/rust.git "$(rustc -vV | sed -n 's/^commit-hash: //p')"
licences rust-std "$RUST_LICENCES"

rm -rf "${PREFIX:?}/bin" "${PREFIX:?}/include" "${PREFIX:?}/lib" "${PREFIX:?}/licenses"
mkdir -p "$PREFIX/bin" "$PREFIX/include" "$PREFIX/lib/pkgconfig"
cp "$STAGE/bin/ffmpeg" "$STAGE/bin/ffprobe" "$STAGE/bin/ffplay" "$PREFIX/bin/"
cp -R "$STAGE"/include/libav* "$STAGE"/include/libsw* "$PREFIX/include/"
[ ! -d "$STAGE/include/libpostproc" ] || cp -R "$STAGE/include/libpostproc" "$PREFIX/include/"
cp -R "$STAGE"/lib/libav*.dylib "$STAGE"/lib/libsw*.dylib "$STAGE"/lib/lib{omp,MoltenVK}.dylib "$PREFIX/lib/"
cp -R "$LIC" "$PREFIX/"
for pc in "$STAGE"/lib/pkgconfig/libav*.pc "$STAGE"/lib/pkgconfig/libsw*.pc; do
	# The static libraries are not installed, so their private requirements must go.
	sed -e '/^Requires.private:/d' -e '/^Libs.private:/d' \
		-e 's|^prefix=.*|prefix=${pcfiledir}/../..|' -e "s|$STAGE|\${prefix}|g" "$pc" >"$PREFIX/lib/pkgconfig/${pc##*/}"
done

for f in "$PREFIX"/lib/*.dylib "$PREFIX"/bin/*; do
	[ -L "$f" ] && continue
	for ref in $(otool -L "$f" | awk -v s="$STAGE/lib/" 'index($1, s) == 1 {print $1}'); do
		install_name_tool -change "$ref" "$PREFIX/lib/${ref##*/}" "$f"
	done
	case $f in
	*.dylib) install_name_tool -id "$PREFIX/lib/$(basename "$(otool -D "$f" | tail -1)")" "$f" ;;
	esac
	codesign --force -s - "$f"
	if otool -L "$f" | tail -n +2 | grep -vE '^[[:space:]]*(/usr/lib/|/System/Library/)' | grep -vF "$PREFIX/lib/"; then
		echo "$f needs a library that is not part of macOS" >&2
		exit 1
	fi
done

"$PREFIX/bin/ffmpeg" -hide_banner -filters | grep -w zscale
{
	printf '\nFFmpeg build configuration:\n'
	"$PREFIX/bin/ffmpeg" -hide_banner -buildconf | sed "s|$STAGE|<prefix>|g"
} >>"$PREFIX/licenses/LIBRARY-SOURCES.txt"
echo "installed to $PREFIX"
