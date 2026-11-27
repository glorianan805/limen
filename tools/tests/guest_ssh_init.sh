#!/bin/sh
# Windowless SSH/console fixture. Uses the production developer supervisor,
# with minimal networking instead of starting the graphical desktop.
set -eu
finish() {
    trap - EXIT
    set +e
    test -z "${developer_pid:-}" || kill "$developer_pid"
    test -z "${developer_pid:-}" || wait "$developer_pid"
    pkill -TERM -u limen
    pkill -TERM -x sshd-session
    pkill -TERM -x sshd-auth
    sleep 1
    sync
    mount -o remount,ro /
    echo LIMEN_SSH_VALIDATION_COMPLETE
    while :; do /bin/busybox poweroff -f; sleep 1; done
}
trap finish EXIT
mount -o remount,rw /
mountpoint -q /proc || mount -t proc proc /proc
mountpoint -q /sys || mount -t sysfs sysfs /sys
mountpoint -q /dev || mount -t devtmpfs devtmpfs /dev
exec >/dev/ttyAMA0 2>&1
mountpoint -q /run || mount -t tmpfs -o mode=0755,nosuid,nodev tmpfs /run
mkdir -p /dev/pts /mnt/mac/Shared
mountpoint -q /dev/pts || mount -t devpts -o gid=5,mode=0620,ptmxmode=0666 devpts /dev/pts
chmod 666 /dev/null /dev/zero /dev/random /dev/urandom /dev/ptmx
ip link set lo up
for entry in /sys/class/net/*; do
    netdev=$(basename "$entry")
    test "$netdev" = lo && continue
    ip link set "$netdev" up
    ip address replace 10.0.2.15/24 dev "$netdev"
    ip route replace default via 10.0.2.2 dev "$netdev"
    break
done
mount -t virtiofs Shared /mnt/mac/Shared
chown 1000:1000 /home/limen
chmod 700 /home/limen
rm -f /home/limen/ssh-validation-stop
/usr/local/sbin/limen-developer-access &
developer_pid=$!
echo LIMEN_SSH_VALIDATION_BOOTED
for attempt in $(seq 1 600); do
    test ! -e /home/limen/ssh-validation-stop || exit 0
    sleep 1
done
echo LIMEN_SSH_VALIDATION_TIMED_OUT
exit 1
