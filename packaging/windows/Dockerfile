# Builds FFmpeg for Windows: scripts/build-ffmpeg-windows.sh. See docs/OPERATIONS.md.
FROM ubuntu:24.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    gcc-mingw-w64-x86-64-posix g++-mingw-w64-x86-64-posix mingw-w64-tools build-essential \
    nasm cmake ninja-build pkg-config autoconf automake libtool libltdl-dev autopoint gettext \
    git subversion curl ca-certificates xz-utils bzip2 perl diffutils \
    clang gperf bison flex texinfo xxd libssl-dev python3 python3-pip python3-setuptools \
    && pip install --no-cache-dir --break-system-packages meson==1.12.1
# Ubuntu's MinGW-w64 lacks the Direct3D 12 video and screen capture headers.
RUN git init -q /tmp/mingw && cd /tmp/mingw \
    && git fetch -q --depth 1 https://git.code.sf.net/p/mingw-w64/mingw-w64.git 41eb042358a52011b35350392130dcdc94a8ead8 \
    && git checkout -q FETCH_HEAD \
    && target="--host=x86_64-w64-mingw32 --prefix=/usr/x86_64-w64-mingw32" \
    && export CC=x86_64-w64-mingw32-gcc-posix \
    && (cd mingw-w64-headers && ./configure $target --with-default-msvcrt=msvcrt --with-default-win32-winnt=0x601 \
        --enable-idl --enable-sdk=all && make install) \
    && (cd mingw-w64-crt && ./configure $target --with-default-msvcrt=msvcrt --enable-wildcard --disable-lib32 --enable-lib64 \
        && make -j"$(nproc)" && make install) \
    && (cd mingw-w64-libraries/winpthreads && ./configure $target --with-pic --disable-shared --enable-static \
        && make -j"$(nproc)" && make install) \
    && mkdir /usr/share/doc/mingw-w64-runtime \
    && cp COPYING COPYING.MinGW-w64-runtime/COPYING.MinGW-w64-runtime.txt /usr/share/doc/mingw-w64-runtime/ \
    && cp mingw-w64-libraries/winpthreads/COPYING /usr/share/doc/mingw-w64-runtime/COPYING.winpthreads \
    && git rev-parse HEAD >/usr/share/doc/mingw-w64-runtime/commit \
    && rm -rf /tmp/mingw
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN case $(uname -m) in \
        x86_64) sum=dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13 ;; \
        aarch64) sum=62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125 ;; \
    esac \
    && curl -fsSL --retry 3 -o /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/1.29.4/$(uname -m)-unknown-linux-gnu/rustup-init" \
    && echo "$sum  /tmp/rustup-init" | sha256sum -c - && chmod +x /tmp/rustup-init \
    && /tmp/rustup-init -y --profile minimal --default-toolchain 1.100.1 -t x86_64-pc-windows-gnu,aarch64-pc-windows-gnullvm && rm /tmp/rustup-init \
    && cargo install --locked cargo-c@0.10.28 \
    && rm -rf /opt/cargo/registry && chmod -R a+rwX /opt/rustup /opt/cargo
# The compiler for ARM64. The commit is MINGW_W64_VERSION in build-mingw-w64.sh of the same release.
# Some libraries include Windows.h, with a capital.
RUN case $(uname -m) in \
        x86_64) sum=7f4e94c4c3a22644d55d161c15c3c0cb4aae2373a83af87e460bb8c0af7058be ;; \
        aarch64) sum=8285046ceb5fb848bcdb8db2bdaef075725453b128ab339f8d4498140dd62eb5 ;; \
    esac \
    && curl -fsSL --retry 3 -o /tmp/llvm-mingw.tar.xz "https://github.com/mstorsjo/llvm-mingw/releases/download/20261215/llvm-mingw-20261215-ucrt-ubuntu-22.04-$(uname -m).tar.xz" \
    && echo "$sum  /tmp/llvm-mingw.tar.xz" | sha256sum -c - \
    && mkdir /opt/llvm-mingw && tar xf /tmp/llvm-mingw.tar.xz -C /opt/llvm-mingw --strip-components 1 && rm /tmp/llvm-mingw.tar.xz \
    && ln -s windows.h /opt/llvm-mingw/generic-w64-mingw32/include/Windows.h \
    && echo 6bbf64ca2c67b4571e8bd46024f6cdfe2f9c4875 >/opt/llvm-mingw/aarch64-w64-mingw32/share/mingw32/commit
