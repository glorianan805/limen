#!/usr/bin/env python3
"""Pair VKD3D's opt-in callback timestamps; never sum overlapping thread times."""
import argparse
import json
from pathlib import Path
import re
import statistics


def distribution(values):
    values = sorted(values)
    if not values:
        return {'count': 0}
    return dict(count=len(values), mean=statistics.mean(values),
                p50=statistics.median(values), p95=values[min(len(values)-1, int(len(values)*.95))],
                p99=values[min(len(values)-1, int(len(values)*.99))], maximum=values[-1])


def completion_bound(returns, completions):
    """Count complete lifetimes by timestamps, independent of log write order."""
    common = returns.keys() & completions.keys()
    events = []
    for count in common:
        start, end = returns[count]['enqueue'], completions[count]['end']
        if end < start:
            raise ValueError('Completion precedes enqueue')
        events.extend(((start, 1), (end, -1)))
    current = peak = 0
    for _, delta in sorted(events):
        current += delta
        peak = max(peak, current)
    return dict(complete_pairs=len(common), maximum_paired_outstanding=peak,
                unpaired_returns=len(returns.keys() - common),
                unpaired_completions=len(completions.keys() - common))


def analyze(text, seconds=10, start_ns=None, end_ns=None):
    callbacks, returns, completions, swaps = {}, {}, {}, []
    for line in text.splitlines():
        kind = re.search(r'LIMEN_(PRESENT_CALLBACK|PRESENT_RETURN|PRESENT_COMPLETE|SWAPCHAIN)\b(.*)', line)
        if not kind:
            continue
        row = {key: int(value) for key, value in re.findall(r'(\w+)=(\d+)', kind[2])}
        if kind[1] == 'SWAPCHAIN':
            swaps.append(row)
        else:
            target = {'PRESENT_CALLBACK': callbacks, 'PRESENT_RETURN': returns,
                      'PRESENT_COMPLETE': completions}[kind[1]]
            if row['count'] in target:
                raise ValueError('Repeated frame count: split logs by launch before analysis')
            target[row['count']] = row
    joined = [(callbacks[n], returns[n]) for n in sorted(callbacks.keys() & returns.keys())]
    if not joined:
        raise ValueError('No paired callbacks/returns')
    cutoff = start_ns if start_ns is not None else joined[-1][1]['entry'] - seconds * 1e9
    joined = [(c, r) for c, r in joined if r['entry'] >= cutoff
              and (end_ns is None or r['entry'] < end_ns)]
    if not joined:
        raise ValueError('No paired frames in the selected window')
    phases = {key: [] for key in ('present_api', 'enqueue_to_callback', 'callback', 'vk_present',
                                 'acquire_with_semaphore_reuse', 'completion_signal_submit',
                                 'delay_and_event_signal', 'callback_other')}
    for c, r in joined:
        assert c['start'] <= c['iteration_end'] <= c['signal_end'] <= c['acquire_end'] <= c['end']
        assert c['enqueue'] == r['enqueue'] and r['entry'] <= r['enqueue'] <= r['return']
        values = dict(present_api=r['return']-r['entry'], enqueue_to_callback=c['start']-c['enqueue'],
                      callback=c['end']-c['start'], vk_present=c['present'],
                      acquire_with_semaphore_reuse=c['acquire'],
                      completion_signal_submit=c['signal_end']-c['iteration_end'],
                      delay_and_event_signal=c['end']-c['acquire_end'])
        values['callback_other'] = values['callback'] - sum(values[k] for k in (
            'vk_present', 'acquire_with_semaphore_reuse', 'completion_signal_submit', 'delay_and_event_signal'))
        assert all(v >= 0 for v in values.values())
        for key, value in values.items():
            phases[key].append(value / 1e6)
    intervals = [(b[1]['entry']-a[1]['entry'])/1e6 for a, b in zip(joined, joined[1:])]
    return dict(frames=len(joined), count_range=[joined[0][0]['count'], joined[-1][0]['count']],
                guest_ns=[joined[0][1]['entry'], joined[-1][1]['return']], swapchains=swaps,
                phases_ms={k: distribution(v) for k, v in phases.items()},
                present_entry_intervals_ms=distribution(intervals),
                full_log_completion_bound=completion_bound(returns, completions),
                note='Present-entry intervals are not displayed frame times; callback phases are disjoint. '
                     'Acquire includes semaphore-reuse waits; callback_other includes blit/recreate/bookkeeping.')


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('log', type=Path)
    p.add_argument('--seconds', type=float, default=10)
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--display-window', type=Path, help='Use the guest monotonic display-report sample window')
    a = p.parse_args()
    window = json.loads(a.display_window.read_text()) if a.display_window else None
    a.output.write_text(json.dumps(analyze(a.log.read_text(errors='replace'), a.seconds,
        window['before']['sample_ms'] * 1_000_000 if window else None,
        window['after']['sample_ms'] * 1_000_000 if window else None), indent=2)+'\n')
