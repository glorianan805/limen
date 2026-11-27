# Stage `user` is what someone plays games on. Stage `dev` adds the
# diagnostics the measurement harness needs. Building dev FROM user keeps
# the game machine free of tooling without maintaining two package lists.
FROM debian@sha256:a99cfc517144bc59b1978475ec53b46ecabec7e43635402ee5b77cc54cd1b20a AS desktop-base

ENV DEBIAN_FRONTEND=noninteractive
ENV CFLAGS="-ffile-prefix-map=/build=/usr/src/limen -ffile-prefix-map=/source=/usr/src/limen -ffile-prefix-map=/src=/usr/src/limen -ffile-prefix-map=/workspace=/usr/src/limen"
ENV CXXFLAGS="${CFLAGS}"

COPY debian-trixie.sources /etc/apt/sources.list.d/debian.sources
COPY debian-backports.sources /etc/apt/sources.list.d/backports.sources

RUN apt-get update && apt-get install -y --no-install-recommends \
    alsa-utils=1.2.14-1 \
    busybox-static=1:1.37.0-6+b9 \
    ca-certificates=20250419 \
    cabextract=1.11-2+b2 \
    libmspack0t64=0.11-1.1+b1 \
    unzip=6.0-29+deb13u1 \
    curl=8.14.1-2+deb13u5 \
    dbus=1.16.2-2 \
    dbus-x11=1.16.2-2 \
    file=1:5.46-5 \
    chromium=153.0.8010.47-2~deb13u1 \
    gvfs=1.57.2-2+deb13u1 \
    iproute2=6.15.0-1 \
    iputils-ping=3:20240905-3 \
    kmod=34.2-2 \
    libasound2t64=1.2.14-1+deb13u1 \
    libavcodec61=7:7.1.5-0+deb13u1 \
    libdrm2=2.4.124-2 \
    libegl1=1.7.0-1+b2 \
    libegl-mesa0=26.1.2-1~bpo13+1 \
    libfreetype6=2.13.3+dfsg-1+deb13u1 \
    libgbm1=26.1.2-1~bpo13+1 \
    libgl1=1.7.0-1+b2 \
    libgl1-mesa-dri=26.1.2-1~bpo13+1 \
    libglx-mesa0=26.1.2-1~bpo13+1 \
    mesa-libgallium=26.1.2-1~bpo13+1 \
    libglib2.0-0t64=2.84.4-3~deb13u5 \
    libglib2.0-bin=2.84.4-3~deb13u5 \
    libgdk-pixbuf2.0-bin=2.42.12+dfsg-4+deb13u1 \
    librsvg2-common=2.60.0+dfsg-1 \
    libgudev-1.0-0=238-6 \
    libgtk2.0-0t64=2.24.33-7 \
    libibus-1.0-5=1.5.32-2 \
    libnss3=2:3.110-1+deb13u4 \
    libpipewire-0.3-0t64=1.4.2-1 \
    libva2=2.22.0-3 \
    locales=2.41-12+deb13u4 \
    libgnutls30t64=3.8.9-3+deb13u4 \
    libpulse0=17.0+dfsg1-2+b1 \
    libssl3t64=3.5.7-1~deb13u2 \
    libstdc++6=14.2.0-19 \
    libwayland-client0=1.23.1-3 \
    libx11-6=2:1.8.12-1 \
    libxcb1=1.17.0-2+b1 \
    libxcb-dri3-0=1.17.0-2+b1 \
    libxcb-present0=1.17.0-2+b1 \
    libxrandr2=2:1.5.4-1+b3 \
    libxrender1=1:0.9.12-1 \
    libusb-1.0-0=2:1.0.28-1 \
    libvulkan1=1.4.309.0-1 \
    mesa-vulkan-drivers=26.1.2-1~bpo13+1 \
    labwc=0.8.3-1 \
    xwayland=2:24.1.6-1 \
    seatd=0.9.1-1 \
    waybar=0.12.0-1 \
    wlr-randr=0.4.1-1 \
    swaybg=1.2.1-1+b1 \
    foot=1.21.0-2 \
    wl-clipboard=2.2.1-2 \
    openbox=3.6.1-12+b2 \
    papirus-icon-theme=20250501-1 \
    pcmanfm=1.4.0-1 \
    pcmanfm-qt=2.1.0-2 \
    qt6-wayland=6.8.2-4 \
    picom=12.5-1 \
    plank=0.11.89-6+b1 \
    desktop-file-utils=0.28-1 \
    shared-mime-info=2.4-5+b2 \
    libxcursor1=1:1.2.3-1 \
    libxi6=2:1.8.2-1 \
    libxcomposite1=1:0.4.6-1 \
    libxinerama1=2:1.1.4-3+b4 \
    libxres1=2:1.2.1-1+b2 \
    wget=1.25.0-2 \
    wmctrl=1.07+git20240228.1105759-1 \
    xclip=0.13-4+b2 \
    xdg-utils=1.2.1-2 \
    x11-utils=7.7+7 \
    x11-xserver-utils=7.7+11 \
    xserver-xorg-core=2:21.1.16-1.3+deb13u4 \
    xserver-xorg-input-libinput=1.5.0-1 \
    xterm=398-1 \
    vulkan-tools=1.4.304.0+dfsg1-1 \
    tint2=17.0.1-1.2 \
    procps=2:4.0.4-9 \
    python3=3.13.5-1 \
    python3-gi=3.50.0-4+b1 \
    python3-cairo=1.27.0-2 \
    python3-gi-cairo=3.50.0-4+b1 \
    gir1.2-gtk-3.0=3.24.49-3 \
    gir1.2-gtklayershell-0.1=0.9.0-2 \
    && sed -i 's/^# en_US.UTF-8 UTF-8/en_US.UTF-8 UTF-8/' /etc/locale.gen \
    && locale-gen \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 1000 --shell /bin/bash limen \
    && usermod --append --groups audio,video,render limen

# Steam's native post-update UI needs GTK2, PipeWire, VA-API, IBus and NSS.
# The bootstrap ELF alone does not exercise these dependencies. Keep the
# complete AArch64 client/UI closure in the player image, not only in dev.
# The Steam UI also loads OpenAL and NetworkManager's client library at runtime.
# lsof is required for Steam's local IPC peer validation, not just diagnostics.
RUN apt-get update && apt-get install -y --no-install-recommends \
    libopenal1=1:1.24.2-1 \
    libnm0=1.52.1-1 \
    libsdl2-2.0-0=2.32.4+dfsg-1 \
    lsof=4.99.4+dfsg-2 \
    pciutils=1:3.13.0-2 \
    openssh-server=1:10.0p1-7+deb13u2 \
    openssh-client=1:10.0p1-7+deb13u2 \
    openssh-sftp-server=1:10.0p1-7+deb13u2 \
    libwrap0=7.6.q-36 \
    libwtmpdb0=0.73.0-3+deb13u1 \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/* \
    && rm -f /etc/ssh/ssh_host_* \
    && printf '%s\n' 'openssh-server=1:10.0p1-7+deb13u2' > /usr/share/limen-openssh-package.lock

# Rebuild only Plank's ABI-compatible library. Debian 0.11.89-6 shadows the
# cached monitor rectangle in its resize handler. Plank also skips moving its
# window when the monitor changed but the dock's internal region did not.
# Build tools and source stay
# in this non-shipping stage; the player image receives one library plus provenance.
FROM desktop-base AS plank-build
RUN sed 's/^Types: deb$/Types: deb-src/' /etc/apt/sources.list.d/debian.sources \
        > /etc/apt/sources.list.d/plank-source.sources \
    && apt-get update \
    && apt-get install -y --no-install-recommends dpkg-dev build-essential \
    && apt-get build-dep -y --no-install-recommends plank=0.11.89-6
# xvfb-run requires xauth, which --no-install-recommends does not pull in.
RUN apt-get install -y --no-install-recommends xauth
COPY plank-limen-geometry.patch plank-window-position-refresh.patch plank-gio-theme-attributes.patch /build/
RUN cd /build && apt-get source plank=0.11.89-6 \
    && cd plank-0.11.89 \
    && patch --fuzz=0 -p1 < ../plank-limen-geometry.patch \
    && patch --fuzz=0 -p1 < ../plank-window-position-refresh.patch \
    && patch --fuzz=0 -p1 < ../plank-gio-theme-attributes.patch \
    && autoreconf -fi \
    && ./configure --prefix=/usr --libdir=/usr/lib/aarch64-linux-gnu \
        --disable-docs --enable-headless-tests \
    && make -j2 \
    && make check \
    && make DESTDIR=/out install \
    && strip --strip-unneeded /out/usr/lib/aarch64-linux-gnu/libplank.so.1.0.0 \
    && mkdir -p /out/usr/share/doc/libplank1/limen-build \
    && cp ../plank-limen-geometry.patch ../plank-window-position-refresh.patch ../plank-gio-theme-attributes.patch COPYING \
        /out/usr/share/doc/libplank1/limen-build/ \
    && dpkg-query -W > /out/usr/share/doc/libplank1/limen-build/builder-packages.lock \
    && cd /build \
    && sha256sum plank_0.11.89* plank-limen-geometry.patch plank-window-position-refresh.patch plank-gio-theme-attributes.patch \
        > /out/usr/share/doc/libplank1/limen-build/source.sha256

# The opt-in Wayland pilot uses the maintained wlroots-0.19 labwc branch.
# Build both exact upstream release archives together so the bundled binary
# does not depend on Debian's older libwlroots-0.18 ABI.
FROM desktop-base AS labwc-build
ARG LIMEN_LABWC_RENDERERS=gles2
RUN sed 's/^Types: deb$/Types: deb-src/' /etc/apt/sources.list.d/debian.sources \
        > /etc/apt/sources.list.d/labwc-source.sources \
    && apt-get update \
    && apt-get install -y --no-install-recommends libgbm-dev=26.1.2-1~bpo13+1 \
    && apt-get build-dep -y --no-install-recommends labwc wlroots \
    && apt-get install -y --no-install-recommends curl meson ninja-build pkg-config \
        libvulkan-dev=1.4.309.0-1 glslang-tools=15.1.0+1.4.309.0-1 \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*
ARG LIMEN_LABWC_CURSOR_DISABLE_FIX=0
# Use the same libsfdo ABI already shipped by desktop-base. Do not silently
# select a newer builder library or a downloaded Meson fallback.
RUN test "$(dpkg-query -W -f='${Version}' libsfdo-dev)" = '0.1.3-1+b1' \
    && test "$(dpkg-query -W -f='${Version}' libsfdo0)" = '0.1.3-1+b1'
COPY wlroots-cursor-disable.patch /build/wlroots-cursor-disable.patch
COPY labwc-app-frames.patch labwc-frame-trace.patch labwc-client-header-drag.patch labwc-xwayland-unmapped.patch limen-labwc-telemetry.h /build/
RUN mkdir -p /build /out/usr/share/doc/labwc/limen-build \
    && curl -fL --retry 2 https://github.com/labwc/labwc/archive/refs/tags/0.9.8.tar.gz -o /build/labwc-0.9.8.tar.gz \
    && curl -fL --retry 2 https://gitlab.freedesktop.org/wlroots/wlroots/-/archive/0.19.0/wlroots-0.19.0.tar.gz -o /build/wlroots-0.19.0.tar.gz \
    && printf '%s  %s\n' \
        f97bdbcb4b2b907b0eda243a62d8e06db822e889de14126156505245ffb7e6cb /build/labwc-0.9.8.tar.gz \
        967f3112c82e8ea18cbdc513e22196b30ccc9fad3fb836f1cff80312c66fab96 /build/wlroots-0.19.0.tar.gz \
        | sha256sum -c - \
    && tar -xf /build/labwc-0.9.8.tar.gz -C /build \
    && mkdir -p /build/labwc-0.9.8/subprojects/wlroots \
    && tar -xf /build/wlroots-0.19.0.tar.gz -C /build/labwc-0.9.8/subprojects/wlroots --strip-components=1 \
    && case "$LIMEN_LABWC_CURSOR_DISABLE_FIX" in \
        0) ;; \
        1) cd /build/labwc-0.9.8/subprojects/wlroots && patch -p1 < /build/wlroots-cursor-disable.patch ;; \
        *) exit 2 ;; esac \
    && cd /build/labwc-0.9.8 \
    && patch --fuzz=0 -p1 < /build/labwc-app-frames.patch \
    && patch --fuzz=0 -p1 < /build/labwc-frame-trace.patch \
    && patch --fuzz=0 -p1 < /build/labwc-client-header-drag.patch \
    && patch --fuzz=0 -p1 < /build/labwc-xwayland-unmapped.patch \
    && cp /build/limen-labwc-telemetry.h src/ \
    && meson setup build --prefix=/usr --wrap-mode=nodownload --force-fallback-for=wlroots \
        -Dxwayland=enabled -Dicon=enabled \
        -Dwlroots:renderers=$LIMEN_LABWC_RENDERERS -Dwlroots:backends=drm,libinput \
        -Dwlroots:allocators=gbm -Dwlroots:session=enabled \
        -Dwlroots:xwayland=enabled \
    && meson compile -C build \
    && DESTDIR=/out meson install --skip-subprojects -C build \
    && cp /build/labwc-0.9.8.tar.gz /build/wlroots-0.19.0.tar.gz \
        /out/usr/share/doc/labwc/limen-build/ \
    && cp /usr/share/doc/libsfdo0/copyright /out/usr/share/doc/labwc/limen-build/libsfdo-copyright \
    && printf 'libsfdo_version=0.1.3-1+b1\nlibsfdo_linkage=shared\nicons=enabled\n' \
        > /out/usr/share/doc/labwc/limen-build/icons.lock \
    && cp /build/wlroots-cursor-disable.patch /build/labwc-app-frames.patch /build/labwc-frame-trace.patch /build/labwc-client-header-drag.patch /build/labwc-xwayland-unmapped.patch /build/limen-labwc-telemetry.h /out/usr/share/doc/labwc/limen-build/ \
    && printf 'cursor_disable_fix=%s\n' "$LIMEN_LABWC_CURSOR_DISABLE_FIX" \
        > /out/usr/share/doc/labwc/limen-build/cursor-disable.lock \
    && dpkg-query -W > /out/usr/share/doc/labwc/limen-build/builder-packages.lock \
    && printf 'wlroots_renderers=%s\n' "$LIMEN_LABWC_RENDERERS" > /out/usr/share/doc/labwc/limen-build/renderers.lock \
    && cd /out/usr/share/doc/labwc/limen-build \
    && sha256sum labwc-0.9.8.tar.gz wlroots-0.19.0.tar.gz wlroots-cursor-disable.patch labwc-app-frames.patch labwc-frame-trace.patch labwc-client-header-drag.patch labwc-xwayland-unmapped.patch limen-labwc-telemetry.h icons.lock libsfdo-copyright > source.sha256

# The dock: sfwbar merges pinned apps with running windows through
# wlr-foreign-toplevel and offers focus/minimise/close menus. Debian 13 has no
# package for it. Install under /opt/limen because runtime refresh copies
# /opt/limen to existing disks but never Debian's /usr; its own libraries
# resolve through the build's rpath, and GTK, gtk-layer-shell and json-c come
# from desktop-base.
FROM desktop-base AS sfwbar-build
RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential patch curl meson ninja-build pkg-config \
        libgtk-3-dev libgtk-layer-shell-dev libjson-c-dev libwayland-dev wayland-protocols \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*
COPY sfwbar-auto-size-shrink.patch sfwbar-taskbar-group-actions.patch \
    sfwbar-windowinfo-source-type.patch sfwbar-steam-game-icons.patch /build/
RUN mkdir -p /build /out/opt/limen/sfwbar/share/doc/limen-build \
    && curl -fL --retry 2 https://github.com/LBCrion/sfwbar/archive/a3594e55f47eda59b45cd01c49dd413e7fb40c50.tar.gz \
        -o /build/sfwbar-a3594e55f47e.tar.gz \
    && printf '%s  %s\n' \
        3a9fc19793e9b4bded3983b5cdde1d7349273d98dafe69817c42a3105bfe779a /build/sfwbar-a3594e55f47e.tar.gz \
        | sha256sum -c - \
    && tar -xf /build/sfwbar-a3594e55f47e.tar.gz -C /build \
    && cd /build/sfwbar-a3594e55f47eda59b45cd01c49dd413e7fb40c50 \
    && patch --fuzz=0 -p1 < /build/sfwbar-auto-size-shrink.patch \
    && patch --fuzz=0 -p1 < /build/sfwbar-taskbar-group-actions.patch \
    && patch --fuzz=0 -p1 < /build/sfwbar-windowinfo-source-type.patch \
    && patch --fuzz=0 -p1 < /build/sfwbar-steam-game-icons.patch \
    && meson setup build --prefix=/opt/limen/sfwbar --buildtype=release \
        -Dalsa=disabled -Dbluez=disabled -Ddbus=disabled -Diwd=disabled -Dnm=disabled \
        -Dncenter=disabled -Didle=disabled -Didleinhibit=disabled -Dnetwork=disabled \
        -Dpulse=disabled -Dpipewire=disabled -Dmpd=disabled -Dxkb=disabled -Dbuild-docs=disabled \
    && meson compile -C build \
    && DESTDIR=/out meson install -C build \
    && rm -rf /out/opt/limen/sfwbar/share/man \
    && strip --strip-unneeded /out/opt/limen/sfwbar/bin/sfwbar \
        /out/opt/limen/sfwbar/lib/aarch64-linux-gnu/sfwbar/*.so \
    && cp /build/sfwbar-a3594e55f47e.tar.gz /build/sfwbar-auto-size-shrink.patch \
        /build/sfwbar-taskbar-group-actions.patch \
        /build/sfwbar-windowinfo-source-type.patch \
        /build/sfwbar-steam-game-icons.patch LICENSE \
        /out/opt/limen/sfwbar/share/doc/limen-build/ \
    && dpkg-query -W > /out/opt/limen/sfwbar/share/doc/limen-build/builder-packages.lock \
    && cd /out/opt/limen/sfwbar/share/doc/limen-build \
    && sha256sum sfwbar-a3594e55f47e.tar.gz sfwbar-auto-size-shrink.patch \
        sfwbar-taskbar-group-actions.patch sfwbar-windowinfo-source-type.patch \
        sfwbar-steam-game-icons.patch > source.sha256

FROM desktop-base AS desktop-user
RUN test "$(dpkg-query -W -f='${Version}' libsfdo0)" = '0.1.3-1+b1'
COPY --from=sfwbar-build /out/opt/limen/sfwbar /opt/limen/sfwbar
COPY --from=plank-build /out/usr/lib/aarch64-linux-gnu/libplank.so.1.0.0 /usr/lib/aarch64-linux-gnu/libplank.so.1.0.0
COPY --from=plank-build /out/usr/share/doc/libplank1/limen-build /usr/share/doc/libplank1/limen-build
COPY --from=labwc-build /out/usr/bin/labwc /usr/bin/labwc
COPY --from=labwc-build /out/usr/share/doc/labwc/limen-build /usr/share/doc/labwc/limen-build

# One desktop-owned server shares virtio-snd's single playback substream.
RUN apt-get update && apt-get install -y --no-install-recommends \
    pipewire=1.4.2-1 \
    pipewire-bin=1.4.2-1 \
    pipewire-pulse=1.4.2-1 \
    pipewire-alsa=1.4.2-1 \
    libpipewire-0.3-modules=1.4.2-1 \
    libspa-0.2-modules=1.4.2-1 \
    wireplumber=0.5.8-2 \
    pulseaudio-utils=17.0+dfsg1-2+b1 \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*

# System GStreamer software codecs. Proton uses a separate coherent 1.22
# stack; these 1.26 plugins serve desktop applications. ASF lives in ugly,
# despite its demuxer being LGPL, and is needed for WMV/WMA files.
RUN apt-get update && apt-get install -y --no-install-recommends \
    libgstreamer1.0-0=1.26.2-2 \
    libgstreamer-plugins-base1.0-0=1.26.2-1+deb13u1 \
    gstreamer1.0-plugins-base=1.26.2-1+deb13u1 \
    gstreamer1.0-plugins-good=1.26.2-1+deb13u2 \
    gstreamer1.0-plugins-bad=1.26.2-3+deb13u3 \
    gstreamer1.0-libav=1.26.2-1+deb13u1 \
    gstreamer1.0-pipewire=1.4.2-1 \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*

# Runtime refresh copies /opt/limen but never Debian's /usr, so ship the
# browser self-contained there. The builder points /usr/bin/chromium and the
# x-www-browser alternative at /usr/local/bin/limen-browser.
COPY chromium-bundle.sh /tmp/chromium-bundle.sh
RUN apt-get update && apt-get install -y --no-install-recommends \
    patchelf=0.18.0-1.4 \
    && sh /tmp/chromium-bundle.sh \
    && dpkg --remove chromium chromium-common \
    && apt-get purge -y patchelf \
    && rm /tmp/chromium-bundle.sh \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*

# Build checks need Xvfb/strace beside Firefox. The player target removes the
# two diagnostic executables below; both targets retain the same browser and
# codec package versions. This also reuses the existing pinned desktop layer.
FROM desktop-user AS desktop-checks
RUN apt-get update && apt-get install -y --no-install-recommends \
    firefox-esr=140.16.0esr-1~deb13u1 \
    strace=6.13+ds-1 \
    xvfb=2:21.1.16-1.3+deb13u4 \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*

FROM desktop-checks AS media-desktop
COPY install-media-debs.py /tmp/install-media-debs.py
COPY debian-media-packages.lock.json /tmp/debian-media-packages.lock.json
RUN python3 /tmp/install-media-debs.py \
    && rm /tmp/install-media-debs.py /tmp/debian-media-packages.lock.json

FROM media-desktop AS user
RUN dpkg --remove strace xvfb

FROM media-desktop AS dev
