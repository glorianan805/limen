#!/usr/bin/env python3
"""Summarize exported xctrace tables without counting nested GPU rows twice.

Export each table using xctrace export --xpath, retaining its schema. IDs and
refs are local to an XML export. GPU submission IDs join otherwise unattributed
execution rows to their owning processes; nearest timestamps are never a join.
"""
import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import statistics
import xml.etree.ElementTree as ET


def table(path):
    root = ET.parse(path).getroot()
    ids = {e.get('id'): e for e in root.iter() if e.get('id')}
    keys = [c.findtext('mnemonic') for c in root.findall('.//schema/col')]

    def cell(e):
        if e.get('ref'):
            e = ids[e.get('ref')]
        if e.tag == 'sentinel':
            return None
        if e.tag in ('process', 'thread'):
            return e.get('fmt')
        if e.tag == 'tagged-backtrace':
            return [(ids[f.get('ref')] if f.get('ref') else f).get('name')
                    for f in e.findall('frame')]
        value = e.text
        try:
            return int(value)
        except (ValueError, TypeError):
            return e.get('fmt', value)

    return [dict(zip(keys, map(cell, row))) for row in root.findall('.//row')]


def merge(intervals):
    result = []
    for a, b in sorted(intervals):
        if b <= a:
            continue
        if result and a <= result[-1][1]:
            result[-1][1] = max(b, result[-1][1])
        else:
            result.append([a, b])
    return result


def length(intervals):
    return sum(b-a for a, b in merge(intervals))


def stats(values, scale=1e6):
    v = sorted(x/scale for x in values if x is not None)
    return dict(n=len(v), total=sum(v), mean=statistics.fmean(v) if v else None,
                median=statistics.median(v) if v else None,
                p95=v[min(len(v)-1, int(len(v)*.95))] if v else None,
                maximum=max(v) if v else None)


def analyze(directory, pid, presenter_pid=80655):
    def read(name):
        p = directory/(name+'.xml')
        return table(p) if p.exists() else []

    gpu = read('metal-gpu-intervals')
    mapping = read('metal-gpu-submission-to-command-buffer-id')
    owners = defaultdict(set)
    commands = defaultdict(set)
    for r in mapping:
        owners[r['gpu-submission-id']].add(r['pid'])
        commands[r['gpu-submission-id']].add(r['cmdbuffer-id'])
    busy = []
    target_busy = []
    grouped = defaultdict(list)
    channels = defaultdict(list)
    latencies = defaultdict(list)
    recovered = Counter()
    command_gpu = defaultdict(list)
    for r in gpu:
        if r['state'] != 'Active' or r['event-depth'] != 0:
            continue
        interval = (r['start'], r['start']+r['duration'])
        busy.append(interval)
        owner = r['process']
        if owner is None:
            joined = owners.get(r['gpu-submission-id'], set())
            owner = 'joined:'+','.join(map(str, sorted(joined))) if joined else 'unknown'
            recovered[owner] += 1
        grouped[owner].append(interval)
        if f'({pid})' in owner or owners.get(r['gpu-submission-id']) == {pid}:
            target_busy.append(interval)
        channels[(owner, r['channel-name'])].append(interval)
        latencies[owner].append(r['start-latency'])
        for cb in commands.get(r['gpu-submission-id'], set()):
            command_gpu[cb].append(interval)
    union = merge(busy)
    start, end = union[0][0], union[-1][1]
    gaps = [(b[1], a[0]) for b, a in zip(union, union[1:])]
    spans = lambda rows: [(r['start'], r['start']+r['duration']) for r in rows]
    result = dict(window_ns=[start, end], wall_ms=(end-start)/1e6,
                  busy_ms=length(busy)/1e6, busy_percent=100*length(busy)/(end-start),
                  target_busy_ms=length(target_busy)/1e6,
                  target_busy_percent=100*length(target_busy)/(end-start),
                  owner_ms={k:length(v)/1e6 for k,v in grouped.items()},
                  channel_ms={str(k):length(v)/1e6 for k,v in channels.items()},
                  recovered_rows=dict(recovered),
                  latency_ms={k:stats(v) for k,v in latencies.items()},
                  gaps_ms=stats([b-a for a,b in gaps]),
                  gaps_over_1ms_ms=stats([b-a for a,b in gaps if b-a>=1e6]))
    submissions = read('metal-application-command-buffer-submissions')
    submissions = [r for r in submissions if f'({pid})' in (r['process'] or '')]
    completed = {r['cmdbuffer-id'] for r in read('metal-command-buffer-completed')}
    # Metal4 application submission rows may use a different object ID from
    # kernel execution rows. Report join coverage explicitly instead of guessing.
    result['submissions'] = len(submissions)
    result['submission_duration_ms'] = stats([r['duration'] for r in submissions])
    result['submission_gpu_joined'] = sum(r['cmdbuffer-id'] in command_gpu for r in submissions)
    result['submission_completion_joined'] = sum(r['cmdbuffer-id'] in completed for r in submissions)
    # Command buffers are reused. These exports don't provide a common commit
    # generation: a CB address alone cannot yield commit-to-GPU latency.
    result['commit_to_gpu_ms'] = None
    result['commit_to_gpu_limitation'] = 'reused CB IDs; incomplete application submissions; no shared commit generation'
    result['longest_gaps'] = []
    profiles = read('time-profile')
    def category(r):
        stack = r.get('stack') or []
        if 'IOGPUCommandQueueSubmitCommandBuffers' in stack:
            return 'Metal kernel submission'
        if 'vkr_ring_thread' in stack:
            if any(n and ('nanosleep' in n or 'yield' in n) for n in stack):
                return 'Venus ring backoff'
            return 'Venus decode/encode'
        return 'other'
    idle_samples = Counter()
    all_samples = Counter()
    for r in profiles:
        if not start<=r['time']<end:
            continue
        all_samples[category(r)] += r['weight']
        if not any(a<=r['time']<b for a,b in union):
            idle_samples[category(r)] += r['weight']
    result['running_sample_ms'] = {k:v/1e6 for k,v in all_samples.items()}
    result['running_samples_during_gpu_idle_ms'] = {k:v/1e6 for k,v in idle_samples.items()}
    endpoint_commands = defaultdict(set)
    start_commands = defaultdict(set)
    for r in gpu:
        if r['state'] != 'Active' or r['event-depth'] != 0:
            continue
        cb = commands.get(r['gpu-submission-id'],set())
        endpoint_commands[r['start']+r['duration']].update(cb)
        start_commands[r['start']].update(cb)
    gap_types = defaultdict(list)
    for a,b in gaps:
        kind = 'same CB' if endpoint_commands[a]&start_commands[b] else 'different/unmapped CB'
        gap_types[kind].append(b-a)
    result['gap_types_ms'] = {k:stats(v) for k,v in gap_types.items()}
    drivers = read('metal-driver-intervals')
    for a,b in sorted(gaps, key=lambda v:v[1]-v[0], reverse=True)[:30]:
        samples = Counter((r['thread'], r['thread-state']) for r in profiles if a<=r['time']<b)
        events = Counter(r['event-type'] for r in drivers if a<=r['start']<b)
        result['longest_gaps'].append(dict(start_ms=a/1e6, duration_ms=(b-a)/1e6,
            running_samples={str(k):v for k,v in samples.items()}, driver_events=dict(events)))
    for schema in ('metal-driver-intervals', 'metal-driver-event-intervals', 'metal-application-intervals',
                   'ca-client-buffer-wait-interval', 'display-events-interval'):
        groups = defaultdict(list)
        for r in read(schema):
            groups[str((r.get('process'),r.get('event-type')))].append(r)
        result[schema] = {k:dict(count=len(rows), union_ms=length(spans(rows))/1e6)
                          for k,rows in groups.items()}
    for schema in ('ca-client-present-request','ca-client-presented-handler'):
        rows = [r for r in read(schema) if f'({presenter_pid})' in (r.get('process') or '')]
        times = sorted(r['timestamp'] for r in rows)
        result[schema] = dict(count=len(rows), intervals_ms=stats([b-a for a,b in zip(times,times[1:])]))
    return result


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('directory', type=Path)
    p.add_argument('--pid', type=int, default=81324)
    p.add_argument('--presenter-pid', type=int, default=80655)
    p.add_argument('--output', type=Path, required=True)
    a = p.parse_args()
    a.output.write_text(json.dumps(analyze(a.directory,a.pid,a.presenter_pid), indent=2)+'\n')


if __name__ == '__main__':
    main()
