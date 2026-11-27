#!/bin/sh
# Isolated display/audio for build-time media controls, never the host desktop.
set -eu
session=$(mktemp -d /tmp/limen-media-session.XXXXXX)
export XDG_RUNTIME_DIR="$session" DISPLAY=:99
Xvfb "$DISPLAY" -screen 0 1024x768x24 >"$session/xvfb.log" 2>&1 &
display_pid=$!
trap 'kill -TERM "$display_pid" 2>/dev/null || true; wait "$display_pid" 2>/dev/null || true; rm -rf "$session"' EXIT
dbus-run-session sh -ec '
    pipewire >"$XDG_RUNTIME_DIR/pipewire.log" 2>&1 & pipewire_pid=$!
    pipewire-pulse >"$XDG_RUNTIME_DIR/pulse.log" 2>&1 & pulse_pid=$!
    wireplumber >"$XDG_RUNTIME_DIR/wireplumber.log" 2>&1 & policy_pid=$!
    trap '\''kill -TERM "$policy_pid" "$pulse_pid" "$pipewire_pid" 2>/dev/null || true'\'' EXIT
    for attempt in 1 2 3 4 5; do
        if pw-cli create-node adapter "{ factory.name = support.null-audio-sink node.name = media_null media.class = Audio/Sink object.linger = true audio.position = [ FL FR ] }"; then break; fi
        sleep 1
    done
    "$@"
' sh "$@"
