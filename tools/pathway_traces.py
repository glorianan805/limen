"""PID-filtered Instruments exports. Whole-system metadata stays in .cache."""
from __future__ import annotations
import collections
from pathlib import Path
import re
import subprocess
import xml.etree.ElementTree as ET


def rows(path: Path):
    root = ET.parse(path).getroot()
    ids = {e.get("id"): e for e in root.iter() if e.get("id")}
    def value(e):
        return ids[e.get("ref")] if e is not None and e.get("ref") else e
    def fmt(e):
        e = value(e)
        return e.get("fmt", "") if e is not None else ""
    def number(e):
        e = value(e)
        return int(e.text) if e is not None and e.text is not None else 0
    return root.findall(".//row"), value, fmt, number


def matches_pid(formatted: str, pid: int) -> bool:
    return bool(re.search(r"(?<!\d)" + str(pid) + r"(?!\d)", formatted))


def union(intervals: list[tuple[int, int]]) -> int:
    end = 0
    total = 0
    for begin, stop in sorted(intervals):
        total += max(0, stop-max(begin, end))
        end = max(end, stop)
    return total


def cpu(path: Path, pid: int) -> dict:
    data, value, fmt, number = rows(path)
    total = 0
    unstacked = 0
    self_time = collections.Counter()
    inclusive = collections.Counter()
    self_binary = collections.Counter()
    inclusive_binary = collections.Counter()
    sample_times = []
    for row in data:
        if not matches_pid(fmt(row.find("process")), pid):
            continue
        weight = number(row.find("weight"))
        sample_times.append((number(row.find('sample-time')),weight))
        total += weight
        bt = value(row.find("tagged-backtrace"))
        frames = [value(f).get("name", "?") for f in bt.findall("frame")] if bt is not None else []
        if not frames:
            unstacked += weight
            continue
        self_time[frames[0]] += weight
        binaries = []
        for frame in bt.findall('frame'):
            binary = value(value(frame).find('binary'))
            binaries.append(binary.get('path',binary.get('name','?')) if binary is not None else '?')
        self_binary[binaries[0]] += weight
        for binary in set(binaries):
            inclusive_binary[binary] += weight
        for name in set(frames):
            inclusive[name] += weight
    return dict(pid=pid, sampled_running_ms=total/1e6, unstacked_ms=unstacked/1e6,
                top_self_ms={k:v/1e6 for k,v in self_time.most_common(30)},
                top_inclusive_ms={k:v/1e6 for k,v in inclusive.most_common(60)},
                self_binary_ms={k:v/1e6 for k,v in self_binary.most_common()},
                inclusive_binary_ms={k:v/1e6 for k,v in inclusive_binary.most_common()},
                trace_local_sample_range_ns=[min(t for t,_ in sample_times),max(t+w for t,w in sample_times)] if sample_times else None,
                semantics="sampled running CPU summed across target threads; inclusive stacks overlap; not blocked wall time")


def gpu(path: Path, pid: int) -> dict:
    data, value, fmt, number = rows(path)
    intervals = collections.defaultdict(list)
    labeled_frames = collections.Counter()
    unlabeled = 0
    labels = collections.Counter()
    for row in data:
        if not matches_pid(fmt(row.find("process")), pid):
            continue
        start = number(row.find("start-time"))
        duration = number(row.find("duration"))
        intervals[fmt(row.find("gpu-channel-name"))].append((start, start+duration))
        frame = fmt(row.find('gpu-frame-number'))
        if frame:
            labeled_frames[frame] += 1
        else:
            unlabeled += 1
        label = fmt(row.find('formatted-label'))
        kind = next((kind for kind in ('Render Command','Compute Command','Blit Command','GPU Execution') if kind in label),'unclassified')
        labels[kind] += 1
    return dict(pid=pid, channel_union_ms={k:union(v)/1e6 for k,v in intervals.items()},
                channel_accumulated_ms={k:sum(b-a for a,b in v)/1e6 for k,v in intervals.items()},
                channel_interval_counts={k:len(v) for k,v in intervals.items()},
                observed_gpu_frame_labels=dict(labeled_frames), unframed_intervals=unlabeled,
                label_kind_counts=dict(labels),
                semantics="GPU channel occupancy in trace-local clock; channels can overlap; compute is not necessarily tessellation")


def export(trace: Path, schema: str, destination: Path) -> int:
    with destination.with_suffix(".export.log").open("w") as f:
        return subprocess.run(["xcrun", "xctrace", "export", "--input", str(trace), "--xpath", f'/trace-toc/run[@number="1"]/data/table[@schema="{schema}"]', "--output", str(destination)], stdout=f, stderr=subprocess.STDOUT, timeout=90).returncode


def submissions(path: Path, pid: int) -> dict:
    data, value, fmt, number = rows(path)
    fields = [c.findtext('mnemonic') for c in ET.parse(path).getroot().findall('.//schema/col')]
    counts = collections.Counter()
    duration = 0
    encoder_time = 0
    known_encoder_times = 0
    for row in data:
        named = dict(zip(fields,list(row)))
        if not matches_pid(fmt(named.get('process')),pid):
            continue
        counts[number(named.get('num-encoders'))] += 1
        duration += number(named.get('duration'))
        measured = value(named.get('encoder-time'))
        if measured is not None and measured.text is not None:
            encoder_time += number(measured)
            known_encoder_times += 1
    return dict(command_buffer_submissions=sum(counts.values()),reported_encoder_count=sum(k*v for k,v in counts.items()),
                encoders_per_submission_histogram=dict(counts),submission_intervals_ms=duration/1e6,reported_encoder_time_ms=encoder_time/1e6 if known_encoder_times else None,encoder_time_coverage_count=known_encoder_times,
                semantics='target-only Instruments records; capture coverage and encoder labels vary with Metal version; not counts per game frame')


def summarize(event: dict, scratch: Path) -> dict:
    trace = Path(event["raw"])
    schema = "time-profile" if event["template"] == "Time Profiler" else "metal-gpu-intervals"
    output = scratch / (trace.stem + "-" + schema + ".xml")
    if event["exit_status"]:
        return {"pid":event["pid"], "unavailable":"recording failed", "exit_status":event["exit_status"]}
    code = export(trace, schema, output)
    if code:
        return {"pid":event["pid"], "unavailable":"export failed", "exit_status":code}
    result = cpu(output, event["pid"]) if schema == "time-profile" else gpu(output, event["pid"])
    if schema == 'metal-gpu-intervals':
        secondary = scratch / (trace.stem+'-submissions.xml')
        status = export(trace,'metal-application-command-buffer-submissions',secondary)
        result['command_buffers'] = submissions(secondary,event['pid']) if status == 0 else dict(unavailable='submission table export failed',exit_status=status)
    result["record_epoch_bounds_ns"] = [event["start_epoch_ns"], event["end_epoch_ns"]]
    result["clock_note"] = "bounds bracket the recording command including setup/teardown; trace-local sample times are not exact UTC"
    return result
