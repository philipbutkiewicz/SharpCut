# Build, test and package SharpCut on Linux, x64 or arm64 (the architecture of the machine). See docs/DEVELOPMENT.md.
ARG UBUNTU=24.04
FROM ubuntu:${UBUNTU}
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    build-essential clang libclang-dev pkg-config curl ca-certificates git perl gettext xz-utils \
    libasound2-dev libfontconfig-dev libxkbcommon-dev libwayland-dev libgtk-3-dev libudev-dev libva-dev libdrm-dev \
    patchelf binutils file \
    nasm cmake ninja-build autoconf automake libtool libltdl-dev autopoint subversion bzip2 diffutils \
    gperf bison flex texinfo xxd libssl-dev python3 python3-pip python3-setuptools \
    libx11-dev libx11-xcb-dev libxext-dev libxv-dev libxcursor-dev libxi-dev libxfixes-dev libxrandr-dev libxss-dev \
    libxcb1-dev libxcb-shm0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxcb-dri3-dev libvdpau-dev \
    libdecor-0-dev libegl-dev libgl-dev libgles-dev libgbm-dev libdbus-1-dev \
    libpulse-dev libpipewire-0.3-dev libjack-jackd2-dev \
    && pip install --no-cache-dir --break-system-packages meson==1.12.1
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
# Fewer than the processors where the memory is short: 2 GB for each.
ARG JOBS
# Same version as rust-toolchain.toml. World writable so the container can run as any user.
RUN case $(uname -m) in \
        x86_64) sum=dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13 ;; \
        aarch64) sum=62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125 ;; \
    esac \
    && curl -fsSL --retry 3 -o /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/1.29.4/$(uname -m)-unknown-linux-gnu/rustup-init" \
    && echo "$sum  /tmp/rustup-init" | sha256sum -c - && chmod +x /tmp/rustup-init \
    && /tmp/rustup-init -y --profile minimal --default-toolchain 1.100 -c clippy -c rustfmt && rm /tmp/rustup-init \
    && cargo install --locked -j "${JOBS:-$(nproc)}" cargo-c@0.10.28 \
    && rm -rf /opt/cargo/registry && chmod -R a+rwX /opt/rustup /opt/cargo
COPY rust-toolchain.toml /tmp/sharpcut/
COPY scripts/build-ffmpeg-linux.sh scripts/ffmpeg-libraries.sh /tmp/sharpcut/scripts/
COPY scripts/ffmpeg-patches /tmp/sharpcut/scripts/ffmpeg-patches
RUN CARGO_HOME=/tmp/work/cargo JOBS=${JOBS:-$(nproc)} /tmp/sharpcut/scripts/build-ffmpeg-linux.sh /usr/local /tmp/work \
    && ldconfig && rm -rf /tmp/work /tmp/sharpcut
WORKDIR /src
