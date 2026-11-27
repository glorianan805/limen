#!/bin/sh
set -u

mountpoint -q /proc || mount -t proc proc /proc
mountpoint -q /sys || mount -t sysfs sysfs /sys
mountpoint -q /run || mount -t tmpfs tmpfs /run
mountpoint -q /tmp || mount -t tmpfs -o mode=1777,size=2048m tmpfs /tmp

export HOME=/tmp/agent5-d3d10-home
export USER=root
export STEAM_COMPAT_DATA_PATH=/tmp/agent5-d3d10-prefix
export STEAM_COMPAT_CLIENT_INSTALL_PATH=/tmp/agent5-d3d10-steam
export XDG_CACHE_HOME=/tmp/agent5-d3d10-cache
export LIMEN_GRAPHICS_PROFILE=dxmt
export FEX_TSOENABLED=1
export FEX_DISKCACHE=0
export WINEDEBUG=-all,+loaddll
export PROTON_LOG=0
mkdir -p "$HOME" "$STEAM_COMPAT_DATA_PATH" "$STEAM_COMPAT_CLIENT_INSTALL_PATH" "$XDG_CACHE_HOME"

echo "D3D10_GUEST_UNAME:$(uname -a)"
status=0
/usr/local/bin/proton-run /root/neptune-d3d10-loader-probe.exe || status=$?

if test "$status" = 3; then
    echo LIMEN_D3D10_GUEST_BRIDGE_ABSENT_OK
    status=0
elif test "$status" = 0; then
    echo LIMEN_D3D10_GUEST_BRIDGE_UNEXPECTEDLY_PRESENT
    status=9
else
    echo "LIMEN_D3D10_PROBE_FAILED:$status"
fi

sync
/bin/busybox poweroff -f
exit "$status"
