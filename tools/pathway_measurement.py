"""Analysis for pathway profiling; unavailable costs stay null, never zero.

Extend Limen's measurement contract with opt-in inclusive spans. These are
observations, not disjoint accounting buckets or application frame timings.
"""
from __future__ import annotations

import collections
import json
import math
from pathlib import Path
import re
import statistics
import html
import gzip
import hashlib


def store_frame_trace(run: dict, directory: Path) -> None:
    """Keep full host event records once per phase, outside summary JSON."""
    presentation = run['measurements']['presentation']
    frames = presentation.pop('frames', None)
    if frames is None:
        return
    raw = ''.join(json.dumps(row, separators=(',', ':'))+'\n' for row in frames).encode()
    name = run['comparison_identity']['cache_state']+'-presentations.jsonl.gz'
    (directory/name).write_bytes(gzip.compress(raw,mtime=0))
    presentation['frame_trace'] = dict(path=name, records=len(frames), uncompressed_sha256=hashlib.sha256(raw).hexdigest(),
                                     semantics='host presentation events; not application frames')

PROFILE_PREFIX = "LIMEN_PROFILE "
PRESENT = re.compile(
    r"presentation completed: path=([^,]+), frame=(\d+), drawable=(\d+), "
    r"flush_to_present_callback_us=(\d+), drawable_presented_time_seconds=([\d.]+)"
    r"(?:, flush_since_presenter_start_us=(?P<flush_since_presenter_start_us>\d+)"
    r", flush_to_acquire_start_us=(?P<flush_to_acquire_start_us>\d+)"
    r", flush_to_acquire_end_us=(?P<flush_to_acquire_end_us>\d+)"
    r", flush_to_encode_end_us=(?P<flush_to_encode_end_us>\d+))?"
)
HOME_CONFIG = r"session=(?P<session>[^,\s]+), configuration=(?P<configuration>[^,\s]+)"
HOME_SLOT = r"slot=(?P<slot>\d+), generation=(?P<generation>\d+)"
HOME_TIME = r"\d+\.\d{9}"
HOME_PUBLICATION = re.compile(
    rf"Embedded frame publication: {HOME_CONFIG}, {HOME_SLOT}, "
    rf"flush=(?P<flush>{HOME_TIME}), publish_start=(?P<publish_start>{HOME_TIME}), "
    rf"publish_end=(?P<publish_end>{HOME_TIME}), published=(?P<published>true|false)"
)
HOME_SUBMISSION = re.compile(
    rf"Home frame submitted: {HOME_CONFIG}, {HOME_SLOT}, "
    rf"received=(?P<received>{HOME_TIME}), acquire_start=(?P<acquire_start>{HOME_TIME}), "
    rf"acquire_end=(?P<acquire_end>{HOME_TIME}), commit=(?P<commit>{HOME_TIME})"
)
HOME_DISPLAY = re.compile(
    rf"Home drawable presented: {HOME_SLOT}, time=(?P<display>{HOME_TIME}), "
    rf"{HOME_CONFIG}, callback=(?P<callback>{HOME_TIME})"
)
LAYERS = ("guest_app_translator", "guest_driver_transport", "vmm", "renderer_ipc", "host_decode", "host_driver_cpu", "gpu", "presentation")


def heaven_results(text: str) -> list[dict]:
    plain = html.unescape(re.sub(r'<[^>]+>',' ',text)).replace('\u00a0',' ')
    results = []
    for block in plain.split('Benchmark results:')[1:]:
        result = {}
        for key,label in [('seconds','Time'),('frames','Frames'),('fps','FPS'),('min_fps','Min FPS'),('max_fps','Max FPS'),('score','Score')]:
            match = re.search(r'\b'+label+r':\s*([\d.]+)',block)
            if match:
                result[key] = float(match[1])
        if len(result) == 6:
            result['source'] = 'Heaven engine log; requires window result-screen review'
            result['fps_consistent_with_frames_and_time'] = abs(result['frames']/result['seconds']-result['fps']) < .01 if result['seconds'] else False
            results.append(result)
    return results


def glmark2_results(text: str) -> list[dict]:
    results = []
    for match in re.finditer(r'^\[([^\]]+)\]\s+([^\n]*?):\s*FPS:\s*(\d+(?:\.\d+)?)\s+FrameTime:\s*(\d+(?:\.\d+)?)\s+ms\s*$', text, re.MULTILINE):
        results.append(dict(scene=match[1], settings=match[2], fps=float(match[3]),
                            frame_time_ms=float(match[4]), source='glmark2 scene result'))
    return results


def superposition_results(text: str) -> list[dict]:
    """Read complete engine automation results, never an interim HUD average."""
    results = []
    blocks = re.split(r'(?m)^Iteration:\s*\d+\s*$', text)
    for block in blocks:
        result = {}
        for field, label in [('fps', 'FPS'), ('score', 'Score'),
                             ('min_fps', 'Min FPS'), ('max_fps', 'Max FPS')]:
            match = re.search(r'(?m)^' + label + r':\s*(\d+(?:\.\d+)?)\s*$', block)
            if match:
                result[field] = float(match[1])
        if (len(result) == 4 and result['fps'] > 0 and result['score'] > 0
                and result['min_fps'] <= result['fps'] <= result['max_fps']):
            result['source'] = 'Superposition engine automation report; requires gameplay window review'
            results.append(result)
    return results


def quake_results(text: str) -> list[dict]:
    """Read completed timedemos, allowing the engine's one-decimal rounding."""
    results = []
    pattern = r'^\s*(\d+) frames\s+(\d+(?:\.\d+)?) seconds\s+(\d+(?:\.\d+)?) fps\s*$'
    for match in re.finditer(pattern, text, re.MULTILINE):
        frames, seconds, fps = map(float, match.groups())
        if not frames or not seconds or not fps:
            continue
        consistent = (frames / (seconds + .05) <= fps + .05
                      and frames / max(seconds - .05, .001) >= fps - .05)
        results.append(dict(frames=frames, seconds=seconds, fps=fps,
                            fps_consistent_with_frames_and_time=consistent,
                            source='Quake timedemo console; requires playback window review'))
    return results


def heaven_phase_results(results: list[dict], phases: list[dict], cache_state: str,
                         label: str = 'Heaven') -> dict:
    """Assign one completed benchmark per requested F9 pass, or keep it unassigned."""
    states = [phase['cache_state'] for phase in phases]
    if len(results) != len(states) or states.count(cache_state) != 1:
        return dict(benchmark_results=[], unassigned_benchmark_results=results,
                    benchmark_result_error=f'expected {len(states)} completed {label} results; observed {len(results)}; phase assignment unavailable')
    return dict(benchmark_results=[results[states.index(cache_state)]])


def process_summary(text: str, start_ns: int, end_ns: int) -> list[dict]:
    """CPU deltas only between in-window samples; no invented boundary work."""
    grouped = {}
    for line in text.splitlines():
        if not line.strip():
            continue
        row = json.loads(line)
        if start_ns <= row['epoch_ns'] <= end_ns:
            grouped.setdefault((row['pid'], row.get('start_ticks')), []).append(row)
    results = []
    for (pid, _), rows in grouped.items():
        rows.sort(key=lambda r:r['epoch_ns'])
        if len(rows) < 2:
            continue
        seconds = (rows[-1]['epoch_ns']-rows[0]['epoch_ns']) / 1e9
        values = [r['cpu_percent_interval'] for r in rows[1:] if r.get('cpu_percent_interval') is not None]
        results.append(dict(pid=pid, name=rows[-1].get('name', rows[-1].get('command')), sampled_seconds=seconds,
                            mean_cpu_percent=sum(values)/len(values) if values else None, peak_rss_bytes=max(r['rss_bytes'] for r in rows)))
    return sorted(results,key=lambda r:r['mean_cpu_percent'] or 0,reverse=True)


def percentile(values: list[float], fraction: float) -> float | None:
    return sorted(values)[max(0, math.ceil(len(values) * fraction) - 1)] if values else None


def home_presentation(text: str, *, include_frames: bool = False) -> list[dict]:
    """Join Home and VMM logs using the identity of each shared slot use."""
    frames = collections.defaultdict(dict)
    for pattern in (HOME_PUBLICATION, HOME_SUBMISSION, HOME_DISPLAY):
        for match in pattern.finditer(text):
            fields = match.groupdict()
            key = tuple(fields.pop(name) for name in ("session", "configuration", "slot", "generation"))
            if "published" in fields:
                frames[key]["published"] = fields.pop("published") == "true"
            frames[key].update({name: float(value) for name, value in fields.items()})

    configurations = collections.defaultdict(list)
    for (session, configuration, slot, generation), frame in frames.items():
        if include_frames:
            frame.update(slot=int(slot), generation=int(generation))
        configurations[session, configuration].append(frame)

    stages = (
        ("flush_to_publication", "flush", "publish_start"),
        ("publication_call", "publish_start", "publish_end"),
        ("publication_to_home_receipt", "publish_start", "received"),
        ("home_receipt_to_acquire", "received", "acquire_start"),
        ("drawable_acquire", "acquire_start", "acquire_end"),
        ("drawable_ready_to_commit", "acquire_end", "commit"),
        ("commit_to_display", "commit", "display"),
        ("display_to_callback", "display", "callback"),
    )
    results = []
    for (session, configuration), rows in sorted(configurations.items()):
        times = sorted({row["display"] for row in rows if row.get("display", 0) > 0})
        gaps = [(end - begin) * 1000 for begin, end in zip(times, times[1:])]
        durations = {"display_interval": gaps}
        for stage, begin, end in stages:
            durations[stage] = [
                (row[end] - row[begin]) * 1000 for row in rows
                if begin in row and end in row and 0 < row[begin] <= row[end]
                and (begin not in ("flush", "publish_start") or row.get("published"))
            ]
        results.append(dict(
            session=session, configuration=configuration,
            scope="entire captured logs, host monotonic seconds",
            publications=sum(row.get("published") is True for row in rows),
            failed_publications=sum(row.get("published") is False for row in rows),
            submissions=sum("commit" in row for row in rows),
            callbacks=sum("callback" in row for row in rows),
            displayed_frames=sum(row.get("display", 0) > 0 for row in rows),
            correlated_displayed_frames=sum(
                bool(row.get("published")) and "commit" in row and row.get("display", 0) > 0
                for row in rows
            ),
            stage_ms={name: dict(samples=len(values), p50=percentile(values, .5),
                                 p95=percentile(values, .95), p99=percentile(values, .99))
                      for name, values in durations.items()},
        ))
        if include_frames:
            results[-1]["frames"] = rows
    return results


def spans(text: str) -> list[dict]:
    rows = []
    for line in text.splitlines():
        if PROFILE_PREFIX not in line:
            continue
        payload = line.split(PROFILE_PREFIX, 1)[1]
        match = re.search(r'\{[^\n]*?\}', payload)
        if not match:
            continue
        try:
            row = json.loads(match.group())
        except json.JSONDecodeError:
            continue
        if row.get("schema") != 1 or row.get("semantics") != "inclusive_wall_time":
            raise ValueError("unsupported profile span schema")
        for key in ("epoch_ns", "interval_ns", "count", "total_ns", "max_ns", "bytes"):
            if not isinstance(row.get(key), int) or row[key] < 0:
                raise ValueError(f"invalid span {key}")
        rows.append(row)
    return rows


def analyze(text: str, start_ns: int, end_ns: int) -> dict:
    if end_ns <= start_ns:
        raise ValueError("measurement window must have positive duration")
    # Whole aggregate windows only: don't fabricate counts from partial windows.
    parsed = spans(text)
    malformed = sum(PROFILE_PREFIX in line for line in text.splitlines()) - len(parsed)
    included = [r for r in parsed if start_ns <= r["epoch_ns"] - r["interval_ns"] and r["epoch_ns"] <= end_ns]
    totals: dict[str, dict] = {}
    for row in included:
        m = totals.setdefault(row["metric"], dict(count=0, total_ns=0, max_ns=0, bytes=0))
        for key in ("count", "total_ns", "bytes"):
            m[key] += row[key]
        m["max_ns"] = max(m["max_ns"], row["max_ns"])
    callbacks = totals.get("present.flush_to_callback", {}).get("count", 0)
    presentations = sum(totals.get(name, {}).get('count', 0) for name in ('present.metal_encode', 'present.cpu_upload'))
    denominator = presentations or callbacks
    for name, value in totals.items():
        value["amortized_ms_per_present_callback"] = value["total_ns"] / 1e6 / denominator if denominator else None
        value['amortized_ms_per_presentation'] = value['amortized_ms_per_present_callback']
        value['denominator'] = 'submitted presentations' if presentations else 'present callbacks (no submitted counter)'
        value["mean_ms_per_call"] = value["total_ns"] / 1e6 / value["count"] if value["count"] else None
        value["semantics"] = "inclusive_wall_time; nested spans overlap"
        if name == 'renderer.deferred_fence_retirement':
            value['semantics'] = 'concurrent completion lifetime; not blocked CPU time or exclusive GPU time'
    # Drawable timestamps are Metal host monotonic seconds, not guest QPC or
    # UTC. Preserve this domain; don't filter them with an invented UTC offset.
    frames = []
    seen = set()
    for match in PRESENT.finditer(text):
        path, frame, drawable, latency, presented = match.group(1, 2, 3, 4, 5)
        key = (path, int(frame), int(drawable))
        if key in seen:
            continue
        seen.add(key)
        frames.append(dict(path=path, frame=int(frame), drawable=int(drawable),
                           callback_latency_us=int(latency), presented_time_seconds=float(presented),
                           **{stage: int(value) for stage, value in match.groupdict().items()
                              if value is not None}))
    times = [f["presented_time_seconds"] for f in frames if f["presented_time_seconds"] > 0]
    deltas = [(b-a)*1000 for a, b in zip(times, times[1:]) if b > a]
    ranking = []
    for name, metric in totals.items():
        cost = metric["amortized_ms_per_present_callback"]
        if cost is not None and name not in ("gpu.queue_service", "present.flush_to_callback", 'renderer.deferred_fence_retirement'):
            ranking.append(dict(metric=name, cost_ms_per_callback=cost, cost_ms_per_presentation=cost, semantics=metric["semantics"]))
    ranking.sort(key=lambda r: r["cost_ms_per_callback"], reverse=True)
    layers = {layer: {"exclusive_ms_per_frame": None, "reason": "no exclusive frame-correlated collector"} for layer in LAYERS}
    measurement = dict(window_epoch_ns=[start_ns, end_ns], included_span_rows=len(included), malformed_span_lines=malformed, present_callbacks=callbacks, submitted_presentations=presentations, denominator=next(iter(totals.values())).get('denominator') if totals else None,
                spans=totals, layers=layers, ranked_observations=ranking,
                presentation=dict(timestamp_domain="Metal presentedTime host monotonic seconds", scope="entire captured log, not UTC-clipped", frames=frames,
                                  frame_interval_p50_ms=percentile(deltas, .5), frame_interval_p95_ms=percentile(deltas, .95), frame_interval_p99_ms=percentile(deltas, .99),
                                  flush_to_callback_p95_ms=percentile([f["callback_latency_us"]/1000 for f in frames], .95)),
                notes=["Costs use submitted presentations when available; historical field names retain 'callback'.", "Submitted presentations are not exclusive per-game-frame costs; callbacks may be missing during tracing.", "Inclusive spans must not be summed; CPU, GPU and presentation can overlap.", "Profile logging/HUDs/captures perturb the workload; compare uninstrumented controls."])
    if home := home_presentation(text):
        measurement["embedded_presentation"] = home
    return measurement


def loaded_libraries(text: str) -> list[dict]:
    rows = []
    seen = set()
    for match in re.finditer(r"dyld\[(\d+)\]: <([^>]+)> (/.+)", text):
        pid, uuid, path = match.groups()
        if (pid, path) in seen:
            continue
        seen.add((pid, path))
        rows.append(dict(pid=int(pid), uuid=uuid, path=path))
    return rows


def flatten(value: dict, prefix: str = "") -> dict:
    result = {}
    for key, item in value.items():
        path = f"{prefix}.{key}" if prefix else key
        if isinstance(item, dict):
            result.update(flatten(item, path))
        else:
            result[path] = item
    return result


def sevenzip_results(text: str) -> list[dict]:
    results = []
    average = None
    for line in text.splitlines():
        if line.startswith('Avr:') and '|' in line:
            try:
                left, right = line[4:].split('|', 1)
                compress = [float(value.rstrip('%')) for value in left.split()]
                decompress = [float(value.rstrip('%')) for value in right.split()]
                if len(compress) == len(decompress) == 4:
                    average = dict(compression_kib_s=compress[0], compression_mips=compress[3],
                                   decompression_kib_s=decompress[0], decompression_mips=decompress[3])
            except ValueError:
                average = None
        total = re.fullmatch(r'Tot:\s+([\d.]+)%?\s+([\d.]+)\s+([\d.]+)\s*', line)
        if total:
            results.append(dict(kind='sevenzip', cpu_usage_percent=float(total[1]),
                                rating_per_cpu_mips=float(total[2]), rating_mips=float(total[3]),
                                **(average or {})))
            average = None
    return results


ALLOWED_AXES = {
    "host_driver", "transport", "translator",
    "components.host_driver", "components.transport", "components.translator",
    "components.presentation", "components.guest_loaded",
    "settings.desktop", "settings.desktop_renderer", "settings.desktop_release_fence",
    "settings.cpus", "settings.memory_mib", "diagnostic_env",
}


def compare(left: dict, right: dict, varying: list[str]) -> dict:
    if any(axis not in ALLOWED_AXES for axis in varying):
        raise ValueError("unknown experimental variable")
    a, b = flatten(left["comparison_identity"]), flatten(right["comparison_identity"])
    changed = {k: [a.get(k), b.get(k)] for k in a.keys() | b.keys() if a.get(k) != b.get(k)}
    unexpected = {k: v for k, v in changed.items() if not any(k == axis or k.startswith(axis + ".") for axis in varying)}
    errors = [f"undeclared difference: {k}" for k in sorted(unexpected)]
    warnings = []
    for label, run in (("A", left), ("B", right)):
        for source in run.get('process_summary_errors', {}):
            warnings.append(f'{label}: {source} CPU summary unavailable; CPU costs cannot be compared')
        if not run['comparison_identity'].get('machine', {}).get('power_source'):
            warnings.append(f'{label}: power source was not recorded; exploratory comparison only')
        machine = run['comparison_identity'].get('machine', {})
        if machine.get('power_mode') is None:
            warnings.append(f'{label}: power mode was not recorded; exploratory comparison only')
        if machine.get('power_mode') == 1 or machine.get('power_source') == 'Battery Power':
            warnings.append(f'{label}: battery/Low Power Mode timing cannot serve as a baseline')
        workload = run['comparison_identity'].get('workload', {})
        cpu_workload = isinstance(workload, dict) and workload.get('native') == 'cpu'
        if cpu_workload:
            results = run.get('benchmark_results', [])
            if not run.get('cpu_result_review', {}).get('correct_result'):
                errors.append(f'{label}: CPU result not reviewed')
            if len(results) != 1 or results[0].get('kind') != 'sevenzip' or run.get('native_workload_exit_status') != 0:
                errors.append(f'{label}: completed CPU benchmark not verified')
        elif not run.get("visual_review", {}).get("correct_frames"):
            errors.append(f"{label}: frames not reviewed as correct")
        if not run.get("clean_shutdown") or not run.get("disk_clean"):
            errors.append(f"{label}: clean shutdown/disk not verified")
        if not run.get("identity_verified"):
            errors.append(f"{label}: loaded libraries not verified")
        if run.get('failure'):
            errors.append(f'{label}: harness failure')
    deltas = {}
    left_metrics = left.get('measurements', {}).get('spans', {})
    right_metrics = right.get('measurements', {}).get('spans', {})
    if not errors:
        for name in sorted(left_metrics.keys() & right_metrics.keys()):
            x = left_metrics[name].get('amortized_ms_per_present_callback')
            y = right_metrics[name].get('amortized_ms_per_present_callback')
            if x is not None and y is not None:
                deltas[name] = dict(before_ms_per_callback=x, after_ms_per_callback=y, delta_ms_per_callback=y-x, percent_change=100*(y/x-1) if x else None)
    benchmark_deltas = {}
    a_results, b_results = left.get('benchmark_results', []), right.get('benchmark_results', [])
    if not errors and len(a_results) == len(b_results) == 1 and a_results[0].get('kind') == b_results[0].get('kind'):
        for key in ('rating_mips', 'compression_mips', 'decompression_mips', 'fps'):
            x, y = a_results[0].get(key), b_results[0].get(key)
            if isinstance(x, (float, int)) and isinstance(y, (float, int)):
                benchmark_deltas[key] = dict(before=x, after=y, delta=y-x,
                                             percent_change=100*(y/x-1) if x else None)
    return dict(comparable=not errors, declared_variables=varying, changed=changed, errors=errors, warnings=warnings, inclusive_cost_deltas=deltas, benchmark_deltas=benchmark_deltas,
                repetition_note="A single pair is exploratory; real-game ranking requires three cold/warm pairs and alternating order.")


def markdown(run: dict) -> str:
    m = run["measurements"]
    lines = ["# Pathway profile", "", f"Run: `{run['run_id']}`; backend: `{run['backend']}`.", "",
             f"Present callbacks inside complete profiling windows: {m['present_callbacks']}.",
             f"Submitted presentations: {m.get('submitted_presentations')}; cost denominator: {m.get('denominator')}.",
             "These costs overlap and are not exclusive per-game-frame costs.", "",
             "| Observation | ms / presentation | Calls |", "|---|---:|---:|"]
    if run.get('failure'):
        lines[4:4] = [f"**Run failed:** {run['failure']}. Observations below are diagnostic activity, not a qualified performance result.", ""]
    if run.get('renderer_crashes'):
        lines[4:4] = [f"Renderer worker crashes: {json.dumps(run['renderer_crashes'])}; recorded separately from game exit {run.get('game_exit_status')}.", '']
    for row in m["ranked_observations"]:
        lines.append(f"| {row['metric']} | {row['cost_ms_per_callback']:.4f} | {m['spans'][row['metric']]['count']} |")
    lines += ["", "Unmeasured exclusive layer costs remain null in JSON. Guest CPU/FEX, worker IPC versus decode, and GPU encoder labels require their own collectors.", "",
              f"Visual review: {json.dumps(run.get('visual_review', {}))}.",
              f"Clean shutdown: {run.get('clean_shutdown')}; disk clean: {run.get('disk_clean')}; loader proof verified: {run.get('identity_verified')}.", ""]
    lines += [f"- {note}" for note in m["notes"]]
    for benchmark in run.get('benchmark_results', []):
        if benchmark.get('kind') == 'sevenzip':
            lines += ['', f"7-Zip total rating: {benchmark['rating_mips']:.0f} MIPS; CPU usage: {benchmark['cpu_usage_percent']:.0f}%."]
        elif all(key in benchmark for key in ('fps', 'score', 'min_fps', 'max_fps')):
            lines += ['', f"Completed benchmark: {benchmark['fps']:.1f} FPS; score {benchmark['score']:.0f}; min/max {benchmark['min_fps']:.1f}/{benchmark['max_fps']:.1f} FPS."]
    for label, key in [('Host', 'host_process_summary'), ('Guest', 'guest_process_summary'),
                       ('Metal compiler (system-wide)', 'metal_compiler_process_summary')]:
        if key == 'metal_compiler_process_summary' and key not in run:
            continue
        error = run.get('process_summary_errors', {}).get(label.lower())
        if error:
            lines += ['', f'{label} CPU summary unavailable: {error}. Raw samples are retained.']
            continue
        lines += ['', f'## {label} CPU samples', '', '| Process | Mean % of one CPU | Peak RSS MiB |', '|---|---:|---:|']
        for row in run.get(key, [])[:10]:
            if row['mean_cpu_percent'] is not None:
                name = str(row['name']).split('/')[-1].replace('|', '\\|')
                lines.append(f"| {row['pid']} {name} | {row['mean_cpu_percent']:.1f} | {row['peak_rss_bytes']/1048576:.1f} |")
    if activity := run.get('metal_compiler_activity'):
        lines += ['', f"Peak observed busy Metal compiler processes: {activity['peak_observed_busy_processes']}; samples without a CPU baseline: {activity['samples_without_cpu_baseline']}.",
                  activity['scope'] + '. ' + activity['note']]
    return "\n".join(lines) + "\n"
