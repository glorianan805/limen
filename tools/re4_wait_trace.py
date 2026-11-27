#!/usr/bin/env python3
"""Attribute *scheduled blocked intervals*, rather than elapsed syscall time.

Xctrace's syscall duration includes time running and runnable. Intersect it
with the same capture's thread-state intervals before charging a wait. Rows
already blocked at capture start may have no syscall entry; keep them unknown.
Thread totals are independent and must never be summed as frame wall time.
"""
import argparse
from bisect import bisect_right
from collections import Counter, defaultdict
import json
from pathlib import Path

from re4_idle_trace import table, merge, length


def wait_kind(stack):
    stack = stack or []
    if 'vkr_ring_wait_virtqueue_seqno' in stack:
        return 'VMM virtqueue sequence'
    if 'vkr_ring_thread' in stack:
        if '_pthread_cond_wait' in stack:
            return 'empty guest ring: condition'
        if 'nanosleep' in stack:
            return 'empty guest ring: backoff'
    if 'vk_queue_submit_thread_func' in stack and '_pthread_cond_wait' in stack:
        return 'Mesa submit queue: no ready work'
    if 'vkr_queue_thread' in stack:
        if 'kk_timeline_wait' in stack:
            return 'GPU fence notification worker'
        if '_pthread_cond_wait' in stack:
            return 'fence notification worker: no work'
    if 'vkr_context_ring_monitor_thread' in stack:
        return 'idle ring monitor'
    if 'vkr_context_wait_ring_seqno' in stack:
        return 'main socket thread: ring sequence'
    if 'render_socket_receive_request_internal' in stack:
        return 'main socket thread: VMM socket input'
    if any('submitCommandBuffers' in (s or '') for s in stack):
        return 'Metal internal submission worker'
    if any('mutex' in (s or '') or s == 'mtx_lock' for s in stack):
        return 'mutex'
    if any('mtl_' in (s or '') or 'IOGPU' in (s or '') for s in stack):
        return 'Metal call'
    return 'other syscall wait'


def overlap(intervals, starts, a, b):
    i = max(0, bisect_right(starts, a) - 1)
    total = 0
    while i < len(intervals) and intervals[i][0] < b:
        x, y = intervals[i]
        total += max(0, min(b, y) - max(a, x))
        i += 1
    return total


def analyze(states, calls, frames=None):
    if not states or not calls:
        raise ValueError('both thread-state and syscall tables are required')
    lo = min(r['start'] for r in calls)
    hi = max(r['start'] + r['duration'] for r in calls)
    by_thread = defaultdict(list)
    for r in calls:
        by_thread[r['thread']].append(r)
    result = {}
    for thread in sorted({r['thread'] for r in states}):
        intervals = defaultdict(list)
        for r in states:
            if r['thread'] == thread:
                intervals[r['state']].append((max(lo, r['start']), min(hi, r['start']+r['duration'])))
        blocked = merge(intervals['Blocked'])
        starts = [a for a, _ in blocked]
        kinds = Counter()
        stacks = defaultdict(Counter)
        covered = []
        for r in by_thread[thread]:
            a, b = r['start'], r['start']+r['duration']
            ns = overlap(blocked, starts, a, b)
            if ns:
                kind = wait_kind(r['backtrace'])
                kinds[kind] += ns
                stacks[kind][' > '.join(r['backtrace'] or [])] += ns
                covered.append((a, b))
        attributed = sum(overlap(blocked, starts, a, b) for a, b in merge(covered))
        if sum(kinds.values()) != attributed:
            raise ValueError('overlapping syscall scopes would double-count blocked time')
        ms = {k: v/1e6 for k, v in kinds.items()}
        result[thread] = dict(
            state_ms={k: length(v)/1e6 for k, v in intervals.items()},
            blocked_by_ms=ms,
            blocked_by_ms_per_frame={k: v/frames for k, v in ms.items()} if frames else None,
            unknown_blocked_ms=(length(blocked)-attributed)/1e6,
            stack_ms={kind: [{'stack': stack, 'ms': ns/1e6} for stack, ns in counts.most_common(5)]
                      for kind, counts in stacks.items()})
    return dict(window_ns=[lo, hi], wall_ms=(hi-lo)/1e6, frames=frames, threads=result)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('directory', type=Path)
    p.add_argument('--frames', type=int, help='presents counted in this exact trace window')
    p.add_argument('--output', type=Path, required=True)
    a = p.parse_args()
    result = analyze(table(a.directory/'thread-state.xml'), table(a.directory/'syscall.xml'), a.frames)
    a.output.write_text(json.dumps(result, indent=2)+'\n')


if __name__ == '__main__':
    main()
