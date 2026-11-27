FROM debian@sha256:a99cfc517144bc59b1978475ec53b46ecabec7e43635402ee5b77cc54cd1b20a
ENV DEBIAN_FRONTEND=noninteractive
COPY debian-trixie.sources /etc/apt/sources.list.d/debian.sources
# Every executable used by the builder runs natively on ARM64. The foreign
# packages below are data/sysroots for Linux game code inside FEX only.
RUN test "$(dpkg --print-architecture)" = arm64 && \
    dpkg --add-architecture amd64 && dpkg --add-architecture i386 && \
    apt-get update && apt-get install -y --no-install-recommends \
      gcc g++ gcc-x86-64-linux-gnu g++-x86-64-linux-gnu gcc-i686-linux-gnu g++-i686-linux-gnu \
      meson ninja-build pkg-config python3-mako python3-yaml bison flex \
      glslang-tools wayland-protocols libwayland-bin libvulkan-dev \
      libdrm-dev:amd64 libdrm-dev:i386 libexpat1-dev:amd64 libexpat1-dev:i386 \
      libwayland-dev:amd64 libwayland-dev:i386 \
      libx11-xcb-dev:amd64 libx11-xcb-dev:i386 libxext-dev:amd64 libxext-dev:i386 \
      libxdamage-dev:amd64 libxdamage-dev:i386 libxfixes-dev:amd64 libxfixes-dev:i386 \
      libxxf86vm-dev:amd64 libxxf86vm-dev:i386 libxrandr-dev:amd64 libxrandr-dev:i386 \
      libxcb-dri3-dev:amd64 libxcb-dri3-dev:i386 libxcb-present-dev:amd64 libxcb-present-dev:i386 \
      libxcb-randr0-dev:amd64 libxcb-randr0-dev:i386 libxcb-shm0-dev:amd64 libxcb-shm0-dev:i386 \
      libxcb-xfixes0-dev:amd64 libxcb-xfixes0-dev:i386 libxcb-glx0-dev:amd64 libxcb-glx0-dev:i386 \
      libxshmfence-dev:amd64 libxshmfence-dev:i386 libglvnd-dev:amd64 libglvnd-dev:i386 \
      zlib1g-dev:amd64 zlib1g-dev:i386 libzstd-dev:amd64 libzstd-dev:i386 \
      libvulkan1:amd64 libvulkan1:i386 libgcc-s1:amd64 libgcc-s1:i386 \
      libstdc++6:amd64 libstdc++6:i386 libacl1:amd64 libacl1:i386 \
      libattr1:amd64 libattr1:i386 libselinux1:amd64 libselinux1:i386 \
      libtinfo6:amd64 libtinfo6:i386 libgmp10:amd64 libgmp10:i386 \
      squashfs-tools file ca-certificates git curl && \
    mkdir /foreign-debs && cd /foreign-debs && \
    apt-get download dash:amd64 bash:amd64 coreutils:amd64 && \
    apt-get clean
RUN apt-get install -y --no-install-recommends zstd && apt-get clean
RUN apt-get install -y --no-install-recommends \
    libssl3t64:amd64 libsystemd0:amd64 libcap2:amd64 && apt-get clean
RUN sed -i 's/Types: deb$/Types: deb deb-src/' /etc/apt/sources.list.d/debian.sources && apt-get update
