# Alternative labwc/wlroots capture build, excluded from runtime packaging.
FROM limen-labwc-build-base:0.9.8
RUN apt-get update && apt-get install -y --no-install-recommends bison libcmocka-dev \
    && apt-get clean && rm -rf /var/lib/apt/lists/*
ENV LIMEN_CANDIDATE_PREFIX=/opt/limen/labwc-capture-unqualified
ENV PKG_CONFIG_PATH=/opt/limen/labwc-capture-unqualified/lib/aarch64-linux-gnu/pkgconfig:/opt/limen/labwc-capture-unqualified/share/pkgconfig
ENV PATH=/opt/limen/labwc-capture-unqualified/bin:$PATH
ENV LD_LIBRARY_PATH=/opt/limen/labwc-capture-unqualified/lib/aarch64-linux-gnu
COPY labwc-capture-candidate.patch limen-labwc-telemetry.h limen-toplevel-process.c limen-toplevel-process-v1.xml /candidate/
RUN cd /candidate \
    && curl -fL --retry 2 https://codeload.github.com/labwc/labwc/tar.gz/6ab9d3fe464b31eed25fe2126d6b0dfb6cd0bff4 -o labwc.tar.gz \
    && curl -fL --retry 2 https://gitlab.freedesktop.org/wlroots/wlroots/-/archive/0.20.1/wlroots-0.20.1.tar.gz -o wlroots.tar.gz \
    && curl -fL --retry 2 https://gitlab.freedesktop.org/wayland/wayland/-/archive/1.24.0/wayland-1.24.0.tar.gz -o wayland.tar.gz \
    && curl -fL --retry 2 https://gitlab.freedesktop.org/wayland/wayland-protocols/-/archive/1.47/wayland-protocols-1.47.tar.gz -o protocols.tar.gz \
    && curl -fL --retry 2 https://gitlab.freedesktop.org/mesa/drm/-/archive/libdrm-2.4.129/drm-libdrm-2.4.129.tar.gz -o drm.tar.gz \
    && printf '%s\n' \
        '9cc9d75b43b3dcde96ab842f59ed31e322d10473088438781beaa1c0fcbad0de  labwc.tar.gz' \
        'e9e699a06492121153ce3a3448b0aa610f3285130754b85fbb58736c931fffec  wlroots.tar.gz' \
        '7800858844751fc7113d7df3678dc6b58b26a056176a65c49a059763045bffd5  wayland.tar.gz' \
        'dd2df14ab5f41038257aaedcc4b5fb9ac0ee018f3f0f94af9097028e60d33223  protocols.tar.gz' \
        'f65affb7a1229b65662389931aefdb274efe363681bada44b548829af362313d  drm.tar.gz' \
        | sha256sum -c - \
    && mkdir labwc wlroots wayland protocols drm \
    && tar -xf labwc.tar.gz -C labwc --strip-components=1 \
    && tar -xf wlroots.tar.gz -C wlroots --strip-components=1 \
    && tar -xf wayland.tar.gz -C wayland --strip-components=1 \
    && tar -xf protocols.tar.gz -C protocols --strip-components=1 \
    && tar -xf drm.tar.gz -C drm --strip-components=1
RUN cd /candidate \
    && curl -fL --retry 2 https://github.com/xkbcommon/libxkbcommon/archive/refs/tags/xkbcommon-1.8.0.tar.gz -o xkbcommon.tar.gz \
    && echo '025c53032776ed850fbfb92683a703048cd70256df4ac1a1ec41ed3455d5d39c  xkbcommon.tar.gz' | sha256sum -c - \
    && mkdir xkbcommon && tar -xf xkbcommon.tar.gz -C xkbcommon --strip-components=1 \
    && meson setup xkbcommon/build xkbcommon --prefix=$LIMEN_CANDIDATE_PREFIX --libdir=lib/aarch64-linux-gnu \
        -Denable-tools=false -Denable-docs=false -Denable-wayland=false -Denable-x11=false \
    && meson compile -C xkbcommon/build && meson install -C xkbcommon/build
RUN cd /candidate \
    && curl -fL --retry 2 https://gitlab.freedesktop.org/pixman/pixman/-/archive/pixman-0.46.0/pixman-pixman-0.46.0.tar.gz -o pixman.tar.gz \
    && echo '92c1b08db747ff17f9028da3e63168c8ac23204ce62b1a0437607847c8ad6c36  pixman.tar.gz' | sha256sum -c - \
    && mkdir pixman && tar -xf pixman.tar.gz -C pixman --strip-components=1 \
    && meson setup pixman/build pixman --prefix=$LIMEN_CANDIDATE_PREFIX --libdir=lib/aarch64-linux-gnu \
        -Dtests=disabled -Ddemos=disabled \
    && meson compile -C pixman/build && meson install -C pixman/build
RUN cd /candidate \
    && meson setup wayland/build wayland --prefix=$LIMEN_CANDIDATE_PREFIX --libdir=lib/aarch64-linux-gnu \
        -Dtests=false -Ddocumentation=false \
    && meson compile -C wayland/build && meson install -C wayland/build \
    && meson setup protocols/build protocols --prefix=$LIMEN_CANDIDATE_PREFIX -Dtests=false \
    && meson install -C protocols/build \
    && meson setup drm/build drm --prefix=$LIMEN_CANDIDATE_PREFIX --libdir=lib/aarch64-linux-gnu \
        -Dauto_features=disabled -Dtests=false \
    && meson compile -C drm/build && meson install -C drm/build
COPY labwc-capture-identity.patch limen-toplevel-capture.c limen-toplevel-capture-v1.xml /candidate/
RUN cd /candidate/labwc \
    && patch --fuzz=0 -p1 < ../labwc-capture-candidate.patch \
    && patch --fuzz=0 -p1 < ../labwc-capture-identity.patch \
    && cp ../limen-labwc-telemetry.h ../limen-toplevel-process.c src/ \
    && cp ../limen-toplevel-capture.c src/ \
    && cp ../limen-toplevel-process-v1.xml protocols/ \
    && cp ../limen-toplevel-capture-v1.xml protocols/ \
    && mv ../wlroots subprojects/wlroots \
    && meson setup build --prefix=$LIMEN_CANDIDATE_PREFIX --libdir=lib/aarch64-linux-gnu \
        --wrap-mode=nodownload --force-fallback-for=wlroots-0.20 \
        -Dxwayland=enabled -Dicon=disabled -Dtest=enabled \
        -Dwlroots:renderers=gles2,vulkan -Dwlroots:backends=drm,libinput \
        -Dwlroots:allocators=gbm -Dwlroots:session=enabled -Dwlroots:xwayland=enabled \
    && meson compile -C build \
    && meson test -C build --print-errorlogs \
    && meson install --skip-subprojects -C build \
    && mkdir -p $LIMEN_CANDIDATE_PREFIX/share/doc/limen-build \
    && cp build/meson-logs/testlog.txt $LIMEN_CANDIDATE_PREFIX/share/doc/limen-build/ \
    && cd /candidate \
    && sha256sum *.tar.gz *.patch *.h *.c *.xml > $LIMEN_CANDIDATE_PREFIX/share/doc/limen-build/source.sha256 \
    && dpkg-query -W > $LIMEN_CANDIDATE_PREFIX/share/doc/limen-build/builder-packages.lock
