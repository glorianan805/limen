#!/bin/sh
set -u

mountpoint -q /proc || mount -t proc proc /proc
mountpoint -q /sys || mount -t sysfs sysfs /sys
mountpoint -q /run || mount -t tmpfs tmpfs /run
mountpoint -q /tmp || mount -t tmpfs -o mode=1777,size=2048m tmpfs /tmp

export HOME=/tmp/agent4-mmap-home
export USER=root
export STEAM_COMPAT_DATA_PATH=/tmp/agent4-mmap-proton-prefix
export STEAM_COMPAT_CLIENT_INSTALL_PATH=/tmp/agent4-steam-stub
export XDG_CACHE_HOME=/tmp/agent4-mmap-cache
export FEX_TSOENABLED=1
export FEX_DISKCACHE=0
export WINEDEBUG=-all,+loaddll
export PROTON_LOG=0
export SteamAppId=480
export SteamGameId=480
export PROTON_USE_ARM64=1
export VK_DRIVER_FILES=/usr/share/vulkan/icd.d/virtio_icd.json
export WINEDLLOVERRIDES='nptunix=b;d3d11=n;dxgi=n'
export LIMEN_GRAPHICS_PROFILE=dxvk-moltenvk
export LIMEN_VULKAN_LANE=moltenvk
export LIMEN_VULKAN_LANE_QUALIFIED=0
mkdir -p "$HOME" "$STEAM_COMPAT_DATA_PATH" "$STEAM_COMPAT_CLIENT_INSTALL_PATH" "$XDG_CACHE_HOME"

proton=/opt/limen/proton
pe_dir="$proton/files/lib/wine/i386-windows"
unix_dir="$proton/files/lib/wine/aarch64-unix"
. /usr/local/lib/limen/graphics-profile-env

echo "WOW64_MMAP_GUEST_UNAME:$(uname -a)"
file /root/neptune-wow64-mmap-probe.exe /root/neptune-wow64-mmap-server "$pe_dir/nptunix.dll" "$unix_dir/nptunix.so"
sha256sum /root/neptune-wow64-mmap-probe.exe /root/neptune-wow64-mmap-server "$pe_dir/nptunix.dll" "$unix_dir/nptunix.so"

status=0
/root/neptune-wow64-mmap-server > /tmp/neptune-wow64-mmap-server.log 2>&1 &
server_job=$!
tries=0
while test "$tries" -lt 100 && test ! -S /tmp/neptune-wow64-mmap.sock; do
    tries=$((tries + 1))
    sleep 0.05
done
if test ! -S /tmp/neptune-wow64-mmap.sock; then
    echo WOW64_MMAP_SERVER_SOCKET_MISSING
    status=30
else
    python3 "$proton/proton" prepareprefix > /tmp/neptune-prefix.log 2>&1 || status=$?
    if test "$status" = 0; then
        limen_install_dxmt_prefix >> /tmp/neptune-prefix.log 2>&1 || status=$?
    fi
    if test "$status" = 0; then
        pe32_system="$STEAM_COMPAT_DATA_PATH/pfx/drive_c/windows/syswow64"
        cp "$pe_dir/nptunix.dll" "$pe32_system/nptunix.dll"
        file "$pe32_system/nptunix.dll"
        sha256sum "$pe32_system/nptunix.dll"
        python3 "$proton/proton" runinprefix /root/neptune-wow64-mmap-probe.exe > /tmp/neptune-wow64-mmap-probe.log 2>&1 || status=$?
    fi
fi

if test "$status" = 0; then
    wait "$server_job" || status=$?
else
    kill "$server_job" 2>/dev/null || true
    wait "$server_job" 2>/dev/null || true
fi

cat /tmp/neptune-prefix.log 2>/dev/null || true
cat /tmp/neptune-wow64-mmap-probe.log 2>/dev/null || true
cat /tmp/neptune-wow64-mmap-server.log 2>/dev/null || true

if test "$status" = 0 && grep -q '^NEPTUNE_WOW64_MMAP_PASS ' /tmp/neptune-wow64-mmap-probe.log && grep -q '^NEPTUNE_WOW64_MMAP_NATIVE_PASS ' /tmp/neptune-wow64-mmap-server.log; then
    echo LIMEN_NEPTUNE_WOW64_MMAP_COMPLETE
else
    if test "$status" = 0; then status=1; fi
    echo "LIMEN_NEPTUNE_WOW64_MMAP_FAILED:$status"
fi

sync
/bin/busybox poweroff -f
exit "$status"
