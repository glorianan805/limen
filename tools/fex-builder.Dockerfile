FROM debian@sha256:a99cfc517144bc59b1978475ec53b46ecabec7e43635402ee5b77cc54cd1b20a

ENV DEBIAN_FRONTEND=noninteractive
ENV CFLAGS="-ffile-prefix-map=/build=/usr/src/limen -ffile-prefix-map=/source=/usr/src/limen -ffile-prefix-map=/src=/usr/src/limen -ffile-prefix-map=/workspace=/usr/src/limen"
ENV CXXFLAGS="${CFLAGS}"

COPY debian-trixie.sources /etc/apt/sources.list.d/debian.sources

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates=20250419 \
    clang=1:19.0-63 \
    cmake=3.31.6-2 \
    git=1:2.47.3-0+deb13u1 \
    libasound2-dev=1.2.14-1+deb13u1 \
    libc6-dev-amd64-cross=2.41-11cross1 \
    libc6-dev-i386-cross=2.41-11cross1 \
    libclang-19-dev=1:19.1.7-3+b1 \
    libdrm-dev=2.4.124-2 \
    libegl-dev=1.7.0-1+b2 \
    libgl-dev=1.7.0-1+b2 \
    libssl-dev=3.5.7-1~deb13u2 \
    libstdc++-14-dev-amd64-cross=14.2.0-19cross1 \
    libstdc++-14-dev-i386-cross=14.2.0-19cross1 \
    libwayland-dev=1.23.1-3 \
    libx11-dev=2:1.8.12-1 \
    libxcb1-dev=1.17.0-2+b1 \
    libxrandr-dev=2:1.5.4-1+b3 \
    libxrender-dev=1:0.9.12-1 \
    lld=1:19.0-63 \
    llvm-19-dev=1:19.1.7-3+b1 \
    ninja-build=1.12.1-1+b1 \
    pkgconf=1.8.1-4 \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*
