#!/usr/bin/env python3
"""Opt-in guest /proc and software perf collector for disposable profiles.

Times include Wine/FEX/native libraries in each process. They do not assign
JIT/driver cost without perf symbols. Never reads environment or game data.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import struct
import time


def fex_stats(data):
    """FEX SHMStats v2 (pinned upstream header); concurrent best-effort snapshot."""
    if len(data) < 64 or data[0] != 2:
        raise ValueError('unsupported FEX statistics header')
    stride = struct.unpack_from('<H',data,2)[0]
    head,size = struct.unpack_from('<II',data,52)
    if stride < 80 or size > len(data):
        raise ValueError('invalid FEX statistics size')
    fields = ['jit_ticks','signal_ticks','sigbus_count','smc_count','float_fallback_count','cache_miss_count','cache_read_lock_ticks','cache_write_lock_ticks','jit_count','disk_cache_hit_count','disk_cache_miss_count','disk_cache_lookup_ticks']
    threads = []
    seen = set()
    while head:
        if head in seen or head < 64 or head+stride > size or len(seen) >= 4096:
            raise ValueError('invalid FEX statistics linked list')
        seen.add(head)
        following,tid = struct.unpack_from('<II',data,head)
        count = min(len(fields), (stride-8)//8)
        values = struct.unpack_from(f'<{count}Q',data,head+8)
        if tid:
            threads.append(dict(tid=tid,**dict(zip(fields,values))))
        head = following
    return dict(version=2,app_type=data[1],fex_version=data[4:52].split(b'\0')[0].decode(errors='replace'),threads=threads,
                semantics='concurrent cumulative snapshot; ARM64 ticks are CNTVCT, JIT ticks measure compilation, not all translated execution')


def resource_counts(directory, maps_text):
    """Read descriptor counts and summarize the already sampled maps."""
    result = dict(open_fds=None, map_count=None, renderd_mappings=None)
    try:
        result["open_fds"] = sum(p.name.isdecimal() for p in (directory / "fd").iterdir())
    except OSError as error:
        result["open_fds_error"] = type(error).__name__
    if maps_text is not None:
        lines = maps_text.splitlines()
        result["map_count"] = len(lines)
        count = 0
        for line in lines:
            fields = line.split(None, 5)
            path = fields[5].split()[0] if len(fields) == 6 else ""
            prefix = "/dev/dri/renderD"
            count += path.startswith(prefix) and path[len(prefix):].isdecimal()
        result["renderd_mappings"] = count
    return result


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--target", default="")
    args = p.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    active = True
    def stop(_signum, _frame):
        nonlocal active
        active = False
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    previous = {}
    perf_jobs = {}
    maps_at = {}
    hz = os.sysconf("SC_CLK_TCK")
    page = os.sysconf("SC_PAGE_SIZE")
    availability = dict(perf_path=shutil.which("perf"), clock="guest realtime + monotonic", ticks_per_second=hz,
                        note="process CPU includes FEX/Wine/driver execution; software events only; no virtual PMU assumption")
    (args.output / "availability.json").write_text(json.dumps(availability, indent=2)+"\n")
    with (args.output / "processes.jsonl").open("w", buffering=1) as output:
        stats_output = (args.output / 'fex-stats.jsonl').open('w',buffering=1)
        focus_output = (args.output / 'x11-focus.jsonl').open('w', buffering=1)
        while active:
            now = time.monotonic_ns()
            epoch = time.time_ns()
            if shutil.which('xprop'):
                try:
                    focus = subprocess.run(
                        ['xprop', '-display', ':99', '-root', '_NET_ACTIVE_WINDOW'],
                        capture_output=True, text=True, timeout=1,
                    )
                    focus_output.write(json.dumps(dict(
                        epoch_ns=epoch, active_window=focus.stdout.strip(),
                        exit_status=focus.returncode,
                    )) + '\n')
                except subprocess.TimeoutExpired:
                    focus_output.write(json.dumps(dict(epoch_ns=epoch, unavailable='xprop timeout')) + '\n')
            for directory in Path("/proc").iterdir():
                if not directory.name.isdecimal():
                    continue
                try:
                    text = (directory / "stat").read_text()
                    comm = text[text.index("(")+1:text.rindex(")")]
                    fields = text[text.rindex(")")+2:].split()
                    ticks = int(fields[11])+int(fields[12])
                    pid = int(directory.name)
                    old = previous.get(pid)
                    # starttime detects PID reuse; don't subtract another process.
                    born = fields[19]
                    delta_ns = now-old[0] if old and old[2] == born else None
                    delta_ticks = ticks-old[1] if delta_ns else None
                    row = dict(pid=pid, ppid=int(fields[1]), name=comm, epoch_ns=epoch, monotonic_ns=now,
                               cpu_ticks=ticks, cpu_percent_interval=100*delta_ticks/hz/(delta_ns/1e9) if delta_ns and delta_ticks >= 0 else None,
                               rss_bytes=int(fields[21])*page, threads=int(fields[17]), start_ticks=int(born))
                    previous[pid] = (now,ticks,born)
                    target_matches = args.target and args.target.lower()[:12] in comm.lower()
                    last_maps = maps_at.get(pid)
                    if target_matches and (last_maps is None or last_maps[1] != born or
                                           now-last_maps[0] >= 10_000_000_000):
                        maps_text = None
                        try:
                            maps_text = (directory / "maps").read_text()
                        except OSError as error:
                            row["maps_error"] = type(error).__name__
                        if maps_text is not None:
                            (args.output / f"maps-{pid}.txt").write_text(maps_text)
                        row.update(resource_counts(directory, maps_text))
                        maps_at[pid] = (now, born)
                    output.write(json.dumps(row)+"\n")
                    if target_matches:
                        stats_path = Path('/dev/shm') / f'fex-{pid}-stats'
                        if stats_path.exists():
                            try:
                                with stats_path.open('rb') as stream:
                                    data = stream.read(4*1024*1024)
                                stats_output.write(json.dumps(dict(pid=pid,epoch_ns=epoch,**fex_stats(data)))+'\n')
                            except (OSError,ValueError) as error:
                                stats_output.write(json.dumps(dict(pid=pid,epoch_ns=epoch,unavailable=str(error)))+'\n')
                    if target_matches and pid not in perf_jobs:
                        if availability["perf_path"]:
                            log = (args.output / f"perf-{pid}.stderr").open("w")
                            perf_jobs[pid] = (subprocess.Popen(["perf","stat","-I","1000","-x",",","-e","task-clock,context-switches,cpu-migrations,page-faults","-p",str(pid),"-o",str(args.output/f"perf-{pid}.csv")],stdout=log,stderr=log),log)
                        else:
                            perf_jobs[pid] = (None,None)
                except (OSError, ValueError, IndexError):
                    continue
            for _ in range(10):
                if not active:
                    break
                time.sleep(.1)
        stats_output.close()
        focus_output.close()
    for proc, log in perf_jobs.values():
        if proc and proc.poll() is None:
            proc.send_signal(signal.SIGINT)
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.terminate()
                proc.wait(timeout=5)
        if log:
            log.close()


if __name__ == "__main__":
    main()
