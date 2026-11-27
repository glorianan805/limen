#!/usr/bin/env python3
"""Mark and analyze one disposable Warframe log interval; never boot or send input.

Use begin immediately after the reviewed start capture and finish before the end
capture. A measured interval still needs scene, identity and visual review before
it qualifies for a performance comparison. Assisted-by: LLM.
"""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import time

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
from pathway_measurement import PRESENT, analyze, percentile, process_summary, store_frame_trace
from msc_warframe_session import compiler_evidence

LOGS = ("stdout.log", "stderr.log", "processes.jsonl")


def stamp() -> dict:
    epoch = time.time_ns()
    return dict(epoch_ns=epoch, monotonic_ns=time.monotonic_ns(),
                utc=datetime.datetime.fromtimestamp(epoch / 1e9, datetime.timezone.utc).isoformat())


def snapshot(path: Path) -> dict:
    value = path.stat()
    return dict(device=value.st_dev, inode=value.st_ino, offset=value.st_size)


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def complete_segment(path: Path, before: dict, after: dict) -> tuple[bytes, dict]:
    """Retain only complete lines written between the two recorded byte offsets."""
    current = snapshot(path)
    if any(before[key] != after[key] or after[key] != current[key]
           for key in ("device", "inode")):
        raise ValueError("log file identity changed during measurement")
    start, end = before["offset"], after["offset"]
    if not 0 <= start <= end <= current["offset"]:
        raise ValueError("log was truncated during measurement")
    with path.open("rb") as stream:
        opened = os.fstat(stream.fileno())
        if (opened.st_dev, opened.st_ino) != (before["device"], before["inode"]):
            raise ValueError("log file identity changed while opening measurement")
        if opened.st_size < end:
            raise ValueError("log was truncated while opening measurement")
        stream.seek(max(0, start - 1))
        previous = stream.read(1) if start else b"\n"
        stream.seek(start)
        raw = stream.read(end - start)
        if len(raw) != end - start:
            raise ValueError("log was truncated while reading measurement")
    left = 0 if previous == b"\n" else (raw.find(b"\n") + 1 or len(raw))
    right = raw.rfind(b"\n") + 1
    if right < left:
        right = left
    segment = raw[left:right]
    return segment, dict(start_offset=start, end_offset=end, bytes_captured=len(raw),
                         leading_partial_bytes=left, trailing_partial_bytes=len(raw)-right,
                         complete_bytes=len(segment), sha256=digest(segment))


def interval_stats(values: list[float]) -> dict:
    return dict(interval_count=len(values),
                frame_interval_p50_ms=percentile(values, .50),
                frame_interval_p95_ms=percentile(values, .95),
                frame_interval_p99_ms=percentile(values, .99),
                longest_interval_ms=max(values) if values else None,
                intervals_over_50_ms=sum(value > 50 for value in values),
                fraction_over_50_ms=(sum(value > 50 for value in values) / len(values)
                                     if values else None))


def presentations(texts: dict[str, str]) -> dict:
    frames, seen, streams = [], set(), defaultdict(list)
    duplicate_count = 0
    for source, text in texts.items():
        for match in PRESENT.finditer(text):
            path, frame, drawable, latency, presented = match.groups()
            key = (source, path, int(frame), int(drawable), presented)
            if key in seen:
                duplicate_count += 1
                continue
            seen.add(key)
            row = dict(log_source=source, path=path, frame=int(frame), drawable=int(drawable),
                       callback_latency_us=int(latency), presented_time_seconds=float(presented))
            frames.append(row)
            streams[(source, path)].append(row)
    all_intervals, summaries = [], []
    for (source, path), rows in streams.items():
        intervals, observed_gaps, gaps, resets, bad_time, skipped_ids = [], [], 0, 0, 0, 0
        for first, second in zip(rows, rows[1:]):
            a, b = first["presented_time_seconds"], second["presented_time_seconds"]
            if a > 0 and b > a:
                observed_gaps.append(round((b - a) * 1e9) / 1e6)
            advance = second["frame"] - first["frame"]
            if advance != 1:
                gaps += advance > 1
                resets += advance <= 0
                skipped_ids += max(0, advance - 1)
                continue
            if a <= 0 or b <= a:
                bad_time += 1
                continue
            intervals.append(round((b - a) * 1e9) / 1e6)
        all_intervals.extend(intervals)
        summaries.append(dict(log_source=source, path=path, events=len(rows),
                              frame_id_gaps=gaps, skipped_frame_ids=skipped_ids,
                              resets_or_repeated_frame_ids=resets, nonpositive_or_reversed_pairs=bad_time,
                              trace_continuity_complete=len(rows) > 1 and not (gaps or resets or bad_time),
                              longest_gap_between_observed_presentations_ms=max(observed_gaps) if observed_gaps else None,
                              **interval_stats(intervals)))
    return dict(timestamp_domain="Metal presentedTime host monotonic seconds",
                scope="complete log lines captured between byte marks; callbacks may be logged after presentation",
                semantics="displayed intervals, not application frame times; only consecutive frame IDs in one log/path stream",
                duplicate_events=duplicate_count, streams=summaries, frames=frames,
                **interval_stats(all_intervals))


def begin(config_path: Path, output: Path, cache_state: str) -> dict:
    config = json.loads(config_path.read_text())
    task = Path(config["task_root"]).resolve(strict=True)
    session = Path(config["session_root"]).resolve(strict=True)
    output = output.resolve()
    if not task.is_relative_to((ROOT / "build/results").resolve(strict=True)):
        raise ValueError("expected a checkout-owned disposable task")
    if not session.is_relative_to(task) or not output.is_relative_to(task):
        raise ValueError("measurement must stay inside its disposable task")
    if config.get("candidate_status") != "released-for-boot":
        raise ValueError("candidate is not released for a game measurement")
    live = json.loads((session / "session.json").read_text())
    if not live.get("booted"):
        raise ValueError("an actually booted session is required")
    if any(live.get(key) != config.get(key) for key in ("mode", "driver_sha256")):
        raise ValueError("configuration disagrees with the actually booted session")
    if (session / "result.json").exists():
        raise ValueError("session has ended")
    output.mkdir(parents=True, exist_ok=False)
    mark = dict(schema_version=1, session=str(session), config=str(config_path.resolve()),
                config_sha256=digest(config_path.read_bytes()), start=stamp(),
                files={name: snapshot(session / name) for name in LOGS},
                comparison_identity=dict(vmm_pid=live["pid"], session_root=str(session),
                                         mode=config["mode"], strict_msc=config.get("strict_msc", False),
                                         driver_sha256=config["driver_sha256"], cache_state=cache_state),
                gameplay_verified=False, performance_qualified=False)
    (output / "begin.json").write_text(json.dumps(mark, indent=2) + "\n")
    return mark


def finish(output: Path) -> dict:
    mark = json.loads((output / "begin.json").read_text())
    if (output / "result.json").exists():
        raise ValueError("measurement has already finished")
    session = Path(mark["session"])
    end = stamp()
    offsets = {name: snapshot(session / name) for name in LOGS}
    if digest(Path(mark["config"]).read_bytes()) != mark["config_sha256"]:
        raise ValueError("boot configuration changed during measurement")
    texts, segments = {}, {}
    for name in LOGS:
        raw, segments[name] = complete_segment(session / name, mark["files"][name], offsets[name])
        (output / name).write_bytes(raw)
        texts[name] = raw.decode(errors="replace")
    start_ns, end_ns = mark["start"]["epoch_ns"], end["epoch_ns"]
    host = {name: texts[name] for name in ("stdout.log", "stderr.log")}
    text = "\n".join(host.values())
    measured = analyze(text, start_ns, end_ns)
    measured["presentation"] = presentations(host)
    measured["presentation"]["stream_origin"] = dict(
        vmm_pid=mark["comparison_identity"]["vmm_pid"], expected_log_source="stderr.log",
        observed_sources=sorted({row["log_source"] for row in measured["presentation"]["streams"]}),
        verified=False, review="Confirm the one owned VMM window is the sole presentation producer.")
    measured["application_frame_times"] = dict(
        available=False, source=None,
        reason="No actual game/DXVK frame-time export has yet been established.",
        compositor_limit="The guest desktop compositor can present repeated game content while the game stalls.")
    rows = [json.loads(line) for line in texts["processes.jsonl"].splitlines() if line.strip()]
    measured["host_processes"] = [
        {**summary, "scope": scope}
        for scope in sorted({row.get("scope", "unspecified") for row in rows})
        for summary in process_summary("\n".join(json.dumps(row) for row in rows
            if row.get("scope", "unspecified") == scope), start_ns, end_ns)]
    pipeline_rows = [json.loads(match[1]) for match in re.finditer(
        r"LIMEN_PIPELINE_TIMING:(\{[^\r\n]+\})", text)]
    measured["pipeline_operations"] = dict(
        records=len(pipeline_rows), scope="operations completed within the captured log segment",
        durations={field: dict(count=len(values), total_ms=sum(values)/1e6,
                              p95_ms=percentile(values, .95)/1e6 if values else None,
                              maximum_ms=max(values)/1e6 if values else None)
                   for field in ("driver_ns", "cache_read_wait_ns", "cache_write_wait_ns",
                                 "checkpoint_ns", "dispatch_ns")
                   for values in [[row[field] for row in pipeline_rows if field in row]]})
    compiler = compiler_evidence(text)
    compiler.update(scope="complete lines in the byte-bounded measurement segment",
                    source_compile_requests=text.count("LIMEN_METAL_SOURCE_REQUEST:phase=begin:"),
                    metal_binary_compiles=sum(int(value) for value in re.findall(
                        r"LIMEN_METAL_CACHE:kind=binary-function:[^\r\n]*?binary-compile-required=(\d)", text)),
                    metal_pso_events=dict(Counter(":".join(event) for event in re.findall(
                        r"LIMEN_METAL_CACHE:kind=(render|compute):archive-hit=(\d):pipeline-compile-required=(\d)", text))),
                    msc_cache_events=dict(Counter(":".join(event) for event in re.findall(
                        r"LIMEN_KK_MSC_CACHE kind=(\S+) result=(\S+)", text))))
    result = dict(schema_version=1, comparison_identity=mark["comparison_identity"],
                  start=mark["start"], end=end,
                  duration_monotonic_seconds=(end["monotonic_ns"]-mark["start"]["monotonic_ns"])/1e9,
                  segments=segments, measurements=measured, compiler=compiler,
                  gameplay_verified=False, performance_qualified=False,
                  pending_review=["game/DXVK identity", "matched scene and route", "start/end captures",
                                  "cache policy", "clean session exit and disk verification"],
                  notes=["System Metal compiler CPU is not attributable wholly to this game.",
                         "Missing frame IDs are excluded from adjacent displayed-frame statistics.",
                         "This collector performs no input, screenshot, VM or account operation."])
    store_frame_trace(result, output)
    (output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="operation", required=True)
    start = commands.add_parser("begin")
    start.add_argument("--config", required=True, type=Path)
    start.add_argument("--output", required=True, type=Path)
    start.add_argument("--cache-state", required=True, choices=("cold", "warm", "diagnostic"))
    stop = commands.add_parser("finish")
    stop.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    value = (begin(args.config, args.output, args.cache_state) if args.operation == "begin"
             else finish(args.output))
    print(json.dumps(dict(operation=args.operation, output=str(args.output),
                          performance_qualified=value["performance_qualified"])))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
