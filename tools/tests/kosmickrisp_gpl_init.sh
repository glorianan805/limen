#!/bin/sh
# Offscreen Vulkan-only diagnostic init for a disposable base seed.
set -eu
runtime_poweroff() {
    trap - EXIT
    set +e
    sync
    if mount -o remount,ro /; then
        echo LIMEN_RUNTIME_ROOT_READONLY
    else
        echo LIMEN_RUNTIME_SHUTDOWN_FAILED:root-remount-failed
    fi
    while :; do /bin/busybox poweroff -f; sleep 1; done
}
trap 'echo LIMEN_GPL_INIT_EXIT:$?; runtime_poweroff' EXIT
mount -o remount,rw /
mountpoint -q /proc || mount -t proc proc /proc
mountpoint -q /sys || mount -t sysfs sysfs /sys
mountpoint -q /dev || mount -t devtmpfs devtmpfs /dev
exec >/dev/ttyAMA0 2>&1
mkdir -p /run /tmp /dev/shm
mountpoint -q /run || mount -t tmpfs tmpfs /run
mountpoint -q /tmp || mount -t tmpfs -o mode=1777 tmpfs /tmp
mountpoint -q /dev/shm || mount -t tmpfs -o mode=1777 tmpfs /dev/shm
if grep -qw limen.linux_shell=1 /proc/cmdline; then
    :
fi
