FROM debian@sha256:a99cfc517144bc59b1978475ec53b46ecabec7e43635402ee5b77cc54cd1b20a

ENV DEBIAN_FRONTEND=noninteractive
ENV CFLAGS="-ffile-prefix-map=/build=/usr/src/limen -ffile-prefix-map=/source=/usr/src/limen -ffile-prefix-map=/src=/usr/src/limen -ffile-prefix-map=/workspace=/usr/src/limen"
ENV CXXFLAGS="${CFLAGS}"

COPY debian-trixie.sources /etc/apt/sources.list.d/debian.sources

RUN dpkg --add-architecture amd64 \
    && apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates=20250419 \
    git=1:2.47.3-0+deb13u1 \
    meson=1.7.0-1 \
    ninja-build=1.12.1-1 \
    pkg-config=1.8.1-4 \
    python3-mako=1.3.9-1 \
    python3-yaml=6.0.2-1+b2 \
    gcc=4:14.2.0-1 \
    g++=4:14.2.0-1 \
    gcc-x86-64-linux-gnu=4:14.2.0-1 \
    g++-x86-64-linux-gnu=4:14.2.0-1 \
    gcc-mingw-w64-x86-64=14.2.0-17+27 \
    g++-mingw-w64-x86-64=14.2.0-17+27 \
    binutils-mingw-w64-x86-64=2.44-3+12+b1 \
    mingw-w64-x86-64-dev=12.0.0-5 \
    libxcb1-dev:amd64=1.17.0-2+b1 \
    libxcb-dri3-dev:amd64=1.17.0-2+b1 \
    libxcb-present-dev:amd64=1.17.0-2+b1 \
    libdrm-dev:amd64=2.4.124-2 \
    zlib1g-dev:amd64=1:1.3.dfsg+really1.3.1-1+b1 \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*
