#!/bin/sh
# No external network: a private interface lets WebRTC gather host candidates.
set -eu
if test -n "${LIMEN_MEDIA_INIT_SOURCE:-}"; then
    python3 /media-desktop-limits.py --init "$LIMEN_MEDIA_INIT_SOURCE"
fi
ip link add media_a type veth peer name media_b
ip addr add 10.77.0.1/24 dev media_a
ip addr add 10.77.0.2/24 dev media_b
ip link set media_a up
ip link set media_b up
ip route add default via 10.77.0.2 dev media_a
exec runuser -u limen -- sh /media-session.sh "$@"
