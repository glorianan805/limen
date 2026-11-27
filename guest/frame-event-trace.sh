#!/bin/sh
# Diagnostic-only, injected into a disposable disk by check_guest_display.py.
# Run as root after /proc and /sys are mounted, before the desktop starts.
set -eu
log=/var/log/limen
trace=/sys/kernel/tracing
pids=/run/limen-frame-trace.pids
if test "${1:-}" = stop; then
    # Init calls this again after the first successful read-only remount.
    # Nothing should open the root for writing on that second call.
    test -f "$pids" || exit 0
    test ! -f "$trace/tracing_on" || echo 0 > "$trace/tracing_on"
    if test -f "$pids"; then
        read -r trace_pid kernel_pid < "$pids"
        for pid in "$trace_pid" "$kernel_pid"; do
            case "$pid" in ''|*[!0-9]*) exit 1 ;; esac
            # Only our recorder may be signalled if its PID was reused.
            target=$(readlink "/proc/$pid/fd/1" 2>/dev/null || true)
            case "$target" in
                "$log/frame-ftrace.log"|"$log/frame-kernel.log") kill "$pid" 2>/dev/null || true ;;
            esac
        done
        rm -f "$pids"
    fi
    printf 'LIMEN_FRAME_TRACE_STOPPED\n' > "$log/frame-trace-stopped"
    exit 0
fi
mkdir -p "$log" /sys/kernel/tracing
mount -t tracefs tracefs /sys/kernel/tracing
echo 0 > "$trace/tracing_on"
echo mono > "$trace/trace_clock"
echo 2048 > "$trace/buffer_size_kb"
echo function_graph > "$trace/current_tracer"
echo funcgraph-abstime > "$trace/trace_options"
echo funcgraph-proc > "$trace/trace_options"
echo 2 > "$trace/max_graph_depth"
# Fail as a harness error if the diagnostic kernel lacks these functions.
for function in drm_atomic_helper_wait_for_fences drm_crtc_arm_vblank_event \
    drm_crtc_vblank_on drm_crtc_vblank_off; do
    grep -Eq "^$function( |$)" "$trace/available_filter_functions"
done
printf '%s\n' drm_atomic_helper_wait_for_fences drm_crtc_arm_vblank_event \
    drm_crtc_vblank_on drm_crtc_vblank_off > "$trace/set_graph_function"
echo 1 > "$trace/events/drm/enable"
if test -f "$trace/events/dma_fence/enable"; then echo 1 > "$trace/events/dma_fence/enable"; fi
cat "$trace/trace_pipe" > "$log/frame-ftrace.log" &
trace_pid=$!
dmesg -w > "$log/frame-kernel.log" &
kernel_pid=$!
umask 077
printf '%s %s\n' "$trace_pid" "$kernel_pid" > "$pids"
echo 1 > "$trace/tracing_on"
printf 'LIMEN_FRAME_TRACE_READY:monotonic=%s\n' "$(cut -d ' ' -f 1 /proc/uptime)" > "$log/frame-trace-ready"
