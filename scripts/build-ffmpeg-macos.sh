#!/bin/sh
# Builds FFmpeg (GPLv3, shared) from pinned sources for macOS arm64, with its libraries linked in.
# Needs Xcode, brew install cmake meson ninja pkgconf autoconf automake libtool.
# Usage: scripts/build-ffmpeg-macos.sh [prefix] [work folder, no spaces]
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
PREFIX=${1:-$ROOT/target/ffmpeg}
WORK=${2:-${TMPDIR:-/tmp}/sharpcut-ffmpeg}
case $WORK in *" "*) echo "work folder must not contain spaces: $WORK" >&2; exit 1 ;; esac
mkdir -p "$PREFIX" "$WORK/dl"
PREFIX=$(cd "$PREFIX" && pwd)
WORK=$(cd "$WORK" && pwd)
SRC=$WORK/src
STAGE=$WORK/stage
LIC=$STAGE/licenses
[ "$(uname -sm)" = "Darwin arm64" ] || { echo "needs macOS on Apple Silicon" >&2; exit 1; }
for tool in cc cmake meson ninja pkg-config autoreconf automake glibtoolize git curl; do
	command -v "$tool" >/dev/null || { echo "missing tool: $tool (see the header of this script)" >&2; exit 1; }
done
JOBS=$(sysctl -n hw.ncpu)
export MACOSX_DEPLOYMENT_TARGET=13.0
export PKG_CONFIG_LIBDIR="$STAGE/lib/pkgconfig"
unset PKG_CONFIG_PATH CPATH LIBRARY_PATH CFLAGS CXXFLAGS LDFLAGS || true

rm -rf "$SRC" "$STAGE"
mkdir -p "$SRC" "$LIC"
printf 'Libraries in Contents/Frameworks: FFmpeg built from these unmodified sources by scripts/build-ffmpeg-macos.sh;\nthe other libraries are linked into it.\n' >"$LIC/LIBRARY-SOURCES.txt"

record() { # name version licence url pin
	printf '\n%s %s (%s)\n  source: %s\n  sha256 or commit: %s\n' "$@" >>"$LIC/LIBRARY-SOURCES.txt"
}

licences() { # name files...
	mkdir -p "$LIC/$1"
	name=$1
	shift
	cp "$@" "$LIC/$name/"
}

fetch() { # name version licence url sha256
	file=$WORK/dl/$1-$2.${4##*.}
	[ -f "$file" ] || curl -fL --retry 3 -o "$file" "$4"
	echo "$5  $file" | shasum -a 256 -c - >/dev/null || {
		echo "checksum mismatch: $file" >&2
		exit 1
	}
	record "$@"
	mkdir "$SRC/$1"
	tar xf "$file" -C "$SRC/$1" --strip-components 1
	cd "$SRC/$1"
}

autotools() {
	./configure --prefix="$STAGE" --enable-static --disable-shared --with-pic "$@"
	make -j"$JOBS"
	make install
}

fetch libogg 1.3.6 BSD-3-Clause https://ftp.osuosl.org/pub/xiph/releases/ogg/libogg-1.3.6.tar.gz \
	83e6704730683d004d20e21b8f7f55dcb3383cdf84c0daedf30bde175f774638
autotools
licences libogg COPYING

fetch libvorbis 1.3.7 BSD-3-Clause https://ftp.osuosl.org/pub/xiph/releases/vorbis/libvorbis-1.3.7.tar.xz \
	b33cc4934322bcbf6efcbacf49e3ca01aadbea4114ec9589d1b1e9d20f72954b
# -force_cpusubtype_ALL in its configure is rejected by the current linker.
sed -i '' 's/-force_cpusubtype_ALL//g' configure
autotools --disable-oggtest
licences libvorbis COPYING

fetch opus 1.6.1 BSD-3-Clause https://ftp.osuosl.org/pub/xiph/releases/opus/opus-1.6.1.tar.gz \
	6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1
autotools --disable-doc --disable-extra-programs
licences opus COPYING

fetch lame 4.1 LGPL-2.0-or-later https://downloads.sourceforge.net/project/lame/lame/4.1/lame-4.1.tar.gz \
	9e429838b6f7d222c1c8b13aba22adf51a3dbb5e85ef835a1a9dc3d17967bb11
autotools --disable-frontend --disable-decoder --disable-gtktest
licences lame COPYING LICENSE

fetch zimg 3.0.6 WTFPL https://github.com/sekrit-twc/zimg/archive/refs/tags/release-3.0.6.tar.gz \
	be89390f13a5c9b2388ce0f44a5e89364a20c1c57ce46d382b1fcc3967057577
./autogen.sh
autotools
licences zimg COPYING

fetch dav1d 1.5.5 BSD-2-Clause https://code.videolan.org/videolan/dav1d/-/archive/1.5.5/dav1d-1.5.5.tar.bz2 \
	afc5378daba30eafd11d7b4f0ec863270d7b175f38393a2e1e0ff76f3a45c8b9
meson setup build --prefix="$STAGE" --libdir=lib --buildtype=release --default-library=static -Denable_tools=false -Denable_tests=false
ninja -C build install
licences dav1d COPYING

fetch libvpx 1.17.0 BSD-3-Clause https://github.com/webmproject/libvpx/archive/refs/tags/v1.17.0.tar.gz \
	1020f184046187baa2985dbde38e0691f49c44088bca7a1842b0236c6081dc0a
# darwin22 is macOS 13.
./configure --prefix="$STAGE" --target=arm64-darwin22-gcc --enable-static --disable-shared --enable-pic \
	--enable-vp9-highbitdepth --disable-examples --disable-tools --disable-docs --disable-unit-tests
make -j"$JOBS"
make install
licences libvpx LICENSE PATENTS AUTHORS

fetch svt-av1 4.3.0 BSD-3-Clause https://gitlab.com/AOMediaCodec/SVT-AV1/-/archive/v4.3.0/SVT-AV1-v4.3.0.tar.bz2 \
	9223ce06e6172ad41357ed23b3b00f036e03794b86b0e20ea9ccb3f648b8955d
cmake -S . -B out -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$STAGE" -DCMAKE_INSTALL_LIBDIR=lib \
	-DBUILD_SHARED_LIBS=OFF -DBUILD_APPS=OFF -DBUILD_TESTING=OFF
cmake --build out -j "$JOBS"
cmake --install out
licences svt-av1 LICENSE.md PATENTS.md

fetch x265 4.4 GPL-2.0-or-later https://github.com/Multicorewareinc/x265/releases/download/4.4/x265_4.4.tar.gz \
	b33b181351b004994cc02a92b4d24f389c2d666caf5edb8a96a43422e0989aee
x265() { # build folder, options...
	dir=$1
	shift
	cmake -S source -B "$dir" -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$STAGE" -DENABLE_SHARED=OFF \
		-DENABLE_CLI=OFF -DENABLE_LIBNUMA=OFF -DCMAKE_POLICY_VERSION_MINIMUM=3.5 "$@"
	cmake --build "$dir" -j "$JOBS"
}
# One library with 8, 10 and 12 bit (HDR needs 10).
x265 b12 -DHIGH_BIT_DEPTH=ON -DMAIN12=ON -DEXPORT_C_API=OFF
x265 b10 -DHIGH_BIT_DEPTH=ON -DEXPORT_C_API=OFF
mkdir b8
cp b12/libx265.a b8/libx265_main12.a
cp b10/libx265.a b8/libx265_main10.a
x265 b8 -DEXTRA_LIB='x265_main10.a;x265_main12.a' -DEXTRA_LINK_FLAGS=-L. -DLINKED_10BIT=ON -DLINKED_12BIT=ON
mv b8/libx265.a b8/libx265_8bit.a
xcrun libtool -static -o b8/libx265.a b8/libx265_8bit.a b8/libx265_main10.a b8/libx265_main12.a
cmake --install b8
# A static link from C needs the C++ runtime, which x265.pc may not list.
grep -q -- -lc++ "$STAGE/lib/pkgconfig/x265.pc" || sed -i '' '/^Libs.private:/s/$/ -lc++/' "$STAGE/lib/pkgconfig/x265.pc"
licences x265 COPYING

X264=b35605ace3ddf7c1a5d67a2eb553f034aef41d55
record x264 r3222 GPL-2.0-or-later https://code.videolan.org/videolan/x264.git "$X264"
[ -d "$WORK/dl/x264.git" ] || git clone -q --bare https://code.videolan.org/videolan/x264.git "$WORK/dl/x264.git"
git clone -q "$WORK/dl/x264.git" "$SRC/x264"
cd "$SRC/x264"
git checkout -q "$X264"
./configure --prefix="$STAGE" --enable-static --enable-pic --disable-cli --disable-opencl --bit-depth=all
make -j"$JOBS"
make install
licences x264 COPYING

fetch ffmpeg 8.1.4 GPL-3.0-or-later https://ffmpeg.org/releases/ffmpeg-8.1.4.tar.xz \
	8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
./configure --prefix="$STAGE" --enable-shared --disable-static --enable-gpl --enable-version3 \
	--disable-autodetect --disable-doc --disable-debug --disable-ffplay \
	--enable-pthreads --enable-zlib --enable-bzlib --enable-iconv \
	--enable-videotoolbox --enable-audiotoolbox --enable-securetransport \
	--enable-libzimg --enable-libx264 --enable-libx265 --enable-libsvtav1 --enable-libvpx \
	--enable-libdav1d --enable-libmp3lame --enable-libopus --enable-libvorbis \
	--pkg-config-flags=--static --extra-cflags="-I$STAGE/include -mmacosx-version-min=13.0" \
	--extra-ldflags="-L$STAGE/lib -mmacosx-version-min=13.0 -Wl,-headerpad_max_install_names" \
	--extra-libs="-lc++ -liconv"
make -j"$JOBS"
make install
licences ffmpeg COPYING.GPLv3 COPYING.GPLv2 LICENSE.md

rm -rf "$PREFIX/bin" "$PREFIX/include" "$PREFIX/lib" "$PREFIX/licenses"
mkdir -p "$PREFIX/bin" "$PREFIX/include" "$PREFIX/lib/pkgconfig"
cp "$STAGE/bin/ffmpeg" "$STAGE/bin/ffprobe" "$PREFIX/bin/"
cp -R "$STAGE"/include/libav* "$STAGE"/include/libsw* "$PREFIX/include/"
[ ! -d "$STAGE/include/libpostproc" ] || cp -R "$STAGE/include/libpostproc" "$PREFIX/include/"
cp -R "$STAGE"/lib/libav*.dylib "$STAGE"/lib/libsw*.dylib "$PREFIX/lib/"
cp -R "$LIC" "$PREFIX/"
for pc in "$STAGE"/lib/pkgconfig/libav*.pc "$STAGE"/lib/pkgconfig/libsw*.pc; do
	# The static libraries are not installed, so their private requirements must go.
	sed -e '/^Requires.private:/d' -e '/^Libs.private:/d' \
		-e 's|^prefix=.*|prefix=${pcfiledir}/../..|' -e "s|$STAGE|\${prefix}|g" "$pc" >"$PREFIX/lib/pkgconfig/${pc##*/}"
done

for f in "$PREFIX"/lib/*.dylib "$PREFIX/bin/ffmpeg" "$PREFIX/bin/ffprobe"; do
	[ -L "$f" ] && continue
	for ref in $(otool -L "$f" | awk -v s="$STAGE/lib/" 'index($1, s) == 1 {print $1}'); do
		install_name_tool -change "$ref" "$PREFIX/lib/${ref##*/}" "$f"
	done
	case $f in
	*.dylib) install_name_tool -id "$PREFIX/lib/$(basename "$(otool -D "$f" | tail -1)")" "$f" ;;
	esac
	codesign --force -s - "$f"
done

"$PREFIX/bin/ffmpeg" -hide_banner -filters | grep -w zscale
{
	printf '\nFFmpeg build configuration:\n'
	"$PREFIX/bin/ffmpeg" -hide_banner -buildconf | sed "s|$STAGE|<prefix>|g"
} >>"$PREFIX/licenses/LIBRARY-SOURCES.txt"
echo "installed to $PREFIX"
