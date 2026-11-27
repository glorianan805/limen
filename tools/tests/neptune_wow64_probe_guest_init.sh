#!/bin/sh
set -u

mountpoint -q /proc || mount -t proc proc /proc
mountpoint -q /sys || mount -t sysfs sysfs /sys
mountpoint -q /run || mount -t tmpfs tmpfs /run
mountpoint -q /tmp || mount -t tmpfs -o mode=1777,size=2048m tmpfs /tmp

export HOME=/tmp/agent5-home
export USER=root
export STEAM_COMPAT_DATA_PATH=/tmp/agent5-proton-prefix
export STEAM_COMPAT_CLIENT_INSTALL_PATH=/tmp/agent5-steam-stub
export XDG_CACHE_HOME=/tmp/agent5-cache
export FEX_TSOENABLED=1
export FEX_DISKCACHE=0
export WINEDEBUG=-all,+loaddll
export PROTON_LOG=0
export LIMEN_LOWVA_PRELOAD_TARGET=neptune-wow64-map-probe.exe
export LD_PRELOAD=/root/neptune-lowva-preload.so
mkdir -p "$HOME" "$STEAM_COMPAT_DATA_PATH" "$STEAM_COMPAT_CLIENT_INSTALL_PATH" "$XDG_CACHE_HOME"

echo "WOW64_GUEST_UNAME:$(uname -a)"
status=0
/usr/local/bin/proton-run /root/neptune-wow64-map-probe.exe &
probe_job=$!

found=
tries=0
while test "$tries" -lt 300; do
    for maps in /proc/[0-9]*/maps; do
        test -r "$maps" || continue
        if grep -q '^10000000-' "$maps" 2>/dev/null; then
            pid=${maps#/proc/}
            pid=${pid%/maps}
            echo "WOW64_NATIVE_MAP_PID:$pid"
            # Let the preload worker install its delayed fd-backed map.
            sleep 1.5
            printf "WOW64_NATIVE_CMDLINE:"
            tr "\000" " " < "/proc/$pid/cmdline" 2>/dev/null || true
            echo
            awk '
                function hex2dec(s,    i,c,n,v) {
                    n=0
                    for (i=1; i<=length(s); i++) {
                        c=substr(s,i,1)
                        if (c>="0" && c<="9") v=c+0
                        else if (c>="a" && c<="f") v=10+index("abcdef",c)-1
                        else if (c>="A" && c<="F") v=10+index("ABCDEF",c)-1
                        else return -1
                        n=n*16+v
                    }
                    return n
                }
                {
                    split($1,r,"-")
                    b=hex2dec(r[1]); e=hex2dec(r[2])
                    if (b >= 0 && b < 4294967296)
                        print "WOW64_NATIVE_LOW_MAP:" $0
                    if (b < 1610612736 && e > 268435456)
                        print "WOW64_NATIVE_APERTURE_OVERLAP:" $0
                }
            ' "$maps"
            found=1
            break 2
        fi
    done
    tries=$((tries + 1))
    sleep 0.05
done

wait "$probe_job" || status=$?
test -n "$found" || {
    echo WOW64_NATIVE_MAP_PID_NOT_FOUND
    status=4
}

sync
if test "$status" = 0; then
    echo LIMEN_WOW64_LOWVA_GUEST_COMPLETE
else
    echo "LIMEN_WOW64_LOWVA_GUEST_FAILED:$status"
fi

/bin/busybox poweroff -f
exit "$status"
