#!/bin/sh
set -u

mountpoint -q /proc || mount -t proc proc /proc
mountpoint -q /sys || mount -t sysfs sysfs /sys
mountpoint -q /tmp || mount -t tmpfs -o mode=1777,size=16m tmpfs /tmp

echo "LOWVA_GUEST_UNAME:$(uname -a)"
status=0
/usr/local/bin/neptune-lowva-stress || status=$?

sync
if test "$status" = 0; then
    echo LIMEN_NEPTUNE_LOWVA_GUEST_COMPLETE
else
    echo "LIMEN_NEPTUNE_LOWVA_GUEST_FAILED:$status"
fi

/bin/busybox poweroff -f
exit "$status"
