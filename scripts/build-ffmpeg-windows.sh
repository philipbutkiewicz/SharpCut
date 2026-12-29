#!/bin/bash
# Builds FFmpeg (GPLv3, shared) from pinned sources for Windows on Ubuntu, with its libraries linked in.
# Needs what packaging/windows/Dockerfile installs. Goes on where a failed run with the same work folder stopped.
# Usage: [FFMPEG_ARCH=aarch64] scripts/build-ffmpeg-windows.sh <prefix> [work folder, no spaces]
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
ARCH=${FFMPEG_ARCH:-x86_64}
case $ARCH in
x86_64) WORK=sharpcut-ffmpeg-windows ;;
aarch64) WORK=sharpcut-ffmpeg-windows-aarch64 ;;
*) echo "unknown architecture: $ARCH" >&2; exit 1 ;;
esac
WORK=${2:-${TMPDIR:-/tmp}/$WORK}
case $WORK in *" "*) echo "work folder must not contain spaces: $WORK" >&2; exit 1 ;; esac
mkdir -p "$1" "$WORK"
PREFIX=$(cd "$1" && pwd)
WORK=$(cd "$WORK" && pwd)
STAGE=$WORK/stage
LIC=$STAGE/licenses
OS=windows
CONFIGURE_HOST=$ARCH-w64-mingw32
CROSS_PREFIX=$CONFIGURE_HOST-
JOBS=${JOBS:-$(nproc)}
if [ $ARCH = x86_64 ]; then
	SYSROOT=/usr/$CONFIGURE_HOST
	RUNTIME=/usr/share/doc/mingw-w64-runtime
	# The posix variant has std::thread.
	export CC=${CROSS_PREFIX}gcc-posix CXX=${CROSS_PREFIX}g++-posix AR=${CROSS_PREFIX}gcc-ar-posix
	export RANLIB=${CROSS_PREFIX}gcc-ranlib-posix NM=${CROSS_PREFIX}gcc-nm-posix
	COMPILER_LIBS="-lstdc++ -liconv -lgomp"
	STATIC="-static -static-libgcc -static-libstdc++"
	# GCC does not align the stack for AVX on Windows: aligned moves would crash.
	ARCH_FLAGS=-Wa,-muse-unaligned-vector-move
	DLLTOOL_MACHINE=i386:x86-64
	OWN_DLLS=
else
	LLVM_MINGW=/opt/llvm-mingw
	PATH=$LLVM_MINGW/bin:$PATH
	SYSROOT=$LLVM_MINGW/$CONFIGURE_HOST
	RUNTIME=$SYSROOT/share/mingw32
	export CC=${CROSS_PREFIX}clang CXX=${CROSS_PREFIX}clang++ AR=${CROSS_PREFIX}llvm-ar
	export RANLIB=${CROSS_PREFIX}llvm-ranlib NM=${CROSS_PREFIX}nm
	COMPILER_LIBS="-lc++ -liconv -lomp"
	STATIC=-static
	ARCH_FLAGS=
	DLLTOOL_MACHINE=arm64
	OWN_DLLS=libomp.dll
fi
export OBJCOPY=${CROSS_PREFIX}objcopy
for tool in "$CC" "$CXX" ${CROSS_PREFIX}windres ${CROSS_PREFIX}dlltool cmake meson ninja nasm pkg-config autoreconf libtoolize \
	git svn curl clang gperf cargo cargo-cinstall; do
	command -v "$tool" >/dev/null || { echo "missing tool: $tool (see packaging/windows/Dockerfile)" >&2; exit 1; }
done
[ -f "$RUNTIME/commit" ] || { echo "missing MinGW-w64 of packaging/windows/Dockerfile" >&2; exit 1; }
unset PKG_CONFIG_PATH CPATH LIBRARY_PATH CPPFLAGS || true
export PKG_CONFIG_LIBDIR="$STAGE/lib/pkgconfig:$STAGE/share/pkgconfig"
export LDFLAGS="-L$STAGE/lib $STATIC -fstack-protector-strong"

mkdir -p "$LIC" "$STAGE/lib"
printf 'The av*.dll and sw*.dll files: FFmpeg built from these sources by scripts/build-ffmpeg-windows.sh;\nthe other libraries are linked into it.\n' >"$LIC/LIBRARY-SOURCES.txt"
cat >"$WORK/toolchain.cmake" <<END
set(CMAKE_SYSTEM_NAME Windows)
set(CMAKE_SYSTEM_PROCESSOR $ARCH)
set(CMAKE_C_COMPILER $CC)
set(CMAKE_CXX_COMPILER $CXX)
set(CMAKE_RC_COMPILER ${CROSS_PREFIX}windres)
set(CMAKE_AR $(command -v "$AR"))
set(CMAKE_RANLIB $(command -v "$RANLIB"))
set(CMAKE_FIND_ROOT_PATH $STAGE $SYSROOT)
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_PACKAGE ONLY)
END
cat >"$WORK/cross.txt" <<END
[binaries]
c = '$CC'
cpp = '$CXX'
ar = '$AR'
ranlib = '$RANLIB'
strip = '${CROSS_PREFIX}strip'
objcopy = '$OBJCOPY'
windres = '${CROSS_PREFIX}windres'
dlltool = '${CROSS_PREFIX}dlltool'
pkg-config = 'pkg-config'
nasm = 'nasm'
[properties]
needs_exe_wrapper = true
have_c99_vsnprintf = true
have_c99_snprintf = true
[host_machine]
system = 'windows'
cpu_family = '$ARCH'
cpu = '$ARCH'
endian = 'little'
END
CMAKE_ARGS=(-DCMAKE_TOOLCHAIN_FILE="$WORK/toolchain.cmake")
MESON_ARGS=(--cross-file "$WORK/cross.txt")

. "$ROOT/scripts/ffmpeg-libraries.sh"
FLAGS="$HARDENING $ARCH_FLAGS -ffile-prefix-map=$WORK=. -I$STAGE/include"
export CFLAGS="-O2 $FLAGS" CXXFLAGS="-O2 $FLAGS"
# Shared, although the rest is linked with -static: two copies of it in one process abort.
[ -z "$OWN_DLLS" ] || cp "$SYSROOT/lib/libomp.dll.a" "$STAGE/lib/libomp.a"
build_libraries
fetch_ffmpeg
# -static: no DLLs of the compiler.
./configure --prefix="$STAGE" --arch=$ARCH --target-os=mingw32 --enable-cross-compile --cross-prefix=$CROSS_PREFIX \
	--cc="$CC" --cxx="$CXX" --ld="$CXX" --ar="$AR" --ranlib="$RANLIB" --nm="$NM" --pkg-config=pkg-config \
	--enable-shared --disable-static "${FFMPEG_OPTIONS[@]}" \
	--pkg-config-flags=--static --extra-cflags="$FLAGS" --extra-cxxflags="$FLAGS" \
	--extra-ldflags="$LDFLAGS" --extra-libs="$COMPILER_LIBS" || { tail -40 ffbuild/config.log >&2; exit 1; }
# Compiled in: the options, and a folder for presets that only administrators may create.
edit 's|\Q$ENV{STAGE}\E|C:/Program Files/FFmpeg|g; s|\Q$ENV{WORK}\E|.|g' config.h
make -j"$JOBS"
make install
# Linked in with the compiler: its runtime and that of MinGW-w64.
commit=$(cat $RUNTIME/commit)
record mingw-w64-runtime "${commit:0:8}" "ZPL-2.1 and others" https://git.code.sf.net/p/mingw-w64/mingw-w64.git "$commit"
licences mingw-w64-runtime $RUNTIME/COPYING*
if [ $ARCH = x86_64 ]; then
	dpkg-query -W -f='\n${Package} ${Version}, runtime linked into the DLLs\n  source: https://launchpad.net/ubuntu/+source/${source:Package}/${source:Version}\n' \
		gcc-mingw-w64-x86-64-posix-runtime >>"$LIC/LIBRARY-SOURCES.txt"
	licences gcc-runtime /usr/share/doc/gcc-mingw-w64-x86-64-posix-runtime/copyright
else
	commit=$("$CC" --version | sed -n '1s/.* \([0-9a-f]\{40\}\))$/\1/p')
	record llvm-runtime "$("$CC" -dumpversion)" "Apache-2.0 with LLVM exception, MIT and NCSA" https://github.com/llvm/llvm-project.git "$commit"
	printf '  libomp.dll, and libc++, libunwind and compiler-rt linked into the DLLs; built by https://github.com/mstorsjo/llvm-mingw\n' >>"$LIC/LIBRARY-SOURCES.txt"
	while read -r part sum; do
		file=$WORK/dl/llvm-$commit/$part/LICENSE.TXT
		mkdir -p "$(dirname "$file")"
		curl -fsSL --retry 3 -o "$file" "https://raw.githubusercontent.com/llvm/llvm-project/$commit/$part/LICENSE.TXT"
		[ "$(sha256 "$file")" = "$sum" ] || { echo "checksum mismatch: $file" >&2; exit 1; }
		licences "llvm-runtime/$part" "$file"
	done <<-END
		openmp fdad1758a9e1f9d5a81e18879b3406772115edc92c24bfa36b70c654f325e8e4
		libcxx 539dd7aed86e8a4f12cbdd0e6c50c189c7d74847e4fecc64ce2c6ee3a01da38b
		libcxxabi e2b35be49f7284a45b7baca8fc7b3ab7440e7902392b2528a457816b5bb2a15c
		libunwind b5efebcaca80879234098e52d1725e6d9eb8fb96a19fce625d39184b705f7b6d
		compiler-rt 1a8f1058753f1ba890de984e48f0242a3a5c29a6a8f2ed9fd813f36985387e8d
	END
fi
record rust-std "$(rustc -vV | sed -n 's/^release: //p')" "MIT or Apache-2.0" https://github.com/rust-lang/rust.git \
	"$(rustc -vV | sed -n 's/^commit-hash: //p')"
licences rust-std "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html"

rm -rf "${PREFIX:?}/bin" "${PREFIX:?}/include" "${PREFIX:?}/lib" "${PREFIX:?}/licenses"
mkdir -p "$PREFIX/bin" "$PREFIX/include" "$PREFIX/lib"
cp "$STAGE"/bin/{av,sw}*.dll "$STAGE"/bin/ff{mpeg,probe,play}.exe "$PREFIX/bin/"
${CROSS_PREFIX}strip "$PREFIX"/bin/*
[ -z "$OWN_DLLS" ] || cp "$SYSROOT/bin/$OWN_DLLS" "$PREFIX/bin/"
cp -R "$STAGE"/include/libav* "$STAGE"/include/libsw* "$PREFIX/include/"
if grep -aoE "$WORK/[[:graph:]]*" "$PREFIX"/bin/*; then
	echo "these files contain paths of this build" >&2
	exit 1
fi
for dll in "$PREFIX"/bin/*.dll; do
	name=$(basename "$dll" .dll)
	# lib.exe is not here; the MSVC linker reads this format too.
	[ "$name.dll" = "$OWN_DLLS" ] ||
		${CROSS_PREFIX}dlltool -m $DLLTOOL_MACHINE -d "$STAGE/lib/$name.def" -D "$name.dll" -l "$PREFIX/lib/${name%-*}.lib"
	if ${CROSS_PREFIX}objdump -p "$dll" | grep -vi "DLL Name: $OWN_DLLS\$" | grep -iE 'DLL Name: (lib|zlib|winpthread)'; then
		echo "$dll needs a DLL that is not part of Windows" >&2
		exit 1
	fi
done
{
	printf '\nFFmpeg build configuration:\n'
	sed -n 's/^#define FFMPEG_CONFIGURATION "\(.*\)"$/\1/p' "$SRC/ffmpeg/config.h"
} >>"$LIC/LIBRARY-SOURCES.txt"
cp -R "$LIC" "$PREFIX/"
echo "installed to $PREFIX"
