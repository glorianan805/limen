#!/usr/bin/env python3
"""Summarize host compiler observations without inventing missing timing data.

Pass rotated logs oldest first. Pipeline call durations are synchronous host
create time, a stall proxy, not proof of a guest/render-thread wait. Stage path
counts include cache hits. Metal timing and converter child timing overlap the
parent round trip and must never be added together as a wall-clock total.
"""
import argparse
from collections import Counter, defaultdict
import json
import math
from pathlib import Path
import re


def distribution(values):
    if not values:
        return None
    values = sorted(values)
    def percentile(q):
        return values[max(0, math.ceil(len(values) * q) - 1)]
    return dict(count=len(values), total_ms=sum(values), p50_ms=percentile(.5),
                p90_ms=percentile(.9), p99_ms=percentile(.99), max_ms=values[-1],
                over_50ms_share=sum(x > 50 for x in values) / len(values),
                over_100ms_share=sum(x > 100 for x in values) / len(values))


def fields(line, separator=' '):
    return dict(part.split('=', 1) for part in line.strip().split(separator) if '=' in part)


def json_event(line, prefix):
    if prefix not in line:
        return None
    try:
        return json.JSONDecoder().raw_decode(line.split(prefix, 1)[1])[0]
    except (ValueError, TypeError):
        return None


def present_histogram(value):
    """Use the shipped producer's logarithmic bins; never call them displayed frames."""
    if value.get('producer') not in ('venus-queue-present-call', 'neptune-wsi-present-call'):
        raise ValueError('unsupported present producer')
    h = value['intervals']
    bins = h['bins']
    if len(bins) != 1024 or any(type(n) is not int or n < 0 for n in bins):
        raise ValueError('invalid present histogram')
    count = sum(bins)
    if not count:
        return None
    def quantile(q):
        rank = max(1, math.ceil(count * q))
        for i, n in enumerate(bins):
            rank -= n
            if rank <= 0:
                base = 1 << (i // 32)
                us = i if i < 32 else base + base * (i % 32) // 32 + base // 64
                return min(us, h['maximum_us']) / 1000
    return dict(source=value['producer'], app=value['app_name'], pid=value['pid'],
                samples=count, total_ms=h['total_us'] / 1000, p99_ms=quantile(.99),
                max_ms=h['maximum_us'] / 1000, completed=value['completed'],
                percentile_method='shipped logarithmic histogram representative')


def summarize_futures(futures, context, errors):
    jobs = [j for j in futures.values() if context is None or j.get('context') == context]
    if not jobs:
        return None

    def concurrency(intervals):
        changes = Counter()
        for start, end in intervals:
            changes[start] += 1
            changes[end] -= 1
        if not changes:
            return dict(max=0, mean=None)
        current = maximum = integral = 0
        times = sorted(changes)
        previous = times[0]
        for t in times:
            integral += current * (t - previous)
            current += changes[t]
            maximum = max(maximum, current)
            previous = t
        span = times[-1] - times[0]
        return dict(max=maximum, mean=integral / span if span else None)

    pending, running, queue, compile_ms, waits = [], [], [], [], []
    failed = cancelled = caller_compiles = skipped_draws = skipped_jobs = unresolved_skips = incomplete_skips = 0
    skipped_ready_ms = []
    waits_by_reason = defaultdict(list)
    ready_uses = 0
    threads = set()
    for job in jobs:
        ready_uses += 'ready' in job
        for wait in job['waits']:
            reason = wait.get('use', {}).get('reason', 'unclassified')
            waits_by_reason[reason].append(wait['elapsed_ns'] / 1e6)
        enqueue, begin, end, discard = (job.get(k) for k in ('enqueue', 'begin', 'end', 'discard'))
        skip = job.get('skip_summary')
        if skip:
            skipped_jobs += 1
            skipped_draws += skip['draws']
            if end and end['result'] == 0 and skip['ready_ns']:
                skipped_ready_ms.append(max(0, skip['ready_ns'] - skip['first_ns']) / 1e6)
            else:
                unresolved_skips += 1
        elif job.get('first-skip'):
            skipped_jobs += 1
            skipped_draws += 1  # Minimum only: the worker exited before retirement.
            unresolved_skips += 1
            incomplete_skips += 1
        if enqueue and (end or discard):
            terminal = end or discard
            if terminal['timestamp_ns'] >= enqueue['timestamp_ns']:
                pending.append((enqueue['timestamp_ns'], terminal['timestamp_ns']))
            else:
                errors['nonmonotonic_future'] += 1
        elif enqueue:
            errors['unfinished_future'] += 1
        if begin and end:
            if end['timestamp_ns'] >= begin['timestamp_ns']:
                running.append((begin['timestamp_ns'], end['timestamp_ns']))
                compile_ms.append(end['elapsed_ns'] / 1e6)
                failed += end['result'] < 0
                threads.add(begin['thread'])
                caller_compiles += any(w['thread'] == begin['thread'] for w in job['waits'])
                if enqueue and begin['timestamp_ns'] >= enqueue['timestamp_ns']:
                    queue.append((begin['timestamp_ns'] - enqueue['timestamp_ns']) / 1e6)
            else:
                errors['nonmonotonic_future'] += 1
        elif begin or end:
            errors['unmatched_future_execution'] += 1
        cancelled += bool(discard)
        waits.extend(w['elapsed_ns'] / 1e6 for w in job['waits'])
    return dict(observed_jobs=len(jobs), completed_jobs=len(compile_ms),
                failed_jobs=failed, discarded_jobs=cancelled,
                unknown_context_jobs=sum('context' not in j for j in jobs),
                pending=concurrency(pending), running=concurrency(running),
                queue_wait=distribution(queue), compilation=distribution(compile_ms),
                first_use_wait=distribution(waits),
                first_use_wait_by_reason={key: distribution(values) for key, values in sorted(waits_by_reason.items())},
                first_uses_ready=ready_uses,
                skipped_draws=skipped_draws, skipped_jobs=skipped_jobs,
                skipped_compile_completion=distribution(skipped_ready_ms),
                unresolved_skipped_jobs=unresolved_skips,
                incomplete_skip_summaries=incomplete_skips,
                compile_threads=sorted(threads), compiles_on_waiting_thread=caller_compiles,
                definitions='Jobs, not stage counts; pending includes queued work. Compilation and first-use waits overlap. No displayed-frame claim.')


def summarize(lines, context=None, worker_id=None):
    active, complete, errors = {}, [], Counter()
    maxima, inflight = Counter(), Counter()
    paths, reasons, caches = Counter(), Counter(), Counter()
    phases = defaultdict(list)
    frames = defaultdict(list)
    previous_frames = {}
    guest_calls = []
    diagnostic_drains = []
    timelines = defaultdict(list)
    threads = defaultdict(set)
    structured_paths = False
    legacy_paths, legacy_reasons = Counter(), Counter()
    futures = {}
    future_threads = {}
    worker_contexts = defaultdict(set)
    query_draws = {}

    for line in lines:
        # The guest's console is not a host renderer observation.
        if '[stdout]' in line.split('LIMEN_', 1)[0]:
            continue
        query = json_event(line, 'LIMEN_QUERY_DRAWS:')
        if query is not None:
            try:
                if worker_id is not None and query['worker'] != worker_id:
                    continue
                for key in ('worker', 'command_buffer', 'recording', 'draw_commands',
                            'attempted', 'admitted', 'skipped'):
                    if type(query[key]) is not int or query[key] < 0:
                        raise ValueError()
                if query['attempted'] != query['admitted'] + query['skipped']:
                    raise ValueError()
                key = (query['worker'], query['recording'], query['reason'])
                if key in query_draws:
                    raise ValueError()
                query_draws[key] = query
            except (KeyError, ValueError, TypeError):
                errors['invalid_query_draws'] += 1
            continue
        event = json_event(line, 'LIMEN_REPLAY_PIPELINE:')
        if event is not None and context is None and worker_id is None:
            if (isinstance(event, dict) and type(event.get('duration_ns')) is int
                    and event['duration_ns'] >= 0 and type(event.get('result')) is int):
                guest_calls.append(event)
            else:
                errors['invalid_guest_pipeline_event'] += 1
            continue
        if 'LIMEN_REPLAY_DRAIN:' in line and context is None and worker_id is None:
            try:
                values = fields(line.split('LIMEN_REPLAY_DRAIN:', 1)[1])
                duration, result = int(values['duration_ns']), int(values['result'])
                if values['diagnostic'] != '1' or duration < 0:
                    raise ValueError()
                diagnostic_drains.append((duration / 1e6, result))
            except (KeyError, ValueError):
                errors['invalid_diagnostic_drain'] += 1
            continue
        event = json_event(line, 'LIMEN_PIPELINE_EVENT:')
        if event is not None:
            try:
                ctx, worker, op, n = (event[k] for k in ('context', 'worker', 'operation', 'count'))
                if not all(type(x) is int and x > 0 for x in (ctx, worker, op, n)):
                    raise ValueError()
                if (type(event['begin']) is not bool or type(event['host_ns']) is not int
                        or event['host_ns'] < 0 or type(event['result']) is not int):
                    raise ValueError()
                if any(event.get(k) is not None and
                       (type(event[k]) is not int or event[k] < 0)
                       for k in ('timestamp_ns', 'thread', 'ring')):
                    raise ValueError()
                key = (worker, op)
                group = (ctx, worker, event.get('ring'))
                worker_contexts[worker].add(ctx)
                if worker_id is not None and worker != worker_id:
                    continue
                if context is not None and ctx != context:
                    continue
                groups = [(ctx, worker, None)]
                if group[2] is not None:
                    groups.append(group)
                if event['begin']:
                    if key in active:
                        errors['duplicate_begin'] += 1
                        continue
                    active[key] = event
                    for g in groups:
                        inflight[g] += n
                        maxima[g] = max(maxima[g], inflight[g])
                        timelines[g].append((event.get('timestamp_ns'), n))
                        if event.get('thread') is not None:
                            threads[g].add(event['thread'])
                else:
                    begin = active.get(key)
                    if begin is None:
                        errors['unmatched_end'] += 1
                        continue
                    if any(begin.get(k) != event.get(k) for k in ('context', 'count', 'thread', 'ring')):
                        errors['mismatched_end'] += 1
                        continue
                    if (begin.get('timestamp_ns') is not None and event.get('timestamp_ns') is not None
                            and event['timestamp_ns'] < begin['timestamp_ns']):
                        errors['nonmonotonic_timestamp'] += 1
                        continue
                    active.pop(key)
                    for g in groups:
                        inflight[g] -= n
                        timelines[g].append((event.get('timestamp_ns'), -n))
                    complete.append(event)
            except (KeyError, ValueError, TypeError):
                errors['invalid_pipeline_event'] += 1
            continue

        event = json_event(line, 'LIMEN_PIPELINE_FUTURE:')
        if event is not None:
            try:
                if (not isinstance(event, dict)
                        or not all(type(event.get(k)) is int and event[k] > 0
                                   for k in ('worker', 'id', 'creator_thread', 'thread', 'count'))
                        or not all(type(event.get(k)) is int and event[k] >= 0
                                   for k in ('elapsed_ns', 'timestamp_ns'))
                        or type(event.get('result')) is not int
                        or event.get('phase') not in ('enqueue', 'begin', 'end', 'wait', 'ready', 'discard', 'retire', 'first-skip')):
                    raise ValueError()
                key = (event['worker'], event['id'])
                if worker_id is not None and event['worker'] != worker_id:
                    continue
                job = futures.setdefault(key, dict(waits=[]))
                phase = event['phase']
                if phase == 'wait':
                    job['waits'].append(event)
                elif phase in job:
                    errors['duplicate_future_' + phase] += 1
                else:
                    job[phase] = event
                if phase == 'enqueue':
                    owners = [e for e in active.values() if e['worker'] == event['worker']
                              and e.get('thread') == event['creator_thread']]
                    if len(owners) == 1:
                        job['context'] = owners[0]['context']
                        job['creation_ring'] = owners[0].get('ring')
                    elif not owners and len(worker_contexts[event['worker']]) == 1:
                        # A late upgrade is queued from command recording,
                        # outside creation. Never guess if the worker has
                        # appeared with more than one context in these logs.
                        job['context'] = next(iter(worker_contexts[event['worker']]))
                if phase == 'begin':
                    future_threads[(event['worker'], event['thread'])] = key
                elif phase == 'end':
                    future_threads.pop((event['worker'], event['thread']), None)
            except (KeyError, ValueError, TypeError):
                errors['invalid_future_event'] += 1
            continue

        if 'LIMEN_PIPELINE_SKIP:' in line:
            try:
                f = fields(line.split('LIMEN_PIPELINE_SKIP:', 1)[1])
                pid, identity = int(f['worker']), int(f['future'])
                if worker_id is not None and pid != worker_id:
                    continue
                values = {k: int(f[k]) for k in ('draws', 'first_ns', 'ready_ns')}
                if f['phase'] != 'complete' or values['draws'] <= 0 or min(values.values()) < 0:
                    raise ValueError()
                job = futures[(pid, identity)]
                if 'skip_summary' in job:
                    raise ValueError()
                job['skip_summary'] = values
            except (KeyError, ValueError):
                errors['invalid_skip_summary'] += 1
            continue

        def belongs(worker, thread, future=None):
            if worker_id is not None and int(worker) != worker_id:
                return False
            if context is None:
                return True
            if future:
                return futures.get((int(worker), future), {}).get('context') == context
            running = future_threads.get((int(worker), int(thread)))
            if running is not None:
                return futures[running].get('context') == context
            matches = [v for v in active.values() if v['worker'] == int(worker)
                       and v.get('thread') == int(thread)]
            return len(matches) == 1 and matches[0]['context'] == context
        event = json_event(line, 'LIMEN_SHADER_COMPILE:')
        if event is not None and (not isinstance(event, dict)
                or not all(type(event.get(k)) is int and event[k] > 0 for k in ('worker', 'thread', 'stages'))
                or event.get('path') not in ('msc', 'msl', 'meta-msl', 'failed')
                or event.get('reason') not in ('none', 'worker', 'transform-feedback', 'unsupported', 'other')
                or (event.get('future') is not None and
                    (type(event['future']) is not int or event['future'] < 0))):
            errors['invalid_compiler_event'] += 1
            continue
        if event and belongs(event['worker'], event['thread'], event.get('future')):
            structured_paths = True
            paths[event['path']] += event['stages']
            if event['reason'] != 'none':
                reasons[event['reason']] += event['stages']
        try:
            match = re.search(r'LIMEN_KK_SHADER_COMPILER path=(\S+) stages=(\d+)(?: reason=(.*))?', line)
            if match and context is None and worker_id is None:
                legacy_paths[match[1]] += int(match[2])
                if match[3]:
                    legacy_reasons[match[3]] += int(match[2])
            if context is None and worker_id is None and 'LIMEN_KK_MSC_CACHE ' in line:
                f = fields(line.split('LIMEN_KK_MSC_CACHE ', 1)[1])
                if 'kind' in f and 'result' in f:
                    caches['air:' + f['kind'] + ':' + f['result']] += 1
            if context is None and worker_id is None and 'LIMEN_METAL_CACHE:kind=' in line:
                f = fields(line.split('LIMEN_METAL_CACHE:', 1)[1], ':')
                if 'archive-hit' in f:
                    caches['metal:' + f['kind'] + ':' + ('hit' if f['archive-hit'] == '1' else 'miss')] += 1
            if 'LIMEN_METAL_CACHE_TIMING:' in line:
                f = fields(line.split('LIMEN_METAL_CACHE_TIMING:', 1)[1], ':')
                if not belongs(f['worker'], f['thread']):
                    continue
                for name in ('prepare', 'gate', 'lookup', 'create', 'checkpoint', 'total'):
                    if name + '-ms' in f:
                        phases[f"metal:{f['kind']}:{f['reuse']}:{name}"].append(float(f[name + '-ms']))
            if 'LIMEN_KK_MSC_WORKER_PROFILE ' in line:
                f = fields(line.split('LIMEN_KK_MSC_WORKER_PROFILE ', 1)[1])
                if (context is not None or worker_id is not None) and (f.get('phase') != 'parent' or not belongs(f['pid'], f['thread'])):
                    continue
                for name in ('serialize', 'acquire', 'roundtrip', 'finalize', 'compile', 'service'):
                    if name + '_ns' in f:
                        phases[f"msc:{f['phase']}:{name}"].append(int(f[name + '_ns']) / 1e6)
            if 'LIMEN_KK_MSC_CACHE_TIMING ' in line:
                f = fields(line.split('LIMEN_KK_MSC_CACHE_TIMING ', 1)[1])
                if belongs(f['worker'], f['thread']):
                    kind = {'1': 'dxil', '2': 'air', '3': 'negative'}.get(f['kind'], 'record')
                    phases[f"msc-cache:{kind}:{f['result']}:lookup"].append(int(f['elapsed_ns']) / 1e6)
            if context is None and worker_id is None and 'LIMEN_KK_MSC_CONVERSION ' in line:
                f = fields(line.split('LIMEN_KK_MSC_CONVERSION ', 1)[1])
                phases[f"msc:converter:success-{f['success']}"].append(int(f['elapsed_ns']) / 1e6)
            event = json_event(line, 'LIMEN_FRAME_EVENT:')
            if worker_id is None and event and event.get('source') in ('displayed', 'present-call'):
                key = (event['source'], event['context'])
                if key in previous_frames:
                    delta = event['timestamp_ns'] - previous_frames[key]
                    if delta > 0:
                        frames[str(key)].append(delta / 1e6)
                    else:
                        errors['nonmonotonic_frame'] += 1
                previous_frames[key] = event['timestamp_ns']

        except (KeyError, TypeError, ValueError, OverflowError, AttributeError):
            errors['invalid_auxiliary_record'] += 1

    errors['unmatched_begin'] = len(active)
    groups = []
    for (ctx, worker, ring), maximum in sorted(maxima.items(), key=lambda x: str(x[0])):
        events = [e for e in complete if e['context'] == ctx and e['worker'] == worker and
                  (ring is None or e.get('ring') == ring)]
        group = (ctx, worker, ring)
        timeline = timelines[group]
        mean = None
        if timeline and all(type(t) is int and t >= 0 for t, _ in timeline):
            # Threads can be preempted between timestamping and writing a
            # record. Arrival order mustn't invent overlapping calls.
            changes = Counter()
            for t, delta in timeline:
                changes[t] += delta
            times = sorted(changes)
            current, integral = 0, 0
            previous = times[0]
            maximum = max(delta for _, delta in timeline)
            for t in times:
                integral += current * (t - previous)
                current += changes[t]
                maximum = max(maximum, current)
                previous = t
            span = times[-1] - times[0]
            mean = integral / span if span else None
        groups.append(dict(context=ctx, worker=worker, ring=ring,
                           threads=sorted(threads[group]),
                           scope='context' if ring is None else 'ring',
                           calls=len(events), pipelines=sum(e['count'] for e in events),
                           failed_calls=sum(e['result'] < 0 for e in events),
                           max_inflight=maximum,
                           mean_inflight=mean,
                           host_create=distribution([e['host_ns'] / 1e6 for e in events])))
    unavailable = ['guest render-thread waits (host create is a proxy)']
    if not any(k.startswith('msc-cache:') for k in phases):
        unavailable += ['MSC hit/miss lookup timing (cache timing producer was off)']
    if not complete or any(e.get('timestamp_ns') is None for e in complete):
        unavailable += ['time-weighted mean in-flight for legacy events']
    if not phases:
        unavailable += ['MSC/Metal/queue/cache timing split (profiling was off)']
    if not any(key.startswith("('displayed',") for key in frames):
        unavailable += ['displayed-frame p99/max (no displayed-frame producer)']
    future_summary = summarize_futures(futures, context, errors)
    query_totals = {}
    # These records have worker ownership, not a Vulkan context ID. A context
    # filter alone cannot safely assign them to one of a worker's contexts.
    if context is None or worker_id is not None:
        for query in query_draws.values():
            totals = query_totals.setdefault(query['reason'], dict(attempted=0, admitted=0, skipped=0))
            for key in totals:
                totals[key] += query[key]
    return dict(schema=1, pipeline_groups=groups, incomplete=dict(errors),
                query_draws=query_totals,
                pipeline_futures=future_summary,
                guest_create=distribution([e['duration_ns'] / 1e6 for e in guest_calls]),
                guest_failed_calls=sum(e['result'] != 0 for e in guest_calls),
                diagnostic_completion_barrier=distribution([d for d, _ in diagnostic_drains]),
                diagnostic_completion_failures=sum(r != 0 for _, r in diagnostic_drains),
                host_create=distribution([e['host_ns'] / 1e6 for e in complete]),
                stage_selections=dict(paths if structured_paths else legacy_paths),
                fallback_reasons=dict(reasons if structured_paths else legacy_reasons),
                cache_events=dict(caches), time_split={k: distribution(v) for k, v in sorted(phases.items())},
                frame_intervals={k: distribution(v) for k, v in frames.items()},
                unavailable=unavailable,
                definitions='Nearest-rank percentiles; stage selections include hits. Timings overlap; do not sum phases.')


def markdown(result):
    rows = ['| Context / worker / ring | Host thread(s) | Pipelines | Max / mean in-flight | Total host create | p50 / p90 / p99 / max |',
            '|---|---|---:|---:|---:|---:|']
    for g in result['pipeline_groups']:
        d = g['host_create']
        if not d:
            continue
        mean = 'unavailable' if g['mean_inflight'] is None else f"{g['mean_inflight']:.3f}"
        rows.append(f"| {g['context']} / {g['worker']} / {g['ring'] if g['ring'] is not None else 'all/unknown'} | "
                    + (', '.join(map(str, g.get('threads', []))) or 'unavailable')
                    + f" | {g['pipelines']} | {g['max_inflight']} / {mean} | {d['total_ms']:.3f} ms | "
                    + ' / '.join(f"{d[k]:.3f}" for k in ('p50_ms', 'p90_ms', 'p99_ms', 'max_ms')) + ' ms |')
    rows += ['', 'Host create time is a stall proxy; it is not displayed-frame timing.', '',
             'Unavailable: ' + '; '.join(result['unavailable']) + '.', '',
             'Incomplete events: ' + json.dumps(result['incomplete'], sort_keys=True), '']
    def timing_row(label, d):
        return f"| {label} | {d['count']} | {d['total_ms']:.3f} | " + ' / '.join(
            f"{d[k]:.3f}" for k in ('p50_ms', 'p90_ms', 'p99_ms', 'max_ms')) + ' |'
    rows += ['| Observed call | Count | Total (ms) | p50 / p90 / p99 / max (ms) |',
             '|---|---:|---:|---:|']
    thresholds = []
    for label, d in [('Host create', result['host_create']), ('Guest synchronous replay create', result.get('guest_create'))]:
        if d:
            rows.append(timing_row(label, d))
            thresholds += [f"{label}: {100*d['over_50ms_share']:.2f}% over 50 ms; {100*d['over_100ms_share']:.2f}% over 100 ms.", '']
    rows += ['', *thresholds, 'Stage selections (including reuse): ' + json.dumps(result['stage_selections'], sort_keys=True),
             'Fallback reasons: ' + json.dumps(result['fallback_reasons'], sort_keys=True), '',
             '| Cache observation | Count |', '|---|---:|']
    rows += [f'| {key} | {count} |' for key, count in sorted(result['cache_events'].items())]
    if result.get('diagnostic_completion_barrier'):
        rows += ['', 'Create-only replay completion barrier; this is not a first-use wait or a frame time.', '',
                 '| Diagnostic | Count | Total (ms) | p50 / p90 / p99 / max (ms) |',
                 '|---|---:|---:|---:|',
                 timing_row('Completion barrier', result['diagnostic_completion_barrier']),
                 '', f"Failures: {result['diagnostic_completion_failures']}.", '']
    rows += ['', 'Timings overlap; do not add them into a wall-clock total.', '',
             '| Phase | Count | Total (ms) | p50 / p90 / p99 / max (ms) |', '|---|---:|---:|---:|']
    rows += [timing_row(key, d) for key, d in result['time_split'].items()]
    present = [d for d in result.get('present_call_intervals', []) if d]
    if present:
        rows += ['', 'Present-call intervals; these are not displayed frames.', '',
                 '| Application / PID | Samples | p99 (ms) | Max (ms) | Completed |', '|---|---:|---:|---:|---|']
        rows += [f"| {d['app']} / {d['pid']} | {d['samples']} | {d['p99_ms']:.3f} | {d['max_ms']:.3f} | {d['completed']} |" for d in present]
    if result['frame_intervals']:
        rows += ['', '| Timestamped source | Count | Total (ms) | p50 / p90 / p99 / max (ms) |', '|---|---:|---:|---:|']
        rows += [timing_row(key, d) for key, d in result['frame_intervals'].items()]
    future = result.get('pipeline_futures')
    if future:
        rows += ['', f"Deferred jobs: {future['completed_jobs']} completed, {future['failed_jobs']} failed, {future['discarded_jobs']} discarded.",
                 f"Max pending / running: {future['pending']['max']} / {future['running']['max']}; compiles on a waiting thread: {future['compiles_on_waiting_thread']}.",
                 'Compilation and first-use waits overlap. These are jobs, not stage counts.', '',
                 '| Deferred phase | Count | Total (ms) | p50 / p90 / p99 / max (ms) |', '|---|---:|---:|---:|']
        rows += [timing_row(k, future[k]) for k in ('queue_wait', 'compilation', 'first_use_wait') if future[k]]
        if future.get('skipped_jobs'):
            qualifier = ' (minimum; incomplete retirement logs)' if future.get('incomplete_skip_summaries') else ''
            rows += ['', f"Skipped draw attempts{qualifier}: {future['skipped_draws']} across {future['skipped_jobs']} pipelines; "
                     f"{future['unresolved_skipped_jobs']} cancelled/failed or unfinished.",
                     'Completion windows end at compiler completion, not a displayed effect.']
            if future['skipped_compile_completion']:
                rows += [timing_row('first skip to compile completion', future['skipped_compile_completion'])]
    rows += ['']
    return '\n'.join(rows)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('logs', type=Path, nargs='+')
    p.add_argument('--context', type=int)
    p.add_argument('--worker', type=int, help='Renderer worker PID; separates launches that reuse a context ID')
    p.add_argument('--present', type=Path, action='append', default=[],
                   help='Final per-process .present.json snapshots; do not combine cumulative versions')
    p.add_argument('--output', type=Path, required=True, help='Output basename (.json and .md)')
    a = p.parse_args()
    def lines():
        for log in a.logs:
            with log.open(errors='replace') as stream:
                yield from stream
    result = summarize(lines(), a.context, a.worker)
    result['present_call_intervals'] = [present_histogram(json.loads(p.read_text())) for p in a.present]
    a.output.parent.mkdir(parents=True, exist_ok=True)
    a.output.with_suffix('.json').write_text(json.dumps(result, indent=2) + '\n')
    a.output.with_suffix('.md').write_text(markdown(result))
    print(markdown(result))


if __name__ == '__main__':
    main()
