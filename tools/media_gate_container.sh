#!/bin/sh
# The media regression gate's container. With "all" it runs every consumer in
# one container, in the gate's own order (the qualified default). With a
# consumer name it runs only that one, writing under .run-<name>, so
# scripts/build-runtime-guest can run several side by side; the staged tree,
# checkout, image, limits, output and log directories arrive in the
# environment. Each container has its own network namespace, display, sound
# server and disposable Proton prefix.
set -eu
consumer=$1
stage=$LIMEN_MEDIA_GATE_STAGE
project_dir=$LIMEN_MEDIA_GATE_PROJECT
if test "$consumer" = all; then
    out=$LIMEN_MEDIA_GATE_OUT
    set --
else
    out="$LIMEN_MEDIA_GATE_OUT/.run-$consumer"
    mkdir -p "$out"
    chmod 0777 "$out"
    set -- --consumer "$consumer"
fi
exec docker run --rm --platform linux/arm64 --network none \
    --memory "$LIMEN_MEDIA_GATE_MEMORY" --cpus "$LIMEN_MEDIA_GATE_CPUS" \
    --security-opt seccomp=unconfined --cap-add SYS_ADMIN --cap-add NET_ADMIN --cap-add SYS_RESOURCE \
    -e LIMEN_MEDIA_INIT_SOURCE=/runtime-init-source \
    -v "$stage/sbin/limen-runtime-init:/runtime-init-source:ro" \
    -v "$stage/etc/security/limits.d/90-limen-audio.conf:/etc/security/limits.d/90-limen-audio.conf:ro" \
    -v "$project_dir/tools/media_desktop_limits.py:/media-desktop-limits.py:ro" \
    -v "$stage/opt/limen/proton:/opt/limen/proton:ro" \
    -v "$stage/opt/limen/media:/opt/limen/media:ro" \
    -v "$stage/opt/limen/x86-rootfs:/opt/limen/x86-rootfs:ro" \
    -v "$stage/usr/bin/FEX:/usr/bin/FEX:ro" \
    -v "$stage/usr/bin/FEXServer:/usr/bin/FEXServer:ro" \
    -v "$stage/usr/share/fex-emu:/usr/share/fex-emu:ro" \
    -v "$project_dir/build/runtime/native-media-probes/scout-libs:/opt/limen/scout-probe:ro" \
    -v "$stage/usr/lib/aarch64-linux-gnu/gstreamer-1.0/libgstasf.so:/usr/lib/aarch64-linux-gnu/gstreamer-1.0/libgstasf.so:ro" \
    -v "$stage/opt/limen/chromium:/opt/limen/chromium:ro" \
    -v "$project_dir/build/runtime/steam-linuxarm64/1790380355:/opt/limen/steam-probe:ro" \
    -v "$stage/usr/local/bin/limen-browser:/usr/local/bin/limen-browser:ro" \
    -v "$project_dir/tools/media_container_session.sh:/media-session.sh:ro" \
    -v "$project_dir/tools/media_build_gate.sh:/media-build-gate.sh:ro" \
    -v "$out:/out" "$LIMEN_MEDIA_GATE_IMAGE" sh /media-build-gate.sh \
        python3 /opt/limen/media/media_regression.py --root /opt/limen/media --steam /opt/limen/steam-probe \
            --scout-libraries /opt/limen/scout-probe/x86_64 --output /out "$@" \
    > "$LIMEN_MEDIA_GATE_LOGS/$consumer.log" 2>&1
