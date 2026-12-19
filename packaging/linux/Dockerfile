# Build and test SharpCut on Linux x64. See docs/DEVELOPMENT.md.
FROM ubuntu:26.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    build-essential clang libclang-dev pkg-config curl ca-certificates git perl gettext nasm xz-utils \
    libx264-dev libx265-dev libsvtav1enc-dev libvpx-dev libdav1d-dev libopus-dev libvorbis-dev \
    libmp3lame-dev libzimg-dev zlib1g-dev libbz2-dev libssl-dev \
    libasound2-dev libfontconfig-dev libxkbcommon-dev libwayland-dev libgtk-3-dev libudev-dev
# Ubuntu has FFmpeg 8.0; this is the release the macOS build pins.
RUN curl -fL --retry 3 -o /tmp/ffmpeg.tar.xz https://ffmpeg.org/releases/ffmpeg-8.1.4.tar.xz \
    && echo "8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac  /tmp/ffmpeg.tar.xz" | sha256sum -c - \
    && mkdir /tmp/ffmpeg && tar xf /tmp/ffmpeg.tar.xz -C /tmp/ffmpeg --strip-components 1 && cd /tmp/ffmpeg \
    && ./configure --prefix=/usr/local --enable-shared --disable-static --enable-gpl --enable-version3 \
        --disable-autodetect --disable-doc --disable-debug --disable-ffplay --enable-pthreads \
        --enable-zlib --enable-bzlib --enable-iconv --enable-openssl \
        --enable-libzimg --enable-libx264 --enable-libx265 --enable-libsvtav1 --enable-libvpx \
        --enable-libdav1d --enable-libmp3lame --enable-libopus --enable-libvorbis \
    && make -j"$(nproc)" && make install && ldconfig && rm -rf /tmp/ffmpeg /tmp/ffmpeg.tar.xz
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
# Same version as rust-toolchain.toml. World writable so the container can run as any user.
RUN curl --proto =https --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --default-toolchain 1.100 -c clippy -c rustfmt \
    && chmod -R a+rwX /opt/rustup /opt/cargo
WORKDIR /src
