# shellcheck shell=bash
# Pinned sources and recipes of FFmpeg and all libraries linked into it, for Windows, macOS and Linux.
# Sourced. The caller sets OS (windows, macos, linux), ARCH (x86_64, aarch64), STAGE, WORK, LIC, JOBS,
# CC, CXX, AR, RANLIB, NM, OBJCOPY (not on macOS), CFLAGS, CXXFLAGS, LDFLAGS and PKG_CONFIG_LIBDIR (all exported),
# SYSTEM_PKG_CONFIG (Linux: the folders of the system's pkg-config files),
# CONFIGURE_HOST and CROSS_PREFIX (empty: not a cross build), and the arrays CMAKE_ARGS and MESON_ARGS; then calls
# build_libraries, fetch_ffmpeg and FFmpeg's configure with FFMPEG_OPTIONS.
# Many recipes follow https://github.com/BtbN/FFmpeg-Builds (MIT licence).
# Must work in bash 3.2 (macOS).

: "${OS:?}" "${ARCH:?}" "${STAGE:?}" "${WORK:?}" "${LIC:?}" "${JOBS:?}"
SCRIPTS=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
SRC=$WORK/src
RECORD=$LIC/LIBRARY-SOURCES.txt
export STAGE WORK PKG_CONFIG=pkg-config
export PATH="$WORK/host/bin:$PATH"

# For the caller's CFLAGS and CXXFLAGS.
# shellcheck disable=SC2034
HARDENING="-fstack-protector-strong -U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=2"
COMPILER=gcc
CXXLIB=-lstdc++
OPENMP=()
OPENMP_LIB=-lgomp
case $OS-$ARCH in
macos-* | windows-aarch64)
	COMPILER=clang
	CXXLIB=-lc++
	OPENMP_LIB=-lomp
	;;
esac
if [ "$OS" = macos ]; then
	OPENMP=("-DOpenMP_C_FLAGS=-Xclang -fopenmp -I$STAGE/include" -DOpenMP_C_LIB_NAMES=omp -DOpenMP_omp_LIBRARY="$STAGE/lib/libomp.dylib")
fi

case $OS-$ARCH in
windows-x86_64) RUST_TARGET=x86_64-pc-windows-gnu ;;
windows-aarch64) RUST_TARGET=aarch64-pc-windows-gnullvm ;;
macos-*) RUST_TARGET=$ARCH-apple-darwin ;;
linux-*) RUST_TARGET=$ARCH-unknown-linux-gnu ;;
esac

CMAKE_ARGS+=(-G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$STAGE" -DCMAKE_INSTALL_LIBDIR=lib
	-DCMAKE_PREFIX_PATH="$STAGE" -DCMAKE_POSITION_INDEPENDENT_CODE=ON -DCMAKE_POLICY_VERSION_MINIMUM=3.5
	-DBUILD_SHARED_LIBS=OFF -DBUILD_TESTING=OFF)
MESON_ARGS+=(--prefix="$STAGE" --libdir=lib --buildtype=release --default-library=static --wrap-mode=nodownload -Dprefer_static=true)
# No build paths in the libraries.
rust_name=$(echo "$RUST_TARGET" | tr 'a-z-' 'A-Z_')
export "CARGO_TARGET_${rust_name}_RUSTFLAGS=--remap-path-prefix=$WORK=."

record() { # name version licence url pin
	printf '\n%s %s (%s)\n  source: %s\n  sha256 or commit: %s\n' "$@" >>"$RECORD"
}

licences() { # name files...
	mkdir -p "$LIC/$1"
	local name=$1
	shift
	cp -RL "$@" "$LIC/$name/"
}

retry() {
	"$@" || { sleep 5; "$@"; } || { sleep 30; "$@"; }
}

sha256() { # file
	if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

tree_sha256() { # folder
	(cd "$1" && find . -type f | LC_ALL=C sort | while read -r file; do echo "$(sha256 "$file")  $file"; done) | sha256 /dev/stdin
}

unpack() { # name version url sha256 folder
	local file=$WORK/dl/$1-$2.${3##*.}
	[ -f "$file" ] || { curl -fsSL --retry 3 -o "$file.part" "$3" && mv "$file.part" "$file"; }
	[ "$(sha256 "$file")" = "$4" ] || { echo "checksum mismatch: $file" >&2; exit 1; }
	rm -rf "${5:?}"
	mkdir -p "$5"
	tar xf "$file" -C "$5" --strip-components 1
}

fetch() { # name version licence url sha256
	record "$@"
	unpack "$1" "$2" "$4" "$5" "$SRC/$1"
	cd "$SRC/$1"
}

clone() { # folder url commit
	rm -rf "${1:?}"
	git init -q "$1"
	git -C "$1" remote add origin "$2"
	retry git -C "$1" fetch -q --depth 1 --filter=blob:none origin "$3"
	retry git -C "$1" -c advice.detachedHead=false checkout -q FETCH_HEAD
}

checkout() { # name version licence url commit
	record "$@"
	clone "$SRC/$1" "$4" "$5"
	cd "$SRC/$1"
}

checkout_history() { # name version licence url commit: for sources that take their version from Git
	record "$@"
	rm -rf "${SRC:?}/$1"
	retry git clone -q --filter=blob:none --no-checkout "$4" "$SRC/$1"
	cd "$SRC/$1"
	retry git -c advice.detachedHead=false checkout -q "$5"
}

nested() { # folder version licence url commit: a source inside that of the current folder
	record "$(basename "$PWD")/$1" "${@:2}"
	clone "$PWD/$1" "$4" "$5"
	licences "$(basename "$PWD")/$(basename "$1")" $(find "$1" -maxdepth 1 -type f \( -iname 'licen[cs]e*' -o -iname 'copying*' \))
}

bundled() { # name licence files...: code of others that the current source brings along
	local parent
	parent=$(basename "$PWD")
	printf '\n%s/%s (%s)\n  source: part of the source of %s\n' "$parent" "$1" "$2" "$parent" >>"$RECORD"
	licences "$parent/$1" "${@:3}"
}

bundled_notice() { # name licence file: the licence is in the comments at the top of the file
	mkdir -p notices
	awk '!open && !/^(\/\*|\/\/|;|[[:space:]]*$)/ { exit } { print } /\/\*/ { open = 1 } /\*\// { open = 0 }' "$3" >"notices/$1.txt"
	bundled "$1" "$2" "notices/$1.txt"
}

system_headers() { # Ubuntu packages...: their headers bring code
	local package notice
	for package in "$@"; do
		notice=/usr/share/doc/$package/copyright
		dpkg-query -W -f='\n${Package} ${Version} (licence in its folder), code of its headers\n  source: https://launchpad.net/ubuntu/+source/${source:Package}/${source:Version}\n' "$package" >>"$RECORD"
		# shellcheck disable=SC2046
		licences "$package" "$notice" $(grep -oE '/usr/share/common-licenses/[A-Za-z0-9]+(-[0-9]+(\.[0-9]+)?)?' "$notice" | sort -u)
	done
}

patches() { # names...
	local name
	for name in "$@"; do git apply "$SCRIPTS/ffmpeg-patches/$name.patch"; done
}

edit() { # Perl expression, files...
	perl -pi -e "$@"
}

pc() { # name lines...: adds to a pkg-config file
	printf '%s\n' "${@:2}" >>"$STAGE/lib/pkgconfig/$1.pc"
}

make_install() {
	make -j"$JOBS"
	make install
}

autotools() {
	./configure ${CONFIGURE_HOST:+--host="$CONFIGURE_HOST"} --prefix="$STAGE" --enable-static --disable-shared --with-pic "$@"
	make_install
}

cmake_build() { # build folder, source folder, options...
	cmake -S "$2" -B "$1" "${CMAKE_ARGS[@]}" "${@:3}"
	cmake --build "$1" -j "$JOBS"
}

cmake_install() { # source folder, options...
	cmake_build out-of-tree "$@"
	cmake --install out-of-tree
}

meson_install() { # options...
	meson setup out-of-tree "${MESON_ARGS[@]}" "$@"
	# Paths compiled in for run time: on Windows, any user could create those of the build.
	[ "$OS" != windows ] || edit 's{((-D\w+=|#define \w+ )\S*?)\Q$ENV{STAGE}\E}{$1C:/Windows}g' out-of-tree/build.ninja $(find out-of-tree -name '*config.h')
	ninja -C out-of-tree -j "$JOBS"
	meson install -C out-of-tree --no-rebuild ${MESON_INSTALL[@]+"${MESON_INSTALL[@]}"}
}

for_host() { # command...: runs it with the compiler of this machine
	env -u CC -u CXX -u AR -u RANLIB -u NM -u CFLAGS -u CXXFLAGS -u CPPFLAGS -u LDFLAGS -u PKG_CONFIG_LIBDIR "$@"
}

vendor_crates() { # name of the library, options for the features that get built...
	local crate
	mkdir -p .cargo
	retry cargo vendor --locked --versioned-dirs >.cargo/config.toml
	printf '  Rust crates: the versions and checksums in its Cargo.lock\n' >>"$RECORD"
	cargo tree --locked --offline --target "$RUST_TARGET" -e normal --prefix none -f '{p}' "${@:2}" | awk '{ print $1 "-" substr($2, 2) }' | sort -u |
		while read -r crate; do
			[ -d "vendor/$crate" ] || continue
			mkdir -p "$LIC/$1/crates/$crate"
			find "vendor/$crate" -maxdepth 1 -type f \( -iname '*licen[cs]e*' -o -iname 'copying*' -o -iname 'notice*' \) \
				-exec cp {} "$LIC/$1/crates/$crate/" \;
			[ -n "$(ls "$LIC/$1/crates/$crate")" ] || cp "vendor/$crate/Cargo.toml" "$LIC/$1/crates/$crate/" # names its licence
		done
}

build_zlib() {
	checkout zlib 1.4 Zlib https://github.com/madler/zlib.git 99623ef7097352da7993ba614161fd6a311e046e
	CHOST=$CONFIGURE_HOST ./configure --prefix="$STAGE" --static
	make -j"$JOBS" libz.a
	make install
	licences zlib LICENSE
}

build_bzip2() {
	fetch bzip2 1.0.8 bzip2-1.0.6 https://sourceware.org/pub/bzip2/bzip2-1.0.8.tar.gz \
		ab5a03176ee106d3f0fa90e381da478ddae405918153cca248e682cd0c4a2269
	make -j"$JOBS" CC="$CC" AR="$AR" RANLIB="$RANLIB" CFLAGS="$CFLAGS -fPIC -D_FILE_OFFSET_BITS=64" libbz2.a
	cp bzlib.h "$STAGE/include/"
	cp libbz2.a "$STAGE/lib/"
	licences bzip2 LICENSE
}

build_libiconv() {
	fetch libiconv 1.18 LGPL-2.1-or-later https://ftp.gnu.org/pub/gnu/libiconv/libiconv-1.18.tar.gz \
		3b08f5f4f9b4eb82f151a7040bfd6fe6c6fb922efe4b1659c66ea933276965e8
	autotools --disable-nls --enable-extra-encodings
	licences libiconv COPYING.LIB
}

# Shared: two copies of it in one process abort. It looks for ../cmake.
build_libomp() {
	local url=https://github.com/llvm/llvm-project/releases/download/llvmorg-21.1.8
	fetch libomp 21.1.8 "Apache-2.0 with LLVM exception" $url/openmp-21.1.8.src.tar.xz \
		856b023748b41ac7b2c83fd8e9f765ff48a4df2fe6777d2811ef7c7ed8f2f977
	fetch cmake 21.1.8 "Apache-2.0 with LLVM exception" $url/cmake-21.1.8.src.tar.xz \
		85735f20fd8c81ecb0a09abb0c267018475420e93b65050cc5b7634eab744de9
	cd ../libomp
	cmake_install . -DLIBOMP_ENABLE_SHARED=ON -DOPENMP_ENABLE_LIBOMPTARGET=OFF -DLIBOMP_OMPT_SUPPORT=OFF -DLIBOMP_USE_ITT_NOTIFY=OFF -DLIBOMP_INSTALL_ALIASES=OFF \
		-DOPENMP_ENABLE_TESTING=OFF -DCMAKE_INSTALL_NAME_DIR="$STAGE/lib"
	licences libomp LICENSE.TXT
}

build_gmp() {
	checkout gmp f9095918 LGPL-3.0-or-later https://github.com/BtbN/gmplib.git f9095918ead819c0a2340232891b5acac24b8085
	./.bootstrap
	autotools --enable-maintainer-mode
	licences gmp COPYING.LESSERv3 COPYINGv3
}

build_xz() {
	checkout xz f54febc5 0BSD https://github.com/tukaani-project/xz.git f54febc540607b3bdee0a0e6793355df2a7e9f61
	./autogen.sh --no-po4a --no-doxygen
	autotools --disable-symbol-versions --disable-xz --disable-xzdec --disable-lzmadec --disable-lzmainfo --disable-scripts
	licences xz COPYING COPYING.0BSD
}

build_libxml2() {
	local options=()
	[ "$OS" != windows ] || options+=(--without-catalog) # it is read from a folder of the build
	[ "$OS" = windows ] || options+=(--sysconfdir=/etc)
	checkout libxml2 21c8223a MIT https://github.com/GNOME/libxml2.git 21c8223ac091b81d5914c52eb20b1b063e29cb92
	NOCONFIGURE=1 ./autogen.sh
	autotools --without-python --disable-maintainer-mode ${options[@]+"${options[@]}"}
	licences libxml2 Copyright
}

build_openssl() {
	local target options=() folders=()
	checkout openssl 3.6.5 Apache-2.0 https://github.com/openssl/openssl.git c8bd5a57108599ac650bbae77fcabe3109dab2e8
	edit 's/^my \$cflags = join.*/$& \$cflags =~ s{\\S*\Q$ENV{WORK}\E\\S*}{}g;/' util/mkbuildinf.pl
	case $OS-$ARCH in
	windows-x86_64) target=mingw64 ;;
	windows-aarch64) target=mingwarm64 ;;
	macos-aarch64) target=darwin64-arm64-cc ;;
	macos-x86_64) target=darwin64-x86_64-cc ;;
	linux-*)
		target=linux-$ARCH
		# Fedora has its certificates elsewhere.
		edit 's{^#include <stdio.h>}{$&\n#include <unistd.h>}; s{return X509_CERT_FILE;}{return access(X509_CERT_FILE, R_OK) ? "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem" : X509_CERT_FILE;}' \
			crypto/x509/x509_def.c
		grep -q tls-ca-bundle crypto/x509/x509_def.c
		;;
	esac
	if [ "$OS" = windows ]; then
		# Its folders come from the registry then, not from the build.
		options+=(CPPDEFINES=OSSL_WINCTX=FFmpeg RC="${CROSS_PREFIX}windres")
		folders+=(OPENSSLDIR=C:/Windows/ssl) # that of one last file
	else
		options+=(--openssldir=/etc/ssl)
	fi
	./Configure "$target" threads zlib no-shared no-tests no-apps no-docs no-legacy no-ssl3 enable-camellia enable-ec enable-srp \
		--prefix="$STAGE" --libdir=lib "${options[@]}" CFLAGS="$CFLAGS -fno-strict-aliasing"
	# Without them it would look for engines and modules in this build's folder.
	case $OS in
	macos) folders=(ENGINESDIR=/usr/lib/engines-3 MODULESDIR=/usr/lib/ossl-modules) ;;
	linux) folders=(ENGINESDIR=/usr/lib/$ARCH-linux-gnu/engines-3 MODULESDIR=/usr/lib/$ARCH-linux-gnu/ossl-modules) ;;
	esac
	make -j"$JOBS" ${folders[@]+"${folders[@]}"} build_sw
	make install_sw
	licences openssl LICENSE.txt
}

build_libpng() {
	checkout libpng 5408ee7a libpng-2.0 https://github.com/glennrp/libpng.git 5408ee7a2e56555cc4b0acc4051ae241fee38cf3
	./autogen.sh
	autotools
	licences libpng LICENSE.md
}

build_fribidi() {
	checkout fribidi 15393e49 LGPL-2.1-or-later https://github.com/fribidi/fribidi.git 15393e4937aa95bcf865d92143735746aeb654fa
	meson_install -Dbin=false -Ddocs=false -Dtests=false
	edit 's/^Cflags:/Cflags: -DFRIBIDI_LIB_STATIC/' "$STAGE/lib/pkgconfig/fribidi.pc"
	licences fribidi COPYING
}

# FreeType and HarfBuzz need each other.
build_freetype_harfbuzz() {
	checkout freetype dbb00e52 "FTL or GPL-2.0-or-later" https://gitlab.freedesktop.org/freetype/freetype.git \
		dbb00e529e69a2be629a9ef98498e4f9b188aab1
	./autogen.sh
	# macOS 13 has no libhvf.
	[ "$OS" != macos ] || export ac_cv_header_hvf_Scaler_h=no
	licences freetype LICENSE.TXT docs/FTL.TXT docs/GPLv2.TXT
	autotools --without-harfbuzz

	checkout harfbuzz 8f1a4e06 MIT https://github.com/harfbuzz/harfbuzz.git 8f1a4e0634a35182e5dd04401edcf57acf5eb12e
	local options=()
	[ "$OS" != windows ] || options+=(-Dgdi=enabled)
	[ "$OS" != macos ] || options+=(-Dcoretext=enabled)
	meson_install -Dfreetype=enabled -Dglib=disabled -Dgobject=disabled -Dcairo=disabled -Dchafa=disabled -Dtests=disabled \
		-Dintrospection=disabled -Ddocs=disabled -Ddoc_tests=false -Dutilities=disabled ${options[@]+"${options[@]}"}
	pc harfbuzz 'Libs.private: -lpthread'
	licences harfbuzz COPYING
	bundled ms-use MIT src/ms-use/COPYING

	cd "$SRC/freetype"
	make distclean
	autotools --with-harfbuzz=yes
	pc freetype2 'Libs.private: -lharfbuzz'
}

build_fontconfig() {
	local options=()
	checkout fontconfig bb21be62 MIT https://gitlab.freedesktop.org/fontconfig/fontconfig.git bb21be622280981392c0335fc22202fbba46d247
	if [ "$OS" = linux ]; then
		options+=(-Dnls=disabled -Dtemplate-dir=/usr/share/fontconfig/conf.avail)
		MESON_INSTALL=(--tags devel) # nothing into /etc
	fi
	# Relative to etc/fonts beside the DLL.
	[ "$OS" != windows ] || options+=(-Dconfig-dir=conf.d -Dtemplate-dir=conf.avail)
	if [ "$OS" = macos ]; then
		patches fontconfig-macos
		# macOS has iconv as a shared library only.
		options+=(-Dprefer_static=false -Dnls=disabled -Dtemplate-dir=/etc/fonts/conf.avail
			'-Ddefault-fonts-dirs=/System/Library/Fonts,/Library/Fonts,~/Library/Fonts,/System/Library/AssetsV2/com_apple_MobileAsset_Font7,/System/Library/AssetsV2/com_apple_MobileAsset_Font8')
		MESON_INSTALL=(--tags devel) # nothing into /etc
	fi
	meson_install -Ddoc=disabled -Diconv=enabled -Dxml-backend=libxml2 -Dtools=disabled -Dcache-build=disabled -Dtests=disabled \
		${options[@]+"${options[@]}"}
	licences fontconfig COPYING
}

build_lcms2() {
	checkout lcms2 ed288c30 "MIT, fast float plugin GPL-3.0-or-later" https://github.com/mm2/Little-CMS.git \
		ed288c301bd85eaabcb9e1ae0f73540c5f129e1e
	CFLAGS="$CFLAGS -fpermissive" meson_install -Dutils=false -Dfastfloat=true -Dthreaded=true
	licences lcms2 LICENSE plugins/fast_float/COPYING.GPL3
}

build_libunibreak() {
	checkout libunibreak ff24f284 Zlib https://github.com/adah1972/libunibreak.git ff24f284a567a006c183b3507b6c650d6ec68b94
	bash ./bootstrap
	autotools
	licences libunibreak LICENCE
}

build_libass() {
	local options=()
	checkout libass 21b5a54f ISC https://github.com/libass/libass.git 21b5a54fceff49c126c201d4b51c6445287a5072
	[ "$OS" != windows ] || options+=(-Ddirectwrite=enabled)
	[ "$OS" != macos ] || options+=(-Dcoretext=enabled)
	CFLAGS="$CFLAGS -Dread_file=libass_internal_read_file" meson_install -Dtest=disabled -Dcompare=disabled -Dprofile=disabled \
		-Dfuzz=disabled -Dcheckasm=disabled -Dfontconfig=enabled -Dasm=enabled -Dlibunibreak=enabled ${options[@]+"${options[@]}"}
	licences libass COPYING
	bundled_notice x86inc ISC libass/x86/x86inc.asm
}

build_libogg() {
	fetch libogg 1.3.6 BSD-3-Clause https://ftp.osuosl.org/pub/xiph/releases/ogg/libogg-1.3.6.tar.gz \
		83e6704730683d004d20e21b8f7f55dcb3383cdf84c0daedf30bde175f774638
	autotools
	licences libogg COPYING
}

build_libvorbis() {
	fetch libvorbis 1.3.7 BSD-3-Clause https://ftp.osuosl.org/pub/xiph/releases/vorbis/libvorbis-1.3.7.tar.xz \
		b33cc4934322bcbf6efcbacf49e3ca01aadbea4114ec9589d1b1e9d20f72954b
	# The current macOS linker rejects it.
	edit 's/-force_cpusubtype_ALL//g' configure
	autotools --disable-oggtest
	licences libvorbis COPYING
}

build_libtheora() {
	local options=()
	checkout libtheora 28fd5ec7 BSD-3-Clause https://github.com/xiph/theora.git 28fd5ec77f0ad0e07a371cef1047828116f6bd8a
	# Its assembly assumes the Unix calling convention.
	[ "$OS-$ARCH" != windows-x86_64 ] || options+=(--disable-asm)
	NOCONFIGURE=1 ./autogen.sh
	autotools --disable-examples --disable-oggtest --disable-vorbistest --disable-spec --disable-doc ${options[@]+"${options[@]}"}
	licences libtheora COPYING LICENSE
}

build_opus() {
	local options=()
	fetch opus 1.6.1 BSD-3-Clause https://ftp.osuosl.org/pub/xiph/releases/opus/opus-1.6.1.tar.gz \
		6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1
	# It cannot look for more than NEON on Windows.
	[ "$OS-$ARCH" != windows-aarch64 ] || options+=(--disable-rtcd)
	autotools --disable-doc --disable-extra-programs ${options[@]+"${options[@]}"}
	licences opus COPYING
}

build_lame() {
	fetch lame 4.1 LGPL-2.0-or-later https://downloads.sourceforge.net/project/lame/lame/4.1/lame-4.1.tar.gz \
		9e429838b6f7d222c1c8b13aba22adf51a3dbb5e85ef835a1a9dc3d17967bb11
	autotools --disable-frontend --disable-decoder --disable-gtktest
	licences lame COPYING LICENSE
}

build_twolame() {
	checkout twolame 6fced852 LGPL-2.1-or-later https://github.com/njh/twolame.git 6fced852d4d5cfad58cf9dbe3ea619b08e87d398
	# Its check of the tool versions fails on current ones.
	printf 'print "999999\\n"\n' >autogen-get-version-mock.pl
	edit 's|/autogen-get-version.pl|/autogen-get-version-mock.pl|g' autogen.sh
	NOCONFIGURE=1 ./autogen.sh
	touch doc/twolame.1
	autotools --disable-sndfile
	edit 's/^Cflags:/Cflags: -DLIBTWOLAME_STATIC/' "$STAGE/lib/pkgconfig/twolame.pc"
	licences twolame COPYING
}

build_opencore_amr() {
	checkout opencore-amr 7dba8c32 Apache-2.0 https://git.code.sf.net/p/opencore-amr/code 7dba8c32238418ce0b316a852b2224df586ca896
	autoreconf -i
	autotools --enable-amrnb-encoder --enable-amrnb-decoder --disable-examples
	licences opencore-amr LICENSE opencore/NOTICE
}

build_openmpt() {
	local options=() arch=amd64
	[ "$ARCH" = x86_64 ] || arch=arm64
	checkout openmpt ad7ba02b BSD-3-Clause https://github.com/OpenMPT/openmpt.git ad7ba02b3fd1212e65cca02c41476af4368491ce
	case $OS in
	windows)
		options+=(CONFIG=mingw-w64 WINDOWS_ARCH=$arch)
		if [ "$ARCH" = aarch64 ]; then
			edit 's/^#(?=else ifeq.*,arm64\)$)//; s/^#MINGW_ARCH = $/MINGW_ARCH = aarch64/' build/make/config-mingw-w64.mk
			options+=(MINGW_COMPILER=clang)
		fi
		;;
	macos) options+=(CONFIG=macos MACOSX_VERSION_MIN="$MACOSX_DEPLOYMENT_TARGET") ;;
	linux) options+=(CONFIG=gcc) ;;
	esac
	options+=(PREFIX="$STAGE" CC="$CC" CXX="$CXX" LD="$CXX" AR="$AR" CXXSTDLIB_PCLIBSPRIVATE="$CXXLIB"
		STATIC_LIB=1 SHARED_LIB=0 DYNLINK=0 EXAMPLES=0 OPENMPT123=0 IN_OPENMPT=0 XMP_OPENMPT=0 DEBUG=0 OPTIMIZE=1 TEST=0
		MODERN=1 FORCE_DEPS=1 NO_MINIMP3=0 NO_ZLIB=0 NO_OGG=0 NO_VORBIS=0 NO_VORBISFILE=0 NO_MPG123=1 NO_SDL2=1
		NO_PULSEAUDIO=1 NO_SNDFILE=1 NO_PORTAUDIO=1 NO_PORTAUDIOCPP=1 NO_FLAC=1)
	make -j"$JOBS" "${options[@]}" all install
	licences openmpt LICENSE src/mpt/LICENSE.BSD-3-Clause.txt src/mpt/LICENSE.BSL-1.0.txt
	bundled minimp3 CC0-1.0 include/minimp3/LICENSE
}

build_gme() {
	checkout gme 8238afd9 LGPL-2.1-or-later https://github.com/libgme/game-music-emu.git 8238afd9503a59ffcec0e2685584d5ce819ad7c6
	cmake_install . -DCMAKE_DISABLE_FIND_PACKAGE_SDL2=1 -DENABLE_UBSAN=OFF
	licences gme license.txt
	bundled emu2413 MIT gme/ext/LICENSE
}

build_zimg() {
	fetch zimg 3.0.6 WTFPL https://github.com/sekrit-twc/zimg/archive/refs/tags/release-3.0.6.tar.gz \
		be89390f13a5c9b2388ce0f44a5e89364a20c1c57ce46d382b1fcc3967057577
	# The newest libc++ needs it.
	[ "$OS-$ARCH" != windows-aarch64 ] || edit 's/^#include <cmath>$/$&\n#include <exception>/' src/zimg/api/zimg.cpp
	./autogen.sh
	autotools
	licences zimg COPYING
}

build_dav1d() {
	fetch dav1d 1.5.5 BSD-2-Clause https://code.videolan.org/videolan/dav1d/-/archive/1.5.5/dav1d-1.5.5.tar.bz2 \
		afc5378daba30eafd11d7b4f0ec863270d7b175f38393a2e1e0ff76f3a45c8b9
	meson_install -Denable_tools=false -Denable_tests=false
	licences dav1d COPYING
	bundled_notice x86inc ISC src/ext/x86/x86inc.asm
}

build_libvpx() {
	local options=()
	fetch libvpx 1.17.0 BSD-3-Clause https://github.com/webmproject/libvpx/archive/refs/tags/v1.17.0.tar.gz \
		1020f184046187baa2985dbde38e0691f49c44088bca7a1842b0236c6081dc0a
	case $OS-$ARCH in
	windows-x86_64) options+=(--target=x86_64-win64-gcc) ;;
	windows-aarch64) options+=(--target=arm64-win64-gcc) ;;
	macos-aarch64) options+=(--target=arm64-darwin22-gcc) ;; # macOS 13
	linux-x86_64) options+=(--target=x86_64-linux-gcc) ;;
	linux-aarch64) options+=(--target=arm64-linux-gcc) ;;
	esac
	[ "$ARCH" != x86_64 ] || options+=(--as=nasm)
	[ "$OS" = windows ] || options+=(--enable-pic)
	CROSS=$CROSS_PREFIX ./configure --prefix="$STAGE" --enable-static --disable-shared --enable-vp9-highbitdepth \
		--disable-examples --disable-tools --disable-docs --disable-unit-tests "${options[@]}"
	edit 's/\Q$ENV{STAGE}\E/./' vpx_config.c
	make_install
	licences libvpx LICENSE PATENTS AUTHORS
	bundled x86inc ISC third_party/x86inc/LICENSE
}

build_svt_av1() {
	fetch svt-av1 4.3.0 BSD-3-Clause-Clear https://gitlab.com/AOMediaCodec/SVT-AV1/-/archive/v4.3.0/SVT-AV1-v4.3.0.tar.bz2 \
		9223ce06e6172ad41357ed23b3b00f036e03794b86b0e20ea9ccb3f648b8955d
	# Its CPU detection is not specific to Visual Studio.
	[ "$OS-$ARCH" != windows-aarch64 ] || edit 's/defined\(_MSC_VER\)/defined(_WIN32)/' Source/Lib/Codec/common_dsp_rtcd.c
	cmake_install . -DBUILD_APPS=OFF
	licences svt-av1 LICENSE.md LICENSE-BSD2.md PATENTS.md
	bundled_notice x86inc ISC Source/Lib/ASM_SSE2/x86inc.asm
	[ "$ARCH" != aarch64 ] || bundled_notice dav1d BSD-2-Clause Source/Lib/ASM_NEON/itx.S
	bundled fastfeat BSD-3-Clause third_party/fastfeat/LICENSE
	bundled safestringlib MIT third_party/safestringlib/LICENSE
}

x265_build() { # folder, options...
	cmake_build "$1" source -DENABLE_SHARED=OFF -DENABLE_CLI=OFF -DENABLE_LIBNUMA=OFF -DENABLE_ALPHA=ON "${@:2}"
}

# One library with 8, 10 and 12 bit.
build_x265() {
	fetch x265 4.4 GPL-2.0-or-later https://github.com/Multicorewareinc/x265/releases/download/4.4/x265_4.4.tar.gz \
		b33b181351b004994cc02a92b4d24f389c2d666caf5edb8a96a43422e0989aee
	x265_build b12 -DHIGH_BIT_DEPTH=ON -DENABLE_HDR10_PLUS=ON -DMAIN12=ON -DEXPORT_C_API=OFF
	x265_build b10 -DHIGH_BIT_DEPTH=ON -DENABLE_HDR10_PLUS=ON -DEXPORT_C_API=OFF
	mkdir b8
	cp b12/libx265.a b8/libx265_main12.a
	cp b10/libx265.a b8/libx265_main10.a
	x265_build b8 -DEXTRA_LIB='x265_main10.a;x265_main12.a' -DEXTRA_LINK_FLAGS=-L. -DLINKED_10BIT=ON -DLINKED_12BIT=ON
	mv b8/libx265.a b8/libx265_8bit.a
	if [ "$OS" = macos ]; then
		xcrun libtool -static -o b8/libx265.a b8/libx265_8bit.a b8/libx265_main10.a b8/libx265_main12.a
	else
		(cd b8 && printf 'CREATE libx265.a\nADDLIB libx265_8bit.a\nADDLIB libx265_main10.a\nADDLIB libx265_main12.a\nSAVE\nEND\n' | $AR -M)
	fi
	cmake --install b8
	# It names the shared runtime of the compiler.
	edit 's/-lgcc_s\S*//g' "$STAGE/lib/pkgconfig/x265.pc"
	pc x265 "Libs.private: $CXXLIB"
	licences x265 COPYING
	bundled_notice x86inc ISC source/common/x86/x86inc.asm
	bundled dynamicHDR10 "GPL-2.0-or-later" source/dynamicHDR10/LICENSE.txt
	bundled json11 MIT source/dynamicHDR10/json11/LICENSE.txt
}

build_x264() {
	checkout x264 r3222 GPL-2.0-or-later https://code.videolan.org/videolan/x264.git b35605ace3ddf7c1a5d67a2eb553f034aef41d55
	./configure ${CONFIGURE_HOST:+--host="$CONFIGURE_HOST"} --cross-prefix="$CROSS_PREFIX" --prefix="$STAGE" --enable-static \
		--enable-pic --disable-cli --bit-depth=all
	make_install
	licences x264 COPYING
	bundled_notice x86inc ISC common/x86/x86inc.asm
}

build_vmaf() {
	local options=()
	checkout vmaf cf677baa BSD-2-Clause-Patent https://github.com/Netflix/vmaf.git cf677baaa039723876fff8c2677164f25102e684
	[ "$ARCH" != x86_64 ] || options+=(-Denable_avx512=true)
	echo >libvmaf/tools/meson.build
	cd libvmaf
	meson_install -Dbuilt_in_models=true -Denable_tests=false -Denable_docs=false -Denable_float=true -Denable_asm=true \
		${options[@]+"${options[@]}"}
	pc libvmaf "Libs.private: $CXXLIB"
	cd ..
	licences vmaf LICENSE
	bundled_notice x86inc ISC libvmaf/src/ext/x86/x86inc.asm
	bundled_notice libsvm BSD-3-Clause libvmaf/src/svm.h
	bundled_notice daala BSD-2-Clause libvmaf/src/feature/third_party/xiph/psnr_hvs.c
	bundled_notice ciede MIT libvmaf/src/feature/ciede.c
	bundled_notice mkdirp MIT libvmaf/src/feature/mkdirp.c
}

build_aom() {
	checkout aom aac27b8f BSD-2-Clause https://aomedia.googlesource.com/aom aac27b8f291ed449fac576bcce0ad0ca189be851
	patches aom
	CFLAGS="$CFLAGS -pthread -I$STAGE/include/libvmaf" cmake_install . -DENABLE_EXAMPLES=NO -DENABLE_TESTS=NO -DENABLE_TOOLS=NO \
		-DENABLE_DOCS=NO -DCONFIG_TUNE_VMAF=1
	pc aom 'Requires.private: libvmaf'
	licences aom LICENSE PATENTS AUTHORS
	bundled x86inc ISC third_party/x86inc/LICENSE
	bundled fastfeat BSD-3-Clause third_party/fastfeat/LICENSE
}

build_opencl() {
	checkout opencl-headers 82f60316 Apache-2.0 https://github.com/KhronosGroup/OpenCL-Headers.git 82f60316cc142e7b21dc1d8983b26de18858fbd9
	cp -R CL "$STAGE/include/"
	licences opencl-headers LICENSE
	checkout opencl-icd-loader d0be526a Apache-2.0 https://github.com/KhronosGroup/OpenCL-ICD-Loader.git d0be526adb156de7f701024acc811182c984d4c5
	cmake_install . -DOPENCL_ICD_LOADER_HEADERS_DIR="$STAGE/include" -DOPENCL_ICD_LOADER_BUILD_SHARED_LIBS=OFF \
		-DOPENCL_ICD_LOADER_DISABLE_OPENCLON12=ON -DOPENCL_ICD_LOADER_PIC=ON -DOPENCL_ICD_LOADER_BUILD_TESTING=OFF
	local libs='-lOpenCL' private='-ldl'
	[ "$OS" != windows ] || libs='-l:OpenCL.a' private='-lole32 -lshlwapi -lcfgmgr32'
	cat >"$STAGE/lib/pkgconfig/OpenCL.pc" <<-END
		Name: OpenCL
		Description: OpenCL ICD loader
		Version: 3.0
		Cflags: -I$STAGE/include
		Libs: -L$STAGE/lib $libs
		Libs.private: $private
	END
	licences opencl-icd-loader LICENSE
}

build_vulkan() {
	local headers=(1.4.368 "Apache-2.0 or MIT" https://github.com/KhronosGroup/Vulkan-Headers.git 88487f687f3100ebe1d3559a8a34d971ee85b977)
	checkout vulkan-headers "${headers[@]}"
	cmake_install . -DVULKAN_HEADERS_ENABLE_MODULE=NO -DVULKAN_HEADERS_ENABLE_TESTS=NO -DVULKAN_HEADERS_ENABLE_INSTALL=YES
	licences vulkan-headers LICENSE.md LICENSES
	checkout vulkan-loader 65b39365 MIT https://github.com/BtbN/Vulkan-Shim-Loader.git 65b3936528cd92eb4ea3de485d03f858a3850484
	clone Vulkan-Headers "${headers[2]}" "${headers[3]}"
	[ "$OS" != macos ] || patches vulkan-loader-macos
	cmake_install . -DVULKAN_SHIM_IMPERSONATE=ON
	edit 's/ -l\S*-NOTFOUND//g' "$STAGE/lib/pkgconfig/vulkan.pc"
	licences vulkan-loader LICENSE
}

# Vulkan on Metal; opened at run time.
build_moltenvk() {
	local flags=${CFLAGS// -I$STAGE\/include/} # it needs its own Vulkan and SPIR-V headers
	flags=${flags/ -Werror=unguarded-availability-new/} # it checks the system version at run time
	checkout moltenvk 1.4.2 Apache-2.0 https://github.com/KhronosGroup/MoltenVK.git db66022459ffb663aa2b50f6b018bc2e124f5edf
	nested External/cereal a56bad8b BSD-3-Clause https://github.com/USCiLab/cereal.git a56bad8bbb770ee266e930c95d37fff2a5be7fea
	nested External/Vulkan-Headers e3b1eec0 "Apache-2.0 or MIT" https://github.com/KhronosGroup/Vulkan-Headers.git e3b1eec08173d6b825cd3ac88c885a63b621504a
	nested External/SPIRV-Cross 6c09849f Apache-2.0 https://github.com/KhronosGroup/SPIRV-Cross.git 6c09849fe88c48eaed08413aa022aaa136a3a057
	nested External/SPIRV-Headers 29981f65 MIT https://github.com/KhronosGroup/SPIRV-Headers.git 29981f65241605e08b0ede4cfeb999fe3b723c6a
	nested External/SPIRV-Tools 0d6fd73c Apache-2.0 https://github.com/KhronosGroup/SPIRV-Tools.git 0d6fd73ca73830ccab5fa1f00ed5ed40124e2c55
	# In place of the file that downloads it.
	clone cpm https://github.com/cpm-cmake/CPM.cmake.git 97023e8b978cfc6d6c7805cefb28eb81e2118b9b
	cp cpm/cmake/CPM.cmake cmake/recipes/
	env CPM_SOURCE_CACHE="$PWD/cpm" CFLAGS="$flags" CXXFLAGS="$flags" OBJCFLAGS="$flags" OBJCXXFLAGS="$flags" \
		cmake -S . -B out-of-tree "${CMAKE_ARGS[@]}" -DMVK_CONFIG_LOG_LEVEL=error -DSPIRV_SKIP_EXECUTABLES=ON -DSPIRV_SKIP_TESTS=ON \
		-DFETCHCONTENT_FULLY_DISCONNECTED=ON -DCPM_cereal_SOURCE="$PWD/External/cereal" -DCPM_Vulkan-Headers_SOURCE="$PWD/External/Vulkan-Headers" \
		-DCPM_SPIRV-Cross_SOURCE="$PWD/External/SPIRV-Cross" -DCPM_SPIRV-Headers_SOURCE="$PWD/External/SPIRV-Headers" \
		-DCPM_SPIRV-Tools_SOURCE="$PWD/External/SPIRV-Tools"
	cmake --build out-of-tree -j "$JOBS" --target MoltenVK
	cp -L "$(find out-of-tree -name libMoltenVK.dylib)" "$STAGE/lib/"
	install_name_tool -id "$STAGE/lib/libMoltenVK.dylib" "$STAGE/lib/libMoltenVK.dylib"
	licences moltenvk LICENSE
}

build_shaderc() {
	local options=(-DSHADERC_SKIP_TESTS=ON -DSHADERC_SKIP_EXAMPLES=ON -DSHADERC_SKIP_COPYRIGHT_CHECK=ON -DSPIRV_SKIP_TESTS=ON
		-DENABLE_EXCEPTIONS=ON -DSPIRV_TOOLS_BUILD_STATIC=ON -DBUILD_SHARED_LIBS=OFF)
	checkout shaderc 05814952 Apache-2.0 https://github.com/google/shaderc.git 05814952134d09f8b54ae925afe578fc341cf6c1
	nested third_party/glslang 385445a8 "BSD-3-Clause and others" https://github.com/KhronosGroup/glslang.git 385445a87d21d7a5c7bee2f7bef8a87850f6bf28
	nested third_party/spirv-headers 5c6004e7 MIT https://github.com/KhronosGroup/SPIRV-Headers.git 5c6004e758e0c80185ef2cee93ae5c10fa342a5b
	nested third_party/spirv-tools 45d4e040 Apache-2.0 https://github.com/KhronosGroup/SPIRV-Tools.git 45d4e0402a9900af83e97fe8ed6786f4c33bf65c
	cmake_install . "${options[@]}" -DENABLE_GLSLANG_BINARIES=OFF -DSPIRV_SKIP_EXECUTABLES=ON
	cp out-of-tree/libshaderc_util/libshaderc_util.a "$STAGE/lib/"
	rm -f "$STAGE"/lib/libshaderc_shared.* "$STAGE"/lib/libSPIRV-Tools-shared.*
	pc shaderc_combined "Libs: $CXXLIB"
	cp "$STAGE/lib/pkgconfig/shaderc_combined.pc" "$STAGE/lib/pkgconfig/shaderc.pc"
	licences shaderc LICENSE

	# FFmpeg compiles its Vulkan shaders with it.
	for_host cmake -G Ninja -S . -B host -DCMAKE_BUILD_TYPE=Release "${options[@]}"
	for_host cmake --build host -j "$JOBS" --target glslc_exe
	mkdir -p "$WORK/host/bin"
	cp host/glslc/glslc "$WORK/host/bin/"
}

build_spirv_cross() {
	checkout spirv-cross 57e4efcc "Apache-2.0 or MIT" https://github.com/KhronosGroup/SPIRV-Cross.git 57e4efcc84112abcd426dc5ec248b5339bee04f2
	local part version=()
	for part in major minor patch; do version+=("$(sed -n "s/^set(spirv-cross-abi-$part \([0-9]*\)).*/\1/p" CMakeLists.txt)"); done
	cmake_install . -DSPIRV_CROSS_SHARED=OFF -DSPIRV_CROSS_STATIC=ON -DSPIRV_CROSS_CLI=OFF -DSPIRV_CROSS_ENABLE_TESTS=OFF \
		-DSPIRV_CROSS_FORCE_PIC=ON -DSPIRV_CROSS_ENABLE_CPP=OFF
	cat >"$STAGE/lib/pkgconfig/spirv-cross-c-shared.pc" <<-END
		Name: spirv-cross-c-shared
		Description: C API for SPIRV-Cross
		Version: ${version[0]}.${version[1]}.${version[2]}
		Cflags: -I$STAGE/include/spirv_cross
		Libs: -L$STAGE/lib -lspirv-cross-c -lspirv-cross-glsl -lspirv-cross-hlsl -lspirv-cross-reflect -lspirv-cross-msl -lspirv-cross-util -lspirv-cross-core $CXXLIB
	END
	licences spirv-cross LICENSE
}

build_spirv_headers() {
	checkout spirv-headers 5c6004e7 MIT https://github.com/KhronosGroup/SPIRV-Headers.git 5c6004e758e0c80185ef2cee93ae5c10fa342a5b
	cmake_install . -DSPIRV_HEADERS_ENABLE_TESTS=OFF -DSPIRV_HEADERS_ENABLE_INSTALL=ON
	licences spirv-headers LICENSE
}

build_xxhash() {
	checkout xxhash 2ec67cae BSD-2-Clause https://github.com/Cyan4973/xxHash.git 2ec67caeb18ec15ae60c0853174331089acddfc0
	cmake_install build/cmake -DXXHASH_BUILD_XXHSUM=OFF
	licences xxhash LICENSE
}

build_libplacebo() {
	local options=()
	checkout libplacebo e608e5b7 LGPL-2.1-or-later https://code.videolan.org/videolan/libplacebo.git e608e5b799b6515af2689fddbbed66ffae7b724c
	nested 3rdparty/Vulkan-Headers 74d8a6cb "Apache-2.0 or MIT" https://github.com/KhronosGroup/Vulkan-Headers.git 74d8a6cb930c68ef617b202c3ff3c59d919e086b
	nested 3rdparty/fast_float 97b54ca9 "MIT, Apache-2.0 or BSL-1.0" https://github.com/fastfloat/fast_float.git 97b54ca9e75f5303507699d27c6b4f4efe4641a1
	nested 3rdparty/glad 73db193f "MIT and Apache-2.0" https://github.com/Dav1dde/glad.git 73db193f853e2ee079bf3ca8a64aa2eaf6459043
	# Only the build uses these.
	clone 3rdparty/jinja https://github.com/pallets/jinja.git 15206881c006c79667fe5154fe80c01c65410679
	clone 3rdparty/markupsafe https://github.com/pallets/markupsafe.git 297fc8e356e6836a62087949245d09a28e9f1b13
	[ "$OS" != windows ] || options+=(-Dd3d11=enabled)
	meson_install -Dvulkan=enabled -Dvk-proc-addr=enabled -Dvulkan-registry="$STAGE/share/vulkan/registry/vk.xml" -Dshaderc=enabled \
		-Dglslang=disabled -Dlcms=enabled -Dxxhash=enabled -Ddemos=false -Dtests=false -Dbench=false -Dfuzz=false \
		${options[@]+"${options[@]}"}
	pc libplacebo "Libs.private: $CXXLIB"
	licences libplacebo LICENSE
}

build_avisynth() {
	checkout avisynth 5da089a5 "GPL-2.0-or-later with exception" https://github.com/AviSynth/AviSynthPlus.git 5da089a5889a69ebacc25139c7718b4ab12f3cfb
	# Its version comes from a tag.
	git -c user.name=build -c user.email=build@localhost tag -a build -m build
	cmake -S . -B out-of-tree "${CMAKE_ARGS[@]}" -DHEADERS_ONLY=ON
	cmake --build out-of-tree --target VersionGen
	cmake --install out-of-tree
	licences avisynth distrib/gpl.txt
}

build_chromaprint() {
	checkout chromaprint 3b38c100 "MIT and LGPL-2.1-or-later" https://github.com/acoustid/chromaprint.git 3b38c100022bdfb49be7797c4828a476f1621d55
	cmake_install . -DBUILD_TOOLS=OFF -DBUILD_TESTS=OFF -DFFT_LIB=kissfft -DKISSFFT_SOURCE_DIR="$PWD/src/3rdparty/kissfft"
	pc libchromaprint "Libs.private: $CXXLIB" 'Cflags.private: -DCHROMAPRINT_NODLL'
	licences chromaprint LICENSE.md
	bundled kissfft BSD-3-Clause src/3rdparty/kissfft/COPYING src/3rdparty/kissfft/LICENSES
}

# The AVS2 libraries: no assembly for ARM, and their byte order check fails on current compilers.
avs2_configure() { # options...
	local options=()
	[ "$ARCH" = x86_64 ] || options+=(--disable-asm)
	edit 's/die "endian test failed"/true/' configure
	./configure --host="${CONFIGURE_HOST:-$(cc -dumpmachine | sed 's/^arm64/aarch64/')}" --cross-prefix="$CROSS_PREFIX" --prefix="$STAGE" --disable-cli --enable-static \
		--enable-pic ${options[@]+"${options[@]}"} "$@"
	make_install
}

build_davs2() {
	checkout_history davs2 b41cf117 GPL-2.0-or-later https://github.com/pkuvcl/davs2.git b41cf117452e2d73d827f02d3e30aa20f1c721ac
	licences davs2 COPYING
	bundled_notice x86inc ISC source/common/x86/x86inc.asm
	cd build/linux
	avs2_configure
}

build_xavs2() {
	local flag=-Wno-error=incompatible-pointer-types
	checkout_history xavs2 eae1e8b9 GPL-2.0-or-later https://github.com/pkuvcl/xavs2.git eae1e8b9d12468059bdd7dee893508e470fa83d8
	licences xavs2 COPYING
	bundled_notice x86inc ISC source/common/x86/x86inc.asm
	cd build/linux
	[ "$COMPILER" != clang ] || flag="$flag -Wno-error=incompatible-function-pointer-types"
	# Assembly of Visual Studio for 32 bit x86.
	[ "$OS-$ARCH" != windows-aarch64 ] || edit 's/SYS_WINDOWS && !ARCH_X86_64/SYS_WINDOWS && defined(_M_IX86)/' ../../source/encoder/aec*.c
	avs2_configure --disable-avs --disable-swscale --disable-lavf --disable-ffms --disable-gpac --disable-lsmash \
		--extra-asflags=-w-macro-params-legacy --extra-cflags="$flag"
}

build_uavs3d() {
	checkout_history uavs3d 0e20d2c2 BSD-3-Clause https://github.com/uavs3/uavs3d.git 0e20d2c291853f196c68922a264bcd8471d75b68
	if [ "$ARCH" = aarch64 ]; then
		patches uavs3d-arm64
		edit 's/ld1( \{v12\.2d.*\[sp\])(\s*)$/st1$1$2/' source/decore/arm64/itrans_dct8_dst7_arm64.S # CRLF file, so not in the patch
		[ "$(grep -c 'st1 {v12\.2d.*\[sp\]' source/decore/arm64/itrans_dct8_dst7_arm64.S)" = 2 ] || { echo "uavs3d's itrans_dct8_dst7_arm64.S changed" >&2; exit 1; }
	fi
	cmake_install . -DCOMPILE_10BIT=1
	licences uavs3d COPYING
}

build_libdvdcss() {
	checkout libdvdcss 811ce97a GPL-2.0-or-later https://code.videolan.org/videolan/libdvdcss.git 811ce97a1d4d1c9d936f4b2707f533a9ef768251
	# No exports out of FFmpeg's libraries, here and in the next recipes.
	edit 's/SUPPORT_ATTRIBUTE_VISIBILITY_DEFAULT/SUPPORT_ATTRIBUTE_VISIBILITY_DEFAULT_DISABLED/g' meson.build
	edit 's/-DLIBDVDCSS_EXPORTS/-DLIBDVDCSS_EXPORTS_DISABLED/g' src/meson.build
	CFLAGS="$CFLAGS -Dprint_error=dvdcss_print_error -Dprint_debug=dvdcss_print_debug" \
		meson_install -Denable_docs=false -Denable_examples=false
	licences libdvdcss COPYING
}

build_libdvdread() {
	checkout libdvdread 0f30df53 GPL-2.0-or-later https://code.videolan.org/videolan/libdvdread.git 0f30df53125b564ef45903714403ce0a1e6c5e9e
	edit 's/-DDVDREAD_API_EXPORT/-DDVDREAD_API_EXPORT_DISABLED/g' src/meson.build
	CFLAGS="$CFLAGS -Dfile_open_default=libdvdread_file_open_default -Ddir_open_default=libdvdread_dir_open_default" \
		meson_install -Denable_docs=false -Dlibdvdcss=enabled
	[ "$OS" != linux ] || pc dvdread 'Cflags: -D_FILE_OFFSET_BITS=64 -D_LARGEFILE64_SOURCE'
	licences libdvdread COPYING
}

build_libdvdnav() {
	checkout libdvdnav 8147ccd3 GPL-2.0-or-later https://code.videolan.org/videolan/libdvdnav.git 8147ccd35e5aae4afdd21171cf7b6b4d8f179d28
	edit 's/SUPPORT_ATTRIBUTE_VISIBILITY_DEFAULT/SUPPORT_ATTRIBUTE_VISIBILITY_DEFAULT_DISABLED/g' meson.build
	# It must lay out bit fields as libdvdread does.
	edit "s/^.*'-mno-ms-bitfields'.*\$//" meson.build
	meson_install -Denable_docs=false -Denable_examples=false
	licences libdvdnav COPYING
}

build_libudfread() {
	checkout libudfread b0bc6957 LGPL-2.1-or-later https://code.videolan.org/videolan/libudfread.git b0bc6957e7e07d5f35391f210596d9eb71cffdd9
	edit 's/-DUDFREAD_API_EXPORT/-DUDFREAD_API_EXPORT_DISABLED/g' src/meson.build
	meson_install -Denable_examples=false
	ln -sf libudfread.pc "$STAGE/lib/pkgconfig/udfread.pc"
	licences libudfread COPYING
}

build_libbluray() {
	checkout libbluray 46135354 LGPL-2.1-or-later https://code.videolan.org/videolan/libbluray.git 4613535451af402c6d72665e8cd88be1b29c9158
	edit 's/-DBLURAY_API_EXPORT/-DBLURAY_API_EXPORT_DISABLED/g' src/meson.build
	edit "s/^.*'ssp'.*\$//" meson.build
	CPPFLAGS="${CPPFLAGS:-} -Ddec_init=libbr_dec_init" meson_install -Denable_docs=false -Denable_tools=false -Denable_devtools=false \
		-Denable_examples=false -Dbdj_jar=disabled -Dfontconfig=enabled -Dfreetype=enabled -Dlibxml2=enabled
	licences libbluray COPYING
}

build_nv_codec_headers() {
	# SDK 13.0: 13.1 needs a much newer driver. Only 13.1 knows the name of the encoder's DLL on ARM.
	local commit=ced4f8eba3ba5dd431932cba17928f0dffdaeb2b
	[ "$OS-$ARCH" != windows-aarch64 ] || commit=f2053071ea93137255b6dcf42e9b4c9e0965a44e
	checkout nv-codec-headers "${commit:0:8}" MIT https://github.com/FFmpeg/nv-codec-headers.git $commit
	make PREFIX="$STAGE" install
	licences nv-codec-headers include/ffnvcodec/nvEncodeAPI.h
}

build_amf_headers() {
	record amf-headers 57ee0cfb MIT https://github.com/GPUOpen-LibrariesAndSDKs/AMF.git 57ee0cfb0e1a08d9041f77435653794c1b012be0
	rm -rf "${SRC:?}/amf-headers"
	git init -q "$SRC/amf-headers"
	cd "$SRC/amf-headers"
	git remote add origin https://github.com/GPUOpen-LibrariesAndSDKs/AMF.git
	git sparse-checkout set --no-cone /LICENSE.txt /amf/public/include/
	retry git fetch -q --depth 1 --filter=blob:none origin 57ee0cfb0e1a08d9041f77435653794c1b012be0
	git checkout -q FETCH_HEAD
	rm -rf "${STAGE:?}/include/AMF"
	cp -R amf/public/include "$STAGE/include/AMF"
	licences amf-headers LICENSE.txt
}

build_libvpl() {
	local options=()
	checkout libvpl 412c5cff MIT https://github.com/intel/libvpl.git 412c5cffe3022d5ebb8a955c3b30afe7bd2e3929
	edit 's/^#if _MSC_VER < 1400$/#if defined(_MSC_VER) && _MSC_VER < 1400/' libvpl/src/windows/mfx_dispatcher_defs.h
	[ "$OS" != linux ] || options+=(-DMFX_MODULES_DIR=/usr/lib/$ARCH-linux-gnu)
	cmake_install . -DBUILD_TESTS=OFF -DBUILD_EXAMPLES=OFF -DINSTALL_EXAMPLES=OFF ${options[@]+"${options[@]}"}
	pc vpl "Libs.private: $CXXLIB"
	licences libvpl LICENSE
}

build_implib() {
	checkout implib a3e167cf MIT https://github.com/yugr/Implib.so.git a3e167cf978a5b8a38ec0f710d8c4331e8dcdd9a
	rm -rf "$WORK/host/implib"
	mkdir -p "$WORK/host"
	cp -R . "$WORK/host/implib"
	cp "$SCRIPTS/ffmpeg-patches/implib.c" "$WORK/host/implib/"
	licences implib LICENSE.txt
}

# Links to a library of the user's system so that it is opened at its first use and may be missing.
on_demand() { # name for the linker, shared library
	mkdir -p "on-demand/$1"
	python3 "$WORK/host/implib/implib-gen.py" --target "$ARCH-linux-gnu" --dlopen-callback on_demand_open --dlsym-callback on_demand_find \
		--outdir "on-demand/$1" "$2"
	(
		cd "on-demand/$1"
		# shellcheck disable=SC2086
		"$CC" $CFLAGS -fvisibility=hidden -c ./*.tramp.S ./*.init.c "$WORK/host/implib/implib.c"
		rm -f "$STAGE/lib/lib$1.a"
		"$AR" rcs "$STAGE/lib/lib$1.a" ./*.o
	)
}

build_libdrm() {
	checkout libdrm 33fab8cb MIT https://gitlab.freedesktop.org/mesa/drm.git 33fab8cbca7f7581e955a675597d14412702edc4
	meson_install --default-library=shared -Dudev=false -Dcairo-tests=disabled -Dman-pages=disabled -Dvalgrind=disabled -Dtests=false \
		-Dintel=disabled -Dradeon=disabled -Damdgpu=disabled -Dnouveau=disabled -Dvmwgfx=disabled -Detnaviv=disabled
	on_demand drm "$STAGE/lib/libdrm.so"
	rm "$STAGE"/lib/libdrm*.so*
	licences libdrm LICENSES/MIT.txt xf86drm.h xf86drmMode.h include/drm/drm_fourcc.h
}

build_libva() {
	checkout libva f052e984 MIT https://github.com/intel/libva.git f052e984e0c8bf10784198cc311b23c567b1367f
	licences libva COPYING
	if [ "$OS" = linux ]; then
		export PKG_CONFIG_LIBDIR=$PKG_CONFIG_LIBDIR:$SYSTEM_PKG_CONFIG
		meson_install --default-library=shared -Dprefer_static=false -Denable_docs=false -Ddisable_drm=false -Dwith_x11=yes -Dwith_glx=no -Dwith_wayland=no
		local name
		for name in va va-drm va-x11; do on_demand $name "$STAGE/lib/lib$name.so"; done
		rm "$STAGE"/lib/libva*.so*
		return
	fi
	edit 's/shared_library/library/g' va/meson.build
	if [ "$OS" = windows ]; then
		edit 's/^    char \*driver_dir;/$&\n    static char system_dir[MAX_PATH];/; s/= VA_DRIVERS_PATH;/= GetSystemDirectoryA(system_dir, MAX_PATH) ? system_dir : "";/' va/va.c
		edit 's/fopen\(SYSCONFDIR .*?\)/NULL/' va/va.c
	fi
	meson_install -Denable_docs=false -Dwith_win32=yes
}

# X11, sound and VDPAU: headers and symbol names of the build system.
build_system_libraries() {
	local package name
	for package in x11:X11 xext:Xext xv:Xv xcb:xcb xcb-shm:xcb-shm xcb-shape:xcb-shape xcb-xfixes:xcb-xfixes \
		alsa:asound libpulse:pulse vdpau:vdpau; do
		name=${package#*:}
		package=${package%:*}
		on_demand "$name" "$("$CC" -print-file-name="lib$name.so")"
		cat >"$STAGE/lib/pkgconfig/$package.pc" <<-END
			Name: $package
			Description: opened at run time
			Version: $(PKG_CONFIG_LIBDIR=$SYSTEM_PKG_CONFIG pkg-config --modversion "$package")
			Libs: -L$STAGE/lib -l$name
		END
	done
}

build_frei0r() {
	checkout frei0r f09dad3a GPL-2.0-or-later https://github.com/dyne/frei0r.git f09dad3aeb8160244febac49589e47a1513549d4
	cp include/frei0r.h "$STAGE/include/"
	licences frei0r COPYING
}

build_kvazaar() {
	checkout kvazaar ec7562da BSD-3-Clause https://github.com/ultravideo/kvazaar.git ec7562da7f5971f9fa3f984db358371e74bf3c7d
	./autogen.sh
	autotools
	pc kvazaar 'Cflags.private: -DKVZ_STATIC_LIB' 'Libs.private: -lpthread'
	licences kvazaar LICENSE
}

build_lcevcdec() {
	checkout lcevcdec e295d843 BSD-3-Clause-Clear https://github.com/v-novaltd/LCEVCdec.git e295d8438ba554bc541fb269baa9cbd567b626a8
	[ "$OS-$ARCH" != windows-aarch64 ] || patches lcevcdec-winarm
	cmake_install . -DVN_SDK_EXECUTABLES=OFF -DVN_SDK_SAMPLE_SOURCE=OFF -DVN_SDK_TRACING=OFF -DVN_SDK_METRICS=OFF \
		-DVN_SDK_SYSTEM_INSTALL=ON -DVN_SDK_PIPELINE_VULKAN=OFF -DPC_LIBS_PRIVATE="Libs.private: $CXXLIB"
	licences lcevcdec LICENSE.md COPYING licenses
}

build_aribb24() {
	checkout aribb24 5e9be272 LGPL-3.0-or-later https://github.com/nkoriyama/aribb24.git 5e9be272f96e00f15a2f3c5f8ba7e124862aec38
	patches aribb24-12 aribb24-13 aribb24-17
	# The licence changed to LGPL after 1.0.3; FFmpeg looks at the version.
	edit 's/1\.0\.3/1.0.4/' configure.ac
	autoreconf -i
	autotools
	licences aribb24 COPYING
}

build_aribcaption() {
	checkout aribcaption d59c9d64 MIT https://github.com/xqq/libaribcaption.git d59c9d6403645dd7e8098b02b887a6723b15259b
	cmake_install . -DARIBCC_SHARED_LIBRARY=OFF -DARIBCC_BUILD_TESTS=OFF -DARIBCC_USE_FREETYPE=ON -DARIBCC_USE_EMBEDDED_FREETYPE=OFF
	pc libaribcaption "Libs.private: $CXXLIB"
	licences aribcaption LICENSE
}

build_brotli() {
	checkout brotli 3dce8720 MIT https://github.com/google/brotli.git 3dce8720b74194027c7b4cf42dee5bd159786df5
	cmake_install .
	licences brotli LICENSE
}

build_libjxl() {
	local libs="$CXXLIB"
	checkout libjxl a14f4e0f BSD-3-Clause https://github.com/libjxl/libjxl.git a14f4e0ff32c07cbd19eae144c850e8bbfee2261
	nested third_party/highway 457c8917 "Apache-2.0 or BSD-3-Clause" https://github.com/google/highway.git 457c891775a7397bdb0376bb1031e6e027af1c48
	cmake_install . -DJPEGXL_ENABLE_SKCMS=OFF -DJPEGXL_FORCE_SYSTEM_LCMS2=ON -DJPEGXL_FORCE_SYSTEM_BROTLI=ON -DJPEGXL_STATIC=OFF \
		-DJPEGXL_ENABLE_TOOLS=OFF -DJPEGXL_ENABLE_VIEWERS=OFF -DJPEGXL_ENABLE_DOXYGEN=OFF -DJPEGXL_ENABLE_JPEGLI=OFF \
		-DJPEGXL_ENABLE_EXAMPLES=OFF -DJPEGXL_ENABLE_MANPAGES=OFF -DJPEGXL_ENABLE_JNI=OFF -DJPEGXL_ENABLE_PLUGINS=OFF \
		-DJPEGXL_ENABLE_DEVTOOLS=OFF -DJPEGXL_ENABLE_BENCHMARK=OFF -DJPEGXL_BUNDLE_LIBPNG=OFF -DJPEGXL_ENABLE_SJPEG=OFF
	[ "$OS" != windows ] || libs="$libs -ladvapi32"
	pc libjxl "Libs.private: $libs"
	pc libjxl_threads "Libs.private: $libs"
	pc libjxl_cms 'Requires.private: lcms2'
	licences libjxl LICENSE PATENTS AUTHORS
}

build_librist() {
	local options=()
	checkout librist a911bee8 BSD-2-Clause https://code.videolan.org/rist/librist.git a911bee8904d88beb1ccd3349ff9a3de1cadc1a6
	[ "$OS" != windows ] || options+=(-Dhave_mingw_pthreads=true)
	meson_install -Duse_mbedtls=true -Dbuiltin_mbedtls=true -Dbuilt_tools=false -Dtest=false ${options[@]+"${options[@]}"}
	licences librist COPYING
	bundled mbedtls "Apache-2.0 or GPL-2.0-or-later" contrib/mbedtls/LICENSE
	bundled_notice cJSON MIT contrib/contrib_cJSON/cjson/cJSON.c
	bundled_notice lz4 BSD-2-Clause contrib/lz4/lz4.c
}

build_libssh() {
	local libs=-lpthread options=()
	checkout libssh 5138d46f LGPL-2.1-or-later https://gitlab.com/libssh/libssh-mirror.git 5138d46fd3b844d525b05938bf55a6d0d924c8d2
	export CFLAGS="$CFLAGS -Dmd5=libssh_md5"
	[ "$OS" = windows ] || options+=(-DWITH_GSSAPI=OFF) # as on Windows, which has no Kerberos here
	cmake -S . -B out-of-tree "${CMAKE_ARGS[@]}" -DHAVE_STRNDUP=YES -DWITH_EXAMPLES=OFF -DWITH_SERVER=OFF -DWITH_SFTP=ON -DWITH_ZLIB=ON \
		${options[@]+"${options[@]}"}
	if [ "$OS" = windows ]; then
		libs='-liphlpapi -lws2_32 -lpthread'
		# MinGW-w64 has the function but declares it for C23 only.
		printf '#include <stddef.h>\nchar *strndup(const char *s, size_t c);\n' >>out-of-tree/config.h
	fi
	cmake --build out-of-tree -j "$JOBS"
	cmake --install out-of-tree
	pc libssh 'Requires.private: libssl libcrypto zlib' 'Cflags.private: -DLIBSSH_STATIC' "Libs.private: $libs"
	licences libssh COPYING
	bundled_notice bcrypt_pbkdf ISC src/external/bcrypt_pbkdf.c
	bundled_notice blowfish BSD-3-Clause src/external/blowfish.c
}

build_srt() {
	local static=OFF
	[ "$OS" != windows ] || static=ON
	checkout srt 23af65f7 MPL-2.0 https://github.com/Haivision/srt.git 23af65f7dafb0f65b80312b859f80aeece557924
	cmake_install . -DENABLE_SHARED=OFF -DENABLE_STATIC=ON -DENABLE_CXX_DEPS=ON -DUSE_STATIC_LIBSTDCXX=$static -DENABLE_ENCRYPTION=ON -DENABLE_APPS=OFF
	pc srt "Libs.private: $CXXLIB"
	licences srt LICENSE
}

build_libwebp() {
	checkout libwebp 67b8354c BSD-3-Clause https://chromium.googlesource.com/webm/libwebp 67b8354c37d21f36d6d5cdd027ca0bcf94d3243d
	# It needs what is disabled below.
	edit 's/^.*libanim_util.*\n//' examples/Makefile.am
	./autogen.sh
	autotools --enable-libwebpmux --enable-libwebpdemux --disable-libwebpextras --disable-sdl --disable-gl --disable-png \
		--disable-jpeg --disable-tiff --disable-gif
	licences libwebp COPYING PATENTS
}

build_libzmq() {
	local options=()
	checkout libzmq 46493370 MPL-2.0 https://github.com/zeromq/libzmq.git 46493370217ac135246617fa2f6ac819d8b61bfc
	[ "$OS" != windows ] || options+=(-DPOLLER=epoll -DZMQ_WIN32_WINNT=0x0601)
	cmake_install . -DBUILD_SHARED=OFF -DBUILD_STATIC=ON -DBUILD_TESTS=OFF -DENABLE_INTRINSICS=ON -DENABLE_DRAFTS=OFF -DWITH_TLS=OFF \
		-DWITH_DOCS=OFF -DENABLE_CPACK=OFF -DENABLE_NO_EXPORT=ON ${options[@]+"${options[@]}"}
	pc libzmq 'Cflags.private: -DZMQ_NO_EXPORT -DZMQ_STATIC'
	[ "$OS" != windows ] || pc libzmq 'Libs.private: -lws2_32 -liphlpapi'
	[ "$OS-$ARCH" != windows-aarch64 ] || pc libzmq 'Libs.private: -lpthread' # GCC adds it by itself
	licences libzmq LICENSE
	[ "$OS" != windows ] || bundled wepoll BSD-2-Clause external/wepoll/license.txt
}

build_lv2() {
	local options=() libdir=/usr/lib/$ARCH-linux-gnu
	[ "$OS" != linux ] || options+=("-Ddefault_lv2_path=~/.lv2:/usr/local/lib/lv2:/usr/local/lib64/lv2:$libdir/lv2:/usr/lib64/lv2:/usr/lib/lv2")
	checkout lv2 3c57dae6 ISC https://github.com/lv2/lv2.git 3c57dae600a5ad8d05acd53ee3490f7d91cb7be6
	meson_install -Ddocs=disabled -Dtests=disabled -Donline_docs=false
	licences lv2 COPYING
	checkout serd b621b0bc ISC https://github.com/drobilla/serd.git b621b0bc790d1e8102d3138ead16b974ddda8432
	meson_install -Ddocs=disabled -Dtools=disabled -Dtests=disabled
	licences serd COPYING
	checkout zix 17d63239 ISC https://github.com/drobilla/zix.git 17d632393f5addb6fa24dda2927b96515407cca7
	meson_install -Ddocs=disabled -Dbenchmarks=disabled -Dtests=disabled -Dtests_cpp=disabled
	licences zix COPYING
	checkout sord 4b5232bb ISC https://github.com/drobilla/sord.git 4b5232bb91e7f2f1b84df384494d073fabbcd312
	meson_install -Ddocs=disabled -Dtools=disabled -Dtests=disabled
	licences sord COPYING
	checkout sratom 9e8ee84e ISC https://github.com/lv2/sratom.git 9e8ee84eed502e6030ce8bb49694fd28542b08fc
	meson_install -Ddocs=disabled -Dtests=disabled
	licences sratom COPYING
	checkout lilv 4b8f3005 ISC https://github.com/lv2/lilv.git 4b8f30055fa5cb4134a2eb45fc1555bc04289314
	meson_install -Ddocs=disabled -Dtools=disabled -Dtests=disabled -Dbindings_py=disabled ${options[@]+"${options[@]}"}
	licences lilv COPYING
}

build_openal() {
	if [ "$OS" = linux ]; then
		export PKG_CONFIG_LIBDIR=$PKG_CONFIG_LIBDIR:$SYSTEM_PKG_CONFIG
		system_headers libspa-0.2-dev libpipewire-0.3-dev libpulse-dev libasound2-dev
	fi
	checkout openal 0609c8df LGPL-2.0-or-later https://github.com/kcat/openal-soft.git 0609c8df5848040a13d67d790ac65ed95fad265f
	# C++ modules do not go with -include.
	CFLAGS="$CFLAGS -include stdlib.h" CXXFLAGS="$CXXFLAGS -include cstdlib" \
		cmake_install . -DLIBTYPE=STATIC -DALSOFT_UTILS=OFF -DALSOFT_EXAMPLES=OFF -DALSOFT_ENABLE_MODULES=OFF
	pc openal "Libs.private: $CXXLIB"
	[ "$OS" != windows ] || pc openal 'Libs.private: -lole32 -luuid'
	bundled fmt MIT fmt-11.2.0/LICENSE
	bundled gsl MIT gsl/LICENSE
	licences openal COPYING LICENSE-pffft LICENSE.Apache-2.0.txt LICENSE.BSD-3-Clause.txt
}

build_openapv() {
	checkout_history openapv 3f029139 BSD-3-Clause https://github.com/AcademySoftwareFoundation/openapv.git 3f0291391dbb1fbc27229b2543aad4ce778b0d72
	cmake_install . -DOAPV_BUILD_SHARED_LIB=OFF -DOAPV_BUILD_APPS=OFF -DENABLE_TESTS=OFF
	# With it the header declares imports from a DLL.
	rm -f "$STAGE/include/oapv/oapv_exports.h"
	licences openapv LICENSE
}

build_openh264() {
	local system=$OS arch=$ARCH
	checkout openh264 1bca6231 BSD-2-Clause https://github.com/cisco/openh264.git 1bca62311e447fd9c39fc93de2c4b96cd5ce971c
	case $OS in
	windows) system=mingw_nt ;;
	macos) system=darwin ;;
	esac
	[ "$OS-$ARCH" != macos-aarch64 ] || arch=arm64
	make -j"$JOBS" PREFIX="$STAGE" INCLUDE_PREFIX="$STAGE/include/wels" BUILDTYPE=Release DEBUGSYMBOLS=False LIBDIR_NAME=lib \
		CC="$CC" CXX="$CXX" AR="$AR" OS="$system" ARCH="$arch" install-static
	licences openh264 LICENSE
}

build_openjpeg() {
	checkout openjpeg 8314119b BSD-2-Clause https://github.com/uclouvain/openjpeg.git 8314119b067c0fc77834731168daaebd379fdb12
	cmake_install . -DBUILD_PKGCONFIG_FILES=ON -DBUILD_CODEC=OFF -DWITH_ASTYLE=OFF
	licences openjpeg LICENSE
}

build_rav1e() {
	local options=() name=${RUST_TARGET//-/_}
	checkout rav1e 31435de9 BSD-2-Clause https://github.com/xiph/rav1e.git 31435de9d76fddd38f6dcc31d4014574cebb2092
	vendor_crates rav1e --features capi
	[ "$OS" != windows ] || options+=(--crt-static)
	export "AR_$name=$AR" "RANLIB_$name=$RANLIB" "CC_$name=$CC" "CXX_$name=$CXX" "CFLAGS_$name=$CFLAGS" "CXXFLAGS_$name=$CXXFLAGS"
	for_host cargo cinstall --locked --release --prefix="$STAGE" --libdir="$STAGE/lib" --target="$RUST_TARGET" --library-type=staticlib \
		${options[@]+"${options[@]}"}
	licences rav1e LICENSE PATENTS
	bundled_notice x86inc ISC src/ext/x86/x86inc.asm
}

build_fftw() {
	local options=()
	fetch fftw 3.3.10 GPL-2.0-or-later https://www.fftw.org/fftw-3.3.10.tar.gz \
		56c932549852cddcfafdab3820b0200c7742675be92179e59e6215b340e26467
	[ "$ARCH" != x86_64 ] || options+=(--enable-sse2 --enable-avx --enable-avx2 --with-incoming-stack-boundary=2)
	[ "$ARCH" != aarch64 ] || options+=(--enable-neon)
	# It takes Apple Silicon for 32 bit ARM.
	[ "$OS-$ARCH" != macos-aarch64 ] || options+=(--build="aarch64-apple-darwin$(uname -r)")
	edit 's/windows\.h/process.h/; s/(FFTW_CC "\$CC) \$CFLAGS/$1/' configure
	autotools --disable-fortran --disable-doc --with-our-malloc --enable-threads --with-combined-threads ${options[@]+"${options[@]}"}
	licences fftw COPYING COPYRIGHT
}

build_libsamplerate() {
	checkout libsamplerate 0844c208 BSD-2-Clause https://github.com/libsndfile/libsamplerate.git 0844c208f683527c08ea8a80acc13b398aa9c8bf
	cmake_install . -DLIBSAMPLERATE_EXAMPLES=OFF -DLIBSAMPLERATE_INSTALL=YES
	licences libsamplerate COPYING
}

build_rubberband() {
	checkout rubberband e4296ac8 GPL-2.0-or-later https://github.com/breakfastquay/rubberband.git e4296ac80b1170018a110bc326fd0d45a0eb27d6
	edit 's/^#include "sysutils.h"$/$&\n#include <stddef.h>/' src/common/mathmisc.h
	meson_install -Dfft=fftw -Dresampler=libsamplerate -Djni=disabled
	licences rubberband COPYING
}

build_sdl2() {
	checkout sdl2 fe30456e Zlib https://github.com/libsdl-org/SDL.git fe30456e94e89ef2cab50172121bffb7f7f50830
	local options=()
	if [ "$OS" = linux ]; then
		export PKG_CONFIG_LIBDIR=$PKG_CONFIG_LIBDIR:$SYSTEM_PKG_CONFIG
		options+=(-DSDL_X11=ON -DSDL_WAYLAND=ON -DSDL_KMSDRM=ON -DSDL_ALSA=ON -DSDL_PULSEAUDIO=ON -DSDL_PIPEWIRE=ON)
	fi
	cmake_install . -DSDL_SHARED=OFF -DSDL_STATIC=ON -DSDL_STATIC_PIC=ON -DSDL_TEST=OFF -DSDL_CCACHE=OFF -DSDL_LIBSAMPLERATE=ON \
		-DSDL_LIBSAMPLERATE_SHARED=OFF ${options[@]+"${options[@]}"}
	edit 's/-Wl,--no-undefined.*//; s/ -mwindows//g; s/ -lSDL2main//g; s/ -Dmain=SDL_main//g; s/ -lSDL2\b//g; s/^Libs: /Libs: -lSDL2 /' \
		"$STAGE/lib/pkgconfig/sdl2.pc"
	pc sdl2 'Requires: samplerate'
	licences sdl2 LICENSE.txt
	if [ "$OS" = linux ]; then
		system_headers libwayland-dev
		bundled_notice edid MIT src/video/x11/edid-parse.c
		bundled_notice keysyms MIT src/events/imKStoUCS.c
		sed -n '/<copyright>/,/<\/copyright>/p' wayland-protocols/*.xml >notices/wayland-protocols.txt
		bundled wayland-protocols MIT notices/wayland-protocols.txt
	fi
	bundled yuv2rgb BSD-3-Clause src/video/yuv2rgb/LICENSE
	bundled hidapi "BSD-3-Clause or GPL-3.0-only" src/hidapi/LICENSE.txt src/hidapi/LICENSE-bsd.txt
}

build_snappy() {
	checkout snappy 94660645 BSD-3-Clause https://github.com/google/snappy.git 946606459314e55d029c85f9a8c46f8809467f0f
	cmake_install . -DSNAPPY_BUILD_TESTS=OFF -DSNAPPY_BUILD_BENCHMARKS=OFF -DSNAPPY_FUZZING_BUILD=OFF -DSNAPPY_REQUIRE_AVX=OFF -DSNAPPY_REQUIRE_AVX2=OFF
	licences snappy COPYING
}

build_soxr() {
	checkout soxr 945b592b LGPL-2.1-or-later https://git.code.sf.net/p/soxr/code 945b592b70470e29f917f4de89b4281fbbd540c0
	edit 's/NOT WIN32/1/g' src/CMakeLists.txt
	cmake_install . -DWITH_OPENMP=ON ${OPENMP[@]+"${OPENMP[@]}"} -DBUILD_TESTS=OFF -DBUILD_EXAMPLES=OFF
	pc soxr "Libs.private: $OPENMP_LIB"
	licences soxr LICENCE COPYING.LGPL
}

build_vapoursynth() {
	checkout vapoursynth R82 LGPL-2.1-or-later https://github.com/vapoursynth/vapoursynth.git e0fadcc1c8977e99b11ce2e478996a867a939874
	mkdir -p "$STAGE/include/vapoursynth"
	cp include/*.h "$STAGE/include/vapoursynth/"
	licences vapoursynth COPYING.LESSER
}

build_vidstab() {
	local options=()
	checkout vidstab e2445c40 GPL-2.0-or-later https://github.com/georgmartius/vid.stab.git e2445c4081658318223762a696eb1c645c2d7168
	[ "$ARCH" = x86_64 ] || options+=(-DSSE2_FOUND=FALSE)
	cmake_install . -DUSE_OMP=ON ${OPENMP[@]+"${OPENMP[@]}"} ${options[@]+"${options[@]}"}
	[ "$COMPILER" != clang ] || edit 's/-Xclang -fopenmp -I\S*|-fopenmp=libomp/-lomp/g' "$STAGE/lib/pkgconfig/vidstab.pc"
	[ "$OS" != linux ] || pc vidstab 'Libs.private: -ldl'
	licences vidstab LICENSE
}

build_vvenc() {
	local options=()
	checkout vvenc 7804c92e BSD-3-Clause-Clear https://github.com/fraunhoferhhi/vvenc.git 7804c92e133983e5d81c88d0ae642201d73ee457
	[ "$ARCH" != aarch64 ] || options+=(-DVVENC_ENABLE_ARM_SIMD=ON)
	cmake_install . -DVVENC_LIBRARY_ONLY=ON -DVVENC_ENABLE_WERROR=OFF -DVVENC_ENABLE_LINK_TIME_OPT=OFF -DEXTRALIBS="$CXXLIB" \
		${options[@]+"${options[@]}"}
	licences vvenc LICENSE.txt
	bundled VTM BSD-3-Clause thirdparty/VTM_license.txt
	bundled simde MIT thirdparty/simde/COPYING
}

build_xvid() {
	local tree=fbebd482199a210b550e227826fa75b033d5808e7ed0f9940b5b1cc03528541d
	record xvid r2204 GPL-2.0-or-later https://svn.xvid.org/trunk/xvidcore "$tree (of the list of the files' sha256)"
	rm -rf "${SRC:?}/xvid"
	retry svn export -q --force --non-interactive --username anonymous --password '' https://svn.xvid.org/trunk/xvidcore@2204 "$SRC/xvid"
	[ "$(tree_sha256 "$SRC/xvid")" = "$tree" ] || { echo "checksum mismatch: xvid" >&2; exit 1; }
	cd "$SRC/xvid/build/generic"
	# It cannot read a compiler version of two digits.
	edit 's/GCC_MAJOR=.*/GCC_MAJOR=10/; s/GCC_MINOR=.*/GCC_MINOR=0/' configure.in
	./bootstrap.sh
	./configure ${CONFIGURE_HOST:+--host="$CONFIGURE_HOST"} --prefix="$STAGE"
	make_install
	rm -f "$STAGE"/bin/libxvidcore.dll "$STAGE"/lib/libxvidcore.{dll.a,so*,*dylib}
	licences xvid ../../LICENSE
}

build_pcre2() {
	checkout pcre2 49d26bca BSD-3-Clause https://github.com/PCRE2Project/pcre2.git 49d26bca00694ae940adde6d8bd056d8bfc168fa
	./autogen.sh
	autotools --enable-pcre2-8 --enable-unicode --disable-pcre2-16 --disable-pcre2-32 --disable-pcre2grep-libz \
		--disable-pcre2grep-libbz2 --disable-pcre2test-libedit --disable-pcre2test-libreadline
	licences pcre2 LICENCE.md
}

build_libffi() {
	checkout libffi de7afe7a MIT https://github.com/libffi/libffi.git de7afe7aa9e8ab7ac36429428a7222caae1e7988
	./autogen.sh
	autotools --disable-docs --disable-multi-os-directory
	licences libffi LICENSE
}

build_glib() {
	local options=()
	checkout glib 5cf92458 LGPL-2.1-or-later https://github.com/GNOME/glib.git 5cf924587ed152260d85c6ca8733546bcad5ee42
	nested subprojects/gvdb 93b98916 LGPL-2.1-or-later https://github.com/GNOME/gvdb.git 93b9891602b0428e1303ba6e94b46de6a11314f8
	if [ "$OS" != linux ]; then
		record proxy-libintl 0.5 LGPL-2.0-or-later https://github.com/frida/proxy-libintl/archive/refs/tags/0.5.tar.gz \
			f7a1cbd7579baaf575c66f9d99fb6295e9b0684a28b095967cfda17857595303
		unpack proxy-libintl 0.5 https://github.com/frida/proxy-libintl/archive/refs/tags/0.5.tar.gz \
			f7a1cbd7579baaf575c66f9d99fb6295e9b0684a28b095967cfda17857595303 "$PWD/subprojects/proxy-libintl-0.5"
		licences proxy-libintl subprojects/proxy-libintl-0.5/COPYING
	fi
	# Slow at every start, and done on demand too.
	edit 's/^.*gio_win32_appinfo_init.*\n//' gio/giomodule.c
	[ "$OS" = windows ] || edit 's/^install_emptydir\(glib_giomodulesdir\)//' gio/meson.build
	if [ "$OS" = linux ]; then
		edit "s{glib_prefix / multiarch_libexecdir / 'gio-launch-desktop'}{'/usr/lib/$ARCH-linux-gnu/glib-2.0/gio-launch-desktop'}" gio/meson.build
		# The modules of the system belong to its own glib.
		options+=(-Dgio_module_dir=/nonexistent -Dcharsetalias_dir=/usr/lib --localedir=/usr/share/locale)
	fi
	if [ "$OS" = macos ]; then
		# In the macOS 27 SDK but not in macOS 13.
		edit "s/^ *'pipe2',\n//" meson.build
		# iconv as in fontconfig; no folders of this machine.
		options+=(-Dprefer_static=false --force-fallback-for=intl -Dgio_module_dir=/usr/lib/gio/modules
			-Dcharsetalias_dir=/usr/lib --localedir=/usr/share/locale)
	fi
	meson_install -Dtests=false -Dinstalled_tests=false -Dglib_debug=disabled -Dnls=disabled -Dintrospection=disabled -Ddocumentation=false \
		-Dman-pages=disabled -Dsysprof=disabled -Dlibelf=disabled -Dmultiarch=false -Dbsymbolic_functions=false -Dselinux=disabled \
		-Dlibmount=disabled -Ddtrace=disabled -Dsystemtap=disabled ${options[@]+"${options[@]}"}
	licences glib COPYING
}

build_pixman() {
	checkout pixman b88b92e5 MIT https://gitlab.freedesktop.org/pixman/pixman.git b88b92e512a33a222e08352e87ff90a57d33c7b5
	meson_install -Dgtk=disabled -Dlibpng=disabled -Dopenmp=disabled -Dtests=disabled -Ddemos=disabled
	licences pixman COPYING
}

build_cairo() {
	checkout cairo 07adef44 "LGPL-2.1-only or MPL-1.1" https://gitlab.freedesktop.org/cairo/cairo.git 07adef44b00a9765e9bdb92c4e6f3772debc83c2
	edit 's/__attribute__\(\(__visibility__\("default"\)\)\)//' src/cairo.h
	meson_install -Dglib=enabled -Dpng=enabled -Dzlib=enabled -Dfreetype=enabled -Dfontconfig=enabled -Dxlib=disabled -Dxcb=disabled \
		-Dxlib-xcb=disabled -Dtee=disabled -Dlzo=disabled -Dspectre=disabled -Dsymbol-lookup=disabled -Dgtk2-utils=disabled \
		-Dtests=disabled -Dgtk_doc=false
	[ "$OS" != windows ] || pc cairo 'Cflags: -DCAIRO_WIN32_STATIC_BUILD' "Libs: -lole32 $CXXLIB"
	licences cairo COPYING COPYING-LGPL-2.1 COPYING-MPL-1.1
}

build_pango() {
	checkout pango 6bd640fd LGPL-2.0-or-later https://github.com/GNOME/pango.git 6bd640fdbdfe4d751cc17e0fff25caa6a372d303
	[ "$OS" = windows ] || edit "s{'-DLIBDIR=.*?pango_libdir\)}{'-DLIBDIR=\"/usr/lib\"'}" pango/meson.build
	# clang fails on it.
	edit "s/^\\s*'-Werror=unused-but-set-variable'.*\\n//" meson.build
	meson_install -Dcairo=enabled -Dfreetype=enabled -Dfontconfig=enabled -Dlibthai=disabled -Dxft=disabled -Dsysprof=disabled \
		-Dintrospection=disabled -Ddocumentation=false -Dman-pages=false -Dbuild-testsuite=false -Dbuild-examples=false
	licences pango COPYING
	bundled_notice emoji-segmenter Apache-2.0 pango/emoji_presentation_scanner.rl
}

build_librsvg() {
	checkout librsvg a6ab2529 LGPL-2.1-or-later https://github.com/GNOME/librsvg.git a6ab2529560de5e17551a9ca3ed9e8a9b9bc9a2e
	vendor_crates librsvg -p librsvg-c --features avif,capi
	edit "s/^.*'(PKG_CONFIG_ALL_STATIC|SYSTEM_DEPS_LINK)'.*\\n//" meson.build
	CARGO_NET_OFFLINE=true meson_install -Dtriplet="$RUST_TARGET" -Db_lto=false -Davif=enabled -Dpixbuf=disabled -Dpixbuf-loader=disabled \
		-Drsvg-convert=disabled -Dintrospection=disabled -Dvala=disabled -Ddocs=disabled -Dtests=false
	licences librsvg COPYING.LIB
}

global_symbols() { # library
	"$NM" --defined-only "$1" 2>/dev/null | awk '$2 ~ /^[A-Z]$/ { print $3 }' | sort -u
}

# librsvg and rav1e both bring Rust's standard library.
build_rust_symbols() {
	local rsvg=$STAGE/lib/librsvg-2.a members member
	mkdir -p "$SRC/rust-symbols"
	cd "$SRC/rust-symbols"
	if [ "$OS" = macos ]; then # it has no objcopy
		# Xcode 26 refuses to export hidden symbols, so no wildcard.
		# nm fails on the bitcode of Rust's own library.
		{ xcrun nm -gUm "$STAGE/lib/librav1e.a" 2>/dev/null || true; } | awk '/ external _rav1e_/ && !/private external/ {print $NF}' | sort -u >exports.txt
		[ -s exports.txt ] || { echo "no public rav1e symbols" >&2; exit 1; }
		cc -r -nostdlib -Wl,-force_load,"$STAGE/lib/librav1e.a" -Wl,-exported_symbols_list,exports.txt -o rav1e.o
		xcrun libtool -static -o librav1e.a rav1e.o
		mv librav1e.a "$STAGE/lib/librav1e.a"
		return
	fi
	cp "$rsvg" rsvg.a
	LC_ALL=C comm -12 <(LC_ALL=C global_symbols "$STAGE/lib/librav1e.a") <(LC_ALL=C global_symbols rsvg.a) | awk '{
		prefix = ""; base = $1
		if (sub(/^__imp_/, "", base)) prefix = "__imp_"
		if (base ~ /^_(R|ZN)/ || base == "rust_eh_personality") print $1 " " prefix "rsvg_" base
	}' >rename.map
	if [ ! -s rename.map ]; then
		[ "$(global_symbols rsvg.a | grep -c '^rsvg_rust_eh_personality$')" = 1 ] || { echo "no Rust symbols in common" >&2; exit 1; }
		return 0 # renamed already
	fi
	members=$("$AR" t rsvg.a | grep '\.rcgu\.o$')
	# shellcheck disable=SC2086
	"$AR" x rsvg.a $members
	for member in $members; do "$OBJCOPY" --redefine-syms=rename.map "$member"; done
	# shellcheck disable=SC2086
	"$AR" r rsvg.a $members
	"$RANLIB" rsvg.a
	mv rsvg.a "$rsvg"
}

LIBRARIES=(zlib bzip2)
[ "$OS" != macos ] || LIBRARIES+=(libomp moltenvk)
[ "$OS" != windows ] || LIBRARIES+=(libiconv)
LIBRARIES+=(gmp xz libxml2 openssl libpng brotli fribidi freetype_harfbuzz fontconfig lcms2 libunibreak libass
	libogg libvorbis libtheora opus lame twolame opencore_amr openmpt gme
	zimg dav1d libvpx svt_av1 x265 x264 vmaf aom avisynth davs2 xavs2 uavs3d kvazaar openapv openh264 openjpeg vvenc xvid
	vulkan shaderc spirv_cross spirv_headers xxhash libplacebo
	chromaprint frei0r lcevcdec aribb24 aribcaption libjxl libwebp libdvdcss libdvdread libdvdnav libudfread libbluray
	librist libssh srt libzmq lv2 openal fftw libsamplerate rubberband sdl2 snappy soxr vapoursynth vidstab
	pcre2 libffi glib pixman cairo pango librsvg rav1e rust_symbols)
[ "$OS" = macos ] || LIBRARIES+=(opencl nv_codec_headers amf_headers)
[ "$OS-$ARCH" != windows-x86_64 ] && [ "$OS-$ARCH" != linux-x86_64 ] || LIBRARIES+=(libvpl)
[ "$OS" != windows ] || LIBRARIES+=(libva)
[ "$OS" != linux ] || LIBRARIES+=(implib libdrm libva system_libraries)

FFMPEG_OPTIONS=(--enable-gpl --enable-version3 --disable-autodetect --disable-doc --disable-debug
	--enable-zlib --enable-bzlib --enable-lzma --enable-iconv --enable-gmp --enable-libxml2
	--enable-libfreetype --enable-libharfbuzz --enable-libfribidi --enable-fontconfig --enable-libass
	--enable-libaribb24 --enable-libaribcaption --enable-librsvg --enable-lcms2
	--enable-opencl --enable-vulkan --enable-libshaderc --enable-libplacebo
	--enable-libx264 --enable-libx265 --enable-libsvtav1 --enable-libvpx --enable-libdav1d --enable-libaom --enable-librav1e
	--enable-libdavs2 --enable-libxavs2 --enable-libuavs3d --enable-libkvazaar --enable-liboapv --enable-libopenh264
	--enable-libopenjpeg --enable-libjxl --enable-libwebp --enable-libvvenc --enable-libxvid --enable-libtheora --enable-libsnappy
	--enable-libmp3lame --enable-libopus --enable-libvorbis --enable-libtwolame --enable-libopencore-amrnb --enable-libopencore-amrwb
	--enable-libopenmpt --enable-libgme --enable-libsoxr --enable-librubberband --enable-chromaprint --enable-lv2 --enable-openal
	--enable-libzimg --enable-libvmaf --enable-libvidstab --enable-frei0r --enable-liblcevc-dec --enable-avisynth --enable-vapoursynth
	--enable-libdvdread --enable-libdvdnav --enable-libbluray --enable-librist --enable-libsrt --enable-libssh --enable-libzmq
	--enable-sdl2 --enable-ffplay)
case $OS in
windows)
	FFMPEG_OPTIONS+=(--enable-w32threads --enable-schannel --enable-mediafoundation --enable-d3d11va --enable-d3d12va --enable-dxva2
		--extra-cflags=-DLIBTWOLAME_STATIC)
	;;
macos) FFMPEG_OPTIONS+=(--enable-pthreads --enable-videotoolbox --enable-audiotoolbox --enable-openssl
	--enable-appkit --enable-avfoundation --enable-coreimage --enable-metal) ;;
linux) FFMPEG_OPTIONS+=(--enable-pthreads --enable-openssl --enable-libdrm --enable-vdpau --enable-v4l2-m2m
	--enable-xlib --enable-libxcb --enable-libxcb-shm --enable-libxcb-shape --enable-libxcb-xfixes --enable-alsa --enable-libpulse) ;;
esac
[ "$OS" = macos ] || FFMPEG_OPTIONS+=(--enable-vaapi --enable-ffnvcodec --enable-nvenc --enable-nvdec --enable-cuvid --enable-cuda-llvm --enable-amf)
[ "$OS-$ARCH" != windows-x86_64 ] && [ "$OS-$ARCH" != linux-x86_64 ] || FFMPEG_OPTIONS+=(--enable-libvpl)

fetch_ffmpeg() {
	fetch ffmpeg 8.1.4 GPL-3.0-or-later https://ffmpeg.org/releases/ffmpeg-8.1.4.tar.xz \
		8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
	# macOS looks for a bare name in the current folder too.
	if [ "$OS" = macos ]; then
		edit 's{(_NAME) "lib}{$1 "/usr/local/lib/lib}; s{"(libvulkan\.1\.dylib)"}{"/usr/local/lib/$1"}; s{"libvulkan(\.dylib)"}{"\@loader_path/libMoltenVK$1"};
			s{^\s*"libMoltenVK\.dylib",\n}{}' libavutil/hwcontext_vulkan.c libavformat/avisynth.c libavformat/vapoursynth.c
		[ "$(cat libavutil/hwcontext_vulkan.c libavformat/{avisynth,vapoursynth}.c | grep -cE '"(@loader_path|/usr/local/lib)/lib')" = 4 ] ||
			{ echo "FFmpeg's library names changed" >&2; exit 1; }
	fi
	if [ "$OS-$ARCH" = windows-aarch64 ]; then
		patch -p1 <"$SCRIPTS/ffmpeg-patches/ffmpeg-winarm-ffnvcodec.patch"
		patch -p1 <"$SCRIPTS/ffmpeg-patches/ffmpeg-winarm-scale-cuda.patch"
		patch -p1 <"$SCRIPTS/ffmpeg-patches/ffmpeg-winarm-stack.patch"
	fi
	licences ffmpeg COPYING.GPLv3 COPYING.GPLv2 LICENSE.md
}

# What a library is built from: its recipe and patches, the helpers, the flags, and (through the previous
# stamp) all that comes before it.
stamp_of() { # library, previous stamp
	{
		echo "$2" "$CFLAGS" "$CXXFLAGS" "$LDFLAGS" "${CMAKE_ARGS[@]}" "${MESON_ARGS[@]}"
		env | grep RUSTFLAGS | LC_ALL=C sort
		"$CC" --version
		(cd "$WORK" && rustc -vV)
		cat "$WORK/toolchain.cmake" "$WORK/cross.txt" ${RUNTIME:+"$RUNTIME/commit"} 2>/dev/null || true
		declare -f "build_$1" $(declare -F | awk '$3 !~ /^build_/ { print $3 }')
		cat "$SCRIPTS/ffmpeg-patches/$1"[.-]* 2>/dev/null || true
	} | cksum | cut -d' ' -f1
}

# Skips what an earlier run built from the same.
build_libraries() {
	local library sum='' stamp stamps=()
	mkdir -p "$WORK/dl" "$WORK/done" "$STAGE/include" "$STAGE/lib/pkgconfig" "$LIC"
	for library in "${LIBRARIES[@]}"; do
		sum=$(stamp_of "$library" "$sum")
		stamp=$WORK/done/$library-$sum
		stamps+=("$stamp")
		[ ! -f "$stamp" ] || continue
		echo "=== $library"
		rm -f "$WORK/done/$library"-*
		rm -rf "${SRC:?}"
		mkdir -p "$SRC"
		: >"$WORK/done/.sources"
		(
			RECORD=$WORK/done/.sources
			"build_$library"
		)
		rm -f "$STAGE"/lib/*.la
		# FFmpeg's configure moves only -l options behind the objects that need them.
		edit 's{(?<=\s)/\S*/lib([^/\s]+?)(\.dll)?\.(a|tbd)(?=\s)}{-l$1}g' "$STAGE"/lib/pkgconfig/*.pc
		[ "$CXXLIB" != -lc++ ] || edit 's/-lstdc\+\+/-lc++/g' "$STAGE"/lib/pkgconfig/*.pc
		mv "$WORK/done/.sources" "$stamp"
	done
	cat "${stamps[@]}" >>"$RECORD"
}
