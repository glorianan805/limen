#!/usr/bin/env python3
"""Join compute creation/first-use lead times by handles, never by global order.

Guest timestamps and host timestamps have separate origins. Each duration uses
only one clock. Select one renderer worker and one game's DXVK/Proton logs.
Ambiguous identities stay unresolved rather than being counted as successes.
"""
import argparse
from collections import defaultdict
import json
from pathlib import Path
import re


def fields(text):
    return dict(re.findall(r'(\w+)=([^\s]+)', text))


def analyze(dxvk_lines, guest_lines, host_lines, worker):
    shaders = defaultdict(lambda: defaultdict(list))
    handles = defaultdict(set)
    for line in dxvk_lines:
        if 'LIMEN_DXVK_COMPUTE ' not in line:
            continue
        event = fields(line.split('LIMEN_DXVK_COMPUTE ', 1)[1])
        for key in ['ns', 'pipeline', 'result', 'spec']:
            event[key] = int(event[key])
        shaders[event['key']][event['phase']].append(event)
    for line in guest_lines:
        if 'LIMEN_VN_COMPUTE ' in line:
            event = fields(line.split('LIMEN_VN_COMPUTE ', 1)[1])
            handles[int(event['pipeline'])].add(int(event['object']))

    active, operations, objects, jobs = {}, {}, defaultdict(set), defaultdict(dict)
    for line in host_lines:
        for tag in ['LIMEN_PIPELINE_EVENT:', 'LIMEN_PIPELINE_FUTURE:']:
            if tag not in line:
                continue
            event = json.loads(line.split(tag, 1)[1])
            if event['worker'] != worker:
                continue
            thread = event['thread']
            if tag == 'LIMEN_PIPELINE_EVENT:':
                op = event['operation']
                if event['begin']:
                    if thread in active:
                        raise ValueError('overlapping create operations on one thread')
                    active[thread] = op
                    operations[op] = dict(event, futures=set())
                else:
                    if active.pop(thread, None) != op:
                        raise ValueError('missing create begin; include all log rotations')
            else:
                identity, phase = event['id'], event['phase']
                if phase == 'wait':
                    jobs[identity].setdefault('waits', []).append(event)
                else:
                    jobs[identity][phase] = event
                if phase == 'enqueue' and thread in active:
                    operations[active[thread]]['futures'].add(identity)
        if 'LIMEN_VKR_COMPUTE ' in line:
            event = fields(line.split('LIMEN_VKR_COMPUTE ', 1)[1])
            if int(event['worker']) == worker:
                objects[int(event['object'])].add(int(event['operation']))
        if 'LIMEN_MSC_AUDIT:' in line:
            event = dict(part.split('=', 1) for part in
                         line.split('LIMEN_MSC_AUDIT:', 1)[1].strip().split(':') if '=' in part)
            if int(event['worker']) == worker:
                jobs[int(event['future'])].setdefault('host_shader_keys', set()).add(event['key'])

    rows = []
    for key, events in sorted(shaders.items()):
        row = dict(key=key, registrations=len(events['register']))
        rows.append(row)
        uses, registered = events['first-use-begin'], events['register']
        if not uses or not registered:
            row['status'] = 'not-first-used' if not uses else 'missing-registration'
            continue
        if len(uses) != 1 or len(registered) != 1:
            row['status'] = 'ambiguous-repeated-shader'
            continue
        row['creation_to_first_use_ms'] = (uses[0]['ns']-registered[0]['ns'])/1e6
        returned = events['first-use-return']
        if len(returned) != 1 or not returned[0]['pipeline']:
            row['status'] = 'specialized-or-no-standalone-handle'
            continue
        handle = returned[0]['pipeline']
        wire_ids = handles[handle]
        ops = set().union(*(objects[obj] for obj in wire_ids))
        if len(wire_ids) != 1 or len(ops) != 1:
            row['status'] = 'unresolved-or-reused-pipeline-handle'
            continue
        op = operations.get(next(iter(ops)))
        if not op or op['count'] != 1 or len(op['futures']) != 1:
            row['status'] = 'unresolved-or-batched-host-future'
            continue
        identity = next(iter(op['futures']))
        job = jobs[identity]
        row.update(pipeline=handle, object=next(iter(wire_ids)), future=identity)
        row['host_shader_keys'] = sorted(job.get('host_shader_keys', []))
        if not all(phase in job for phase in ['enqueue', 'begin', 'end']):
            row['status'] = 'incomplete-future'
            continue
        start, begin, end = (job[phase]['timestamp_ns'] for phase in ['enqueue', 'begin', 'end'])
        row.update(queue_ms=(begin-start)/1e6, host_compile_ms=(end-begin)/1e6,
                   compile_result=job['end']['result'])
        loads = events['load-begin']
        row['load_job_seen_before_first_use'] = any(e['ns'] < uses[0]['ns'] for e in loads)
        waits = [e['elapsed_ns']/1e6 for e in job.get('waits', [])
                 if e.get('use', {}).get('reason') == 'compute']
        row['compute_waits_ms'] = waits
        row['max_compute_wait_ms'] = max(waits, default=0)
        row['status'] = 'joined'
        row['fails_1s_50ms_gate'] = (row['creation_to_first_use_ms'] >= 1000
                                    and row['max_compute_wait_ms'] > 50)
    return dict(worker=worker, shaders=rows,
                failures=[r['key'] for r in rows if r.get('fails_1s_50ms_gate')],
                unresolved_used=[r['key'] for r in rows if r['status'] not in ('joined', 'not-first-used')])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dxvk', required=True, type=Path)
    parser.add_argument('--guest', required=True, type=Path)
    parser.add_argument('--host', required=True, type=Path)
    parser.add_argument('--worker', required=True, type=int)
    args = parser.parse_args()
    logs = [p.read_text(errors='replace').splitlines() for p in [args.dxvk, args.guest, args.host]]
    print(json.dumps(analyze(*logs, args.worker), indent=2))
