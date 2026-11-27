FROM debian@sha256:a99cfc517144bc59b1978475ec53b46ecabec7e43635402ee5b77cc54cd1b20a

ENV DEBIAN_FRONTEND=noninteractive
ENV CFLAGS="-ffile-prefix-map=/build=/usr/src/limen -ffile-prefix-map=/source=/usr/src/limen -ffile-prefix-map=/src=/usr/src/limen -ffile-prefix-map=/workspace=/usr/src/limen"
ENV CXXFLAGS="${CFLAGS}"

COPY debian-trixie.sources /etc/apt/sources.list.d/debian.sources

RUN apt-get update && apt-get install -y --no-install-recommends \
    gcc=4:14.2.0-1 \
    g++=4:14.2.0-1 \
    libdrm-dev=2.4.124-2 \
    libexpat1-dev=2.8.3-1~deb13u1 \
    libwayland-dev=1.23.1-3 \
    libx11-xcb-dev=2:1.8.12-1 \
    libxcb-dri3-dev=1.17.0-2+b1 \
    libxcb-present-dev=1.17.0-2+b1 \
    libxcb-randr0-dev=1.17.0-2+b1 \
    libxcb-shm0-dev=1.17.0-2+b1 \
    libxcb-xfixes0-dev=1.17.0-2+b1 \
    libxcb1-dev=1.17.0-2+b1 \
    libxrandr-dev=2:1.5.4-1+b3 \
    libxshmfence-dev=1.3.3-1 \
    meson=1.7.0-1 \
    ninja-build=1.12.1-1+b1 \
    pkg-config=1.8.1-4 \
    python3-mako=1.3.9-1 \
    python3-yaml=6.0.2-1+b2 \
    wayland-protocols=1.44-1 \
    zlib1g-dev=1:1.3.dfsg+really1.3.1-1+b1 \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*
