# Build, test and package SharpCut on Linux, x64 or arm64 (the architecture of the machine). See docs/DEVELOPMENT.md.
ARG UBUNTU=24.04
FROM ubuntu:${UBUNTU}
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    build-essential clang libclang-dev pkg-config curl ca-certificates git perl gettext nasm xz-utils \
    libx264-dev libx265-dev libsvtav1enc-dev libvpx-dev libdav1d-dev libopus-dev libvorbis-dev \
    libmp3lame-dev libzimg-dev zlib1g-dev libbz2-dev libssl-dev \
    libasound2-dev libfontconfig-dev libxkbcommon-dev libwayland-dev libgtk-3-dev libudev-dev \
    libva-dev libdrm-dev libffmpeg-nvenc-dev \
    patchelf binutils file
# Ubuntu's FFmpeg is too old (26.04 has 8.0); this is the release the macOS build pins.
RUN curl -fL --retry 3 -o /tmp/ffmpeg.tar.xz https://ffmpeg.org/releases/ffmpeg-8.1.4.tar.xz \
    && echo "8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac  /tmp/ffmpeg.tar.xz" | sha256sum -c - \
    && mkdir /tmp/ffmpeg && tar xf /tmp/ffmpeg.tar.xz -C /tmp/ffmpeg --strip-components 1 && cd /tmp/ffmpeg \
    && ./configure --prefix=/usr/local --enable-shared --disable-static --enable-gpl --enable-version3 \
        --disable-autodetect --disable-doc --disable-debug --disable-ffplay --enable-pthreads \
        --enable-zlib --enable-bzlib --enable-iconv --enable-openssl \
        --enable-libzimg --enable-libx264 --enable-libx265 --enable-libsvtav1 --enable-libvpx \
        --enable-libdav1d --enable-libmp3lame --enable-libopus --enable-libvorbis \
        --enable-vaapi --enable-libdrm --enable-ffnvcodec --enable-nvenc \
    && make -j"$(nproc)" && make install && ldconfig \
    && mkdir -p /usr/local/licenses/ffmpeg && cp COPYING.GPLv3 COPYING.GPLv2 LICENSE.md /usr/local/licenses/ffmpeg/ \
    && printf 'ffmpeg 8.1.4 (GPL v3)\n  source: https://ffmpeg.org/releases/ffmpeg-8.1.4.tar.xz\n  sha256: 8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac\n  build: packaging/linux/Dockerfile in the SharpCut source\n' >/usr/local/licenses/LIBRARY-SOURCES.txt \
    && cp /usr/share/doc/libffmpeg-nvenc-dev/copyright /usr/local/licenses/ffmpeg/nv-codec-headers.txt \
    && dpkg-query -W -f='nv-codec-headers ${source:Version} (MIT, headers compiled into FFmpeg)\n  source: https://launchpad.net/ubuntu/+source/${source:Package}/${source:Version}\n' \
        libffmpeg-nvenc-dev >>/usr/local/licenses/LIBRARY-SOURCES.txt \
    && rm -rf /tmp/ffmpeg /tmp/ffmpeg.tar.xz
# appimagetool, and the runtime it puts in front of the AppImage. packaging/linux/appimage-runtime/ has
# the runtime's licences and names its checksum. appimagetool is an AppImage and a container has no FUSE.
ENV APPIMAGE_EXTRACT_AND_RUN=1
RUN arch=$(uname -m) \
    && case $arch in \
        x86_64) tool=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 \
            runtime=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;; \
        aarch64) tool=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158 \
            runtime=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;; \
        *) echo "no pinned appimagetool for $arch" >&2; exit 1 ;; \
    esac \
    && curl -fL --retry 3 -o /usr/local/bin/appimagetool \
        "https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-$arch.AppImage" \
    && echo "$tool  /usr/local/bin/appimagetool" | sha256sum -c - \
    && chmod 755 /usr/local/bin/appimagetool \
    && mkdir -p /usr/local/lib/appimage \
    && curl -fL --retry 3 -o "/usr/local/lib/appimage/runtime-$arch" \
        "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-$arch" \
    && echo "$runtime  /usr/local/lib/appimage/runtime-$arch" | sha256sum -c -
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
# Same version as rust-toolchain.toml. World writable so the container can run as any user.
RUN curl --proto =https --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --default-toolchain 1.100 -c clippy -c rustfmt \
    && chmod -R a+rwX /opt/rustup /opt/cargo
WORKDIR /src
