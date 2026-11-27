#!/usr/bin/env python3
"""Pair single-caller, exact-profile replays by the unchanged Fossilize order.

Require exactly one complete future per input pipeline. This cannot align a
multi-caller replay or a live stream with extra late upgrades. Live shader
matches are explicit candidates by stage/AIR digest, not inferred frame IDs.
"""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
import re
import subprocess
from async_compile_metrics import fields, json_event


def load(directory, order, air):
    summary = json.loads((directory / 'summary.json').read_text())
    guest = (directory / 'guest.log').read_text()
    assert re.search(r'LIMEN_REPLAY_RESULT:requested=\d+ completed=\d+ threads=1 failed=0 ', guest), 'single caller not recorded'
    calls = [json_event(line, 'LIMEN_REPLAY_PIPELINE:') for line in guest.splitlines()
             if 'LIMEN_REPLAY_PIPELINE:' in line]
    assert [c['sequence'] for c in calls] == list(range(len(order)))
    assert [c['hash'] for c in calls] == order
    assert all(c['result'] == 0 for c in calls)
    pid = summary['replay_worker']
    jobs, active, enqueued, creators = {}, {}, [], set()
    with gzip.open(directory / 'host.log.gz', 'rt') as stream:
        for line in stream:
            event = json_event(line, 'LIMEN_PIPELINE_FUTURE:')
            if event and event['worker'] == pid:
                job = jobs.setdefault(event['id'], dict(stages=[], metal=[]))
                if event['phase'] == 'enqueue':
                    enqueued.append(event['id'])
                    creators.add(event['creator_thread'])
                if event['phase'] == 'begin':
                    active[event['thread']] = event['id']
                if event['phase'] == 'end':
                    assert active.pop(event['thread']) == event['id']
                    job['job_ms'] = event['elapsed_ns'] / 1e6
            if 'LIMEN_MSC_AUDIT:' in line:
                record = fields(line.split('LIMEN_MSC_AUDIT:', 1)[1], ':')
                if int(record['worker']) == pid:
                    jobs[int(record['future'])]['stages'].append(record)
            if 'LIMEN_METAL_CACHE_TIMING:' in line:
                record = fields(line.split('LIMEN_METAL_CACHE_TIMING:', 1)[1], ':')
                thread = int(record['thread'])
                if int(record['worker']) == pid and thread in active:
                    jobs[active[thread]]['metal'].append(record)
    assert len(order) == len(enqueued) == summary['pipeline_futures']['completed_jobs']
    assert enqueued == list(range(1, len(order) + 1)), 'not a single-caller replay'
    assert len(creators) == 1, 'multiple host creators; no order-only alignment'
    output = []
    for identity, key in zip(enqueued, order):
        job = jobs[identity]
        job.update(future=identity, pipeline=key,
                   metal_compile_ms=sum(float(x['create-ms']) for x in job['metal']))
        for stage in job['stages']:
            binary = air / (stage['key'] + '.metallib')
            stage['air_sha256'] = hashlib.sha256(binary.read_bytes()).hexdigest()
        output.append(job)
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('before', 'after', 'air', 'order', 'live_waits', 'output'):
        parser.add_argument('--' + name.replace('_', '-'), type=Path, required=True)
    args = parser.parse_args()
    order = [line.split()[1] for line in args.order.read_text().splitlines()]
    before, after = (load(p, order, args.air) for p in (args.before, args.after))
    after = {p['pipeline']: p for p in after}
    live = json.loads(args.live_waits.read_text())
    matches, counts = [], {}
    def stats(stage):
        digest = stage['air_sha256']
        if digest not in counts:
            binary = args.air / (stage['key'] + '.metallib')
            text = subprocess.check_output(['xcrun', 'metal-objdump', '-d', str(binary)], text=True, timeout=30)
            counts[digest] = dict(instructions=len(re.findall(r'^\s+(?:%[\w.]+ = |call |store |br |ret |switch )', text, re.M)),
                                  samples=len(re.findall(r'call [^@\n]*@air\.sample', text)))
        return counts[digest]
    def signatures(stages):
        return sorted((s['stage'], s['air_sha256']) for s in stages)
    for wait in live['worst']:
        candidates = []
        for first in before:
            if signatures(first['stages']) != signatures(wait['stage_policy']):
                continue
            second = after[first['pipeline']]
            for run in (first, second):
                for stage in run['stages']:
                    stage['air_counts'] = stats(stage)
            candidates.append(dict(pipeline=first['pipeline'], before=first, after=second))
        matches.append(dict(live_future=wait['future'], candidates=candidates))
        print(wait['future'], [(c['pipeline'], round(c['before']['metal_compile_ms'], 3),
                               round(c['after']['metal_compile_ms'], 3),
                               [(s['stage'], s['air_counts']) for s in c['after']['stages']]) for c in candidates])
    result = dict(order_sha256=hashlib.sha256(args.order.read_bytes()).hexdigest(),
                  pairing='same ordered Fossilize pipeline state; single caller',
                  live_binding='candidate by complete stage/AIR digest set; ambiguity retained',
                  matches=matches)
    args.output.write_text(json.dumps(result, indent=2) + '\n')


if __name__ == '__main__':
    main()
