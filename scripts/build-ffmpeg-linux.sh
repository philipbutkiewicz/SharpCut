#!/bin/bash
# Builds FFmpeg (GPLv3, shared) from pinned sources for Linux, x64 or arm64 (that of this machine), with its libraries linked in.
# Needs what packaging/linux/Dockerfile installs. Goes on where a failed run with the same work folder stopped.
# Usage: scripts/build-ffmpeg-linux.sh [prefix] [work folder, no spaces]
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
PREFIX=${1:-$ROOT/target/ffmpeg}
WORK=${2:-${TMPDIR:-/tmp}/sharpcut-ffmpeg-linux}
case $WORK in *" "*) echo "work folder must not contain spaces: $WORK" >&2; exit 1 ;; esac
mkdir -p "$PREFIX" "$WORK"
PREFIX=$(cd "$PREFIX" && pwd)
WORK=$(cd "$WORK" && pwd)
STAGE=$WORK/stage
LIC=$STAGE/licenses
OS=linux
ARCH=$(uname -m)
case $(uname -s)-$ARCH in Linux-x86_64 | Linux-aarch64) ;; *) echo "needs Linux on x64 or arm64" >&2; exit 1 ;; esac
CONFIGURE_HOST=
CROSS_PREFIX=
JOBS=${JOBS:-$(nproc)}
export CARGO_BUILD_JOBS=$JOBS
for tool in gcc g++ cmake meson ninja nasm pkg-config autoreconf libtoolize git svn curl python3 clang gperf wayland-scanner \
	cargo cargo-cinstall patchelf objdump; do
	command -v "$tool" >/dev/null || { echo "missing tool: $tool (see packaging/linux/Dockerfile)" >&2; exit 1; }
done
RUSTUP_TOOLCHAIN=$(sed -n 's/^channel = "\(.*\)"$/\1/p' "$ROOT/rust-toolchain.toml")
export RUSTUP_TOOLCHAIN
RUST_LICENCES=$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html
[ -f "$RUST_LICENCES" ] || { echo "missing $RUST_LICENCES: Rust from rustup has it" >&2; exit 1; }
unset PKG_CONFIG_PATH PKG_CONFIG_LIBDIR CPATH LIBRARY_PATH CPPFLAGS || true
# shellcheck disable=SC2034
SYSTEM_PKG_CONFIG=$(pkg-config --variable pc_path pkg-config)
export PKG_CONFIG_LIBDIR="$STAGE/lib/pkgconfig:$STAGE/share/pkgconfig"
export CC=gcc CXX=g++ AR=gcc-ar RANLIB=gcc-ranlib NM=gcc-nm OBJCOPY=objcopy
export LDFLAGS="-L$STAGE/lib -Wl,-z,relro,-z,now,-z,noexecstack"

mkdir -p "$LIC"
printf 'libav*.so.* and libsw*.so.*: FFmpeg built from these sources by scripts/build-ffmpeg-linux.sh;\nthe other libraries of this list are linked into it.\n' >"$LIC/LIBRARY-SOURCES.txt"
CMAKE_ARGS=()
# Without CMake, Meson finds libraries with pkg-config only, so none of the system's.
printf "[binaries]\ncmake = '/bin/false'\n" >"$WORK/meson.txt"
MESON_ARGS=(--native-file "$WORK/meson.txt" --sysconfdir=/etc --localstatedir=/var)

. "$ROOT/scripts/ffmpeg-libraries.sh"
FLAGS="$HARDENING -fPIC -ffile-prefix-map=$WORK=. -I$STAGE/include"
export CFLAGS="-O2 $FLAGS" CXXFLAGS="-O2 $FLAGS"
build_libraries
fetch_ffmpeg
./configure --prefix="$STAGE" --cc="$CC" --cxx="$CXX" --ar="$AR" --ranlib="$RANLIB" --nm="$NM" --enable-shared --disable-static \
	"${FFMPEG_OPTIONS[@]}" --datadir=/usr/share/ffmpeg --pkg-config-flags=--static --extra-cflags="$FLAGS" --extra-cxxflags="$FLAGS" \
	--extra-ldflags="$LDFLAGS" --extra-libs="-lstdc++ -lgomp -lm" || { tail -40 ffbuild/config.log >&2; exit 1; }
edit 's|\Q$ENV{STAGE}\E|/usr|g; s|\Q$ENV{WORK}\E|.|g' config.h
make -j"$JOBS"
make install-progs install-libs install-headers
record rust-std "$(rustc -vV | sed -n 's/^release: //p')" "MIT or Apache-2.0" https://github.com/rust-lang/rust.git \
	"$(rustc -vV | sed -n 's/^commit-hash: //p')"
licences rust-std "$RUST_LICENCES"
{
	printf '\nFFmpeg build configuration:\n'
	sed -n 's/^#define FFMPEG_CONFIGURATION "\(.*\)"$/\1/p' config.h
	echo
} >>"$LIC/LIBRARY-SOURCES.txt"

# The prefix may be /usr/local: only FFmpeg's own files go.
rm -rf "${PREFIX:?}"/include/lib{av,sw}* "${PREFIX:?}"/lib/lib{av,sw}*.so* "${PREFIX:?}"/lib/pkgconfig/lib{av,sw}*.pc "${PREFIX:?}/licenses"
mkdir -p "$PREFIX/bin" "$PREFIX/include" "$PREFIX/lib/pkgconfig"
install "$STAGE"/bin/ff{mpeg,probe,play} "$PREFIX/bin/"
cp -R "$STAGE"/include/lib{av,sw}* "$PREFIX/include/"
cp -P "$STAGE"/lib/lib{av,sw}*.so* "$PREFIX/lib/"
cp -R "$LIC" "$PREFIX/"
for pc in "$STAGE"/lib/pkgconfig/lib{av,sw}*.pc; do
	# The static libraries are not installed, so their private requirements must go.
	sed -e '/^Requires.private:/d' -e '/^Libs.private:/d' \
		-e 's|^prefix=.*|prefix=${pcfiledir}/../..|' -e "s|$STAGE|\${prefix}|g" "$pc" >"$PREFIX/lib/pkgconfig/${pc##*/}"
done

for f in "$PREFIX"/lib/lib{av,sw}*.so* "$PREFIX"/bin/ff{mpeg,probe,play}; do
	[ -L "$f" ] && continue
	case $f in
	*.so*) patchelf --set-rpath '$ORIGIN' "$f" ;;
	*) patchelf --set-rpath '$ORIGIN/../lib' "$f" ;;
	esac
	if grep -aoE "$WORK/[[:graph:]]*" "$f"; then
		echo "$f contains paths of this build" >&2
		exit 1
	fi
	if objdump -p "$f" | awk '$1 == "NEEDED" { print $2 }' |
		grep -vE '^(lib(av|sw)[a-z]+|libc|libm|libmvec|libstdc\+\+|libgcc_s|libgomp|ld-linux-[a-z0-9-]+)\.so'; then
		echo "$f needs a library that the packages do not carry" >&2
		exit 1
	fi
done
echo "installed to $PREFIX"
