#!/usr/bin/env python3
"""Attribute first-use waits to retained future, parent and child observations.

Read rotated logs oldest first. Metal records have no timestamps: attribution
uses begin/end nesting on the same renderer thread, never adjacent global lines.
Parent/child requests match by child PID, stage and monotonic request interval.
Compiler durations describe the whole job, not necessarily the part overlapping
the wait. A command-recording wait proves urgency, but identifies no display frame.
"""
import argparse
from collections import defaultdict
import gzip
import json
from pathlib import Path

from async_compile_metrics import fields, json_event


def analyze(lines, worker, limit=10):
    jobs, active = {}, {}
    parents, children = [], []
    lowerings = []
    conversions, startup = defaultdict(list), defaultdict(list)
    for number, line in enumerate(lines, 1):
        if '[stdout]' in line.split('LIMEN_', 1)[0]:
            continue
        event = json_event(line, 'LIMEN_PIPELINE_FUTURE:')
        if event and event['worker'] == worker:
            job = jobs.setdefault(event['id'], dict(waits=[], metal=[], parents=[]))
            phase = event['phase']
            if phase == 'wait':
                job['waits'].append(event)
            else:
                if phase in job:
                    raise ValueError(f'duplicate future {event["id"]} {phase}')
                job[phase] = event
            thread = event['thread']
            if phase == 'begin':
                if thread in active:
                    raise ValueError('overlapping futures on one renderer thread')
                active[thread] = event['id']
            elif phase == 'end':
                if active.pop(thread, None) != event['id']:
                    raise ValueError('missing future begin; include older rotated logs')
            continue
        tag = 'LIMEN_METAL_CACHE_TIMING:'
        if tag in line:
            f = fields(line.split(tag, 1)[1], ':')
            if int(f['worker']) == worker and int(f['thread']) in active:
                jobs[active[int(f['thread'])]]['metal'].append(f)
        tag = 'LIMEN_MSC_AUDIT:'
        if tag in line:
            f = fields(line.split(tag, 1)[1], ':')
            if int(f['worker']) == worker and int(f['future']) in jobs:
                jobs[int(f['future'])].setdefault('stage_policy', []).append(f)
        tag = 'LIMEN_MSC_LOWERING:'
        if tag in line:
            lowerings.append(fields(line.split(tag, 1)[1], ':'))
        tag = 'LIMEN_KK_MSC_CONVERSION '
        if tag in line:
            f = fields(line.split(tag, 1)[1])
            conversions[int(f['pid'])].append(f)
        tag = 'LIMEN_KK_MSC_WORKER_PROFILE '
        if tag not in line:
            continue
        f = fields(line.split(tag, 1)[1])
        f['line'] = number
        pid = int(f['pid'])
        if f['phase'] in ('startup', 'ready'):
            startup[pid].append(f)
        elif f['phase'] == 'child':
            f['conversions'] = conversions.pop(pid, [])
            children.append(f)
        elif f['phase'] == 'parent' and pid == worker:
            parents.append(f)
            thread = int(f['thread'])
            if thread in active:
                jobs[active[thread]]['parents'].append(f)

    for parent in parents:
        start, end = int(parent['start_ns']), int(parent['start_ns']) + int(parent['total_ns'])
        matches = [c for c in children if c['pid'] == parent['worker'] and
                   c['stage'] == parent['stage'] and start <= int(c['start_ns']) <= end]
        parent['child'] = matches[0] if len(matches) == 1 else None
        parent['child_matches'] = len(matches)
        parent['startup'] = (startup[int(parent['worker'])] if parent['child'] and
                             parent['child']['sequence'] == '1' else [])
        exchange_end = start + sum(int(parent[k]) for k in ('serialize_ns', 'acquire_ns', 'roundtrip_ns'))
        parent['lowerings'] = [f for f in lowerings if f['worker'] == parent['worker'] and
                               f['stage'] == parent['stage'] and start <= int(f['timestamp-ns']) <= exchange_end]

    rows = []
    for identity, job in jobs.items():
        for wait in job['waits']:
            if not all(k in job for k in ('enqueue', 'begin', 'end')):
                raise ValueError(f'incomplete waited future {identity}')
            enq, begin, end = (job[k]['timestamp_ns'] for k in ('enqueue', 'begin', 'end'))
            ws, we = wait['timestamp_ns'] - wait['elapsed_ns'], wait['timestamp_ns']
            if not enq <= begin <= end:
                raise ValueError('future timestamps out of order')
            ps = job['parents']
            cs = [p['child'] for p in ps if p['child']]
            matched = all(p['child_matches'] == 1 for p in ps)
            row = dict(future=identity, reason=wait.get('use', {}).get('reason', 'unclassified'),
                       command_buffer_use=wait.get('use'), wait_ms=wait['elapsed_ns'] / 1e6,
                       queue_ms=(begin - enq) / 1e6,
                       queue_during_wait_ms=max(0, min(begin, we) - max(enq, ws)) / 1e6,
                       job_ms=(end - begin) / 1e6,
                       worker_acquire_ms=sum(int(p['acquire_ns']) for p in ps) / 1e6,
                       converter_compile_ms=sum(int(c['compile_ns']) for c in cs) / 1e6 if matched else None,
                       converter_api_ms=sum(int(v['elapsed_ns']) for c in cs for v in c['conversions']) / 1e6 if matched else None,
                       converter_roundtrip_ms=sum(int(p['roundtrip_ns']) for p in ps) / 1e6,
                       worker_startup_ms=sum(int(s.get('helper_ns', 0)) for p in ps for s in p['startup']) / 1e6,
                       converter_load_ms=sum(int(s.get('converter_load_ns', 0)) for p in ps for s in p['startup']) / 1e6,
                       metal_compile_ms=sum(float(m['create-ms']) for m in job['metal']),
                       metal_total_ms=sum(float(m['total-ms']) for m in job['metal']),
                       urgent='required by command recording; frame ID unavailable',
                       worker_requests=len(ps), child_requests_matched=len(cs),
                       converter_calls=sum(len(c['conversions']) for c in cs),
                       stage_policy=job.get('stage_policy', []),
                       wait=wait, enqueue=job['enqueue'], begin=job['begin'], end=job['end'],
                       parents=ps, metal=job['metal'])
            rows.append(row)
    rows.sort(key=lambda r: r['wait_ms'], reverse=True)
    return dict(worker=worker, wait_count=len(rows), worst=rows[:limit],
                definitions='Queue is enqueue to worker begin; queue-during-wait is its overlap with the measured wait. '
                'All converter/Metal costs are whole-job durations, not an additive partition of the wait. '
                'Child compile includes converter preparation beyond the direct converter API. '
                'Startup/load are charged to the first request of that child and overlap parent acquisition. '
                'Zero startup/load means an existing child served these requests, not that startup is free. '
                'No frame identity, GPU completion or displayed-frame attribution exists in these logs.')


def markdown(result):
    out = ['# Worst first-use waits', '', result['definitions'], '',
           '| Future | Wait ms | Queue ms (during wait) | Acquire ms | Startup / load ms | Converter API / child compile ms | Metal compile ms | Urgent |',
           '|---|---:|---:|---:|---:|---:|---:|---|']
    for r in result['worst']:
        converter = ('unknown' if r['converter_api_ms'] is None else
                     f"{r['converter_api_ms']:.3f} / {r['converter_compile_ms']:.3f}")
        out.append(f"| {r['future']} | {r['wait_ms']:.3f} | {r['queue_ms']:.3f} ({r['queue_during_wait_ms']:.3f}) | "
                   f"{r['worker_acquire_ms']:.3f} | {r['worker_startup_ms']:.3f} / {r['converter_load_ms']:.3f} | "
                   f"{converter} | {r['metal_compile_ms']:.3f} | command recording |")
    return '\n'.join(out) + '\n'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('logs', nargs='+', type=Path)
    parser.add_argument('--worker', type=int, required=True)
    parser.add_argument('--limit', type=int, default=10)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    def lines():
        for path in args.logs:
            opener = gzip.open if path.suffix == '.gz' else open
            with opener(path, 'rt') as stream:
                yield from stream
    result = analyze(lines(), args.worker, args.limit)
    args.output.with_suffix('.json').write_text(json.dumps(result, indent=2) + '\n')
    args.output.with_suffix('.md').write_text(markdown(result))
    print(markdown(result))


if __name__ == '__main__':
    main()
