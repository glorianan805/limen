#!/usr/bin/env python3
"""Read bounded, default-off Venus descriptor-decode aggregate timeline rows.

Event 26 contains 1024 complete commands per row: frame=command count,
object=ring ID, a=first command's host timestamp, b=lookups, c=decode/driver
nanoseconds, d=batch mode. The end timestamp includes intervening commands
and scheduling. Decode scopes include lock waits and the Vulkan driver call;
they are elapsed durations, not thread CPU time. Scopes across rings can
overlap. A final partial block of at most 1023 commands is omitted per ring.
"""
import argparse
from collections import defaultdict
import json
from pathlib import Path

from frame_timeline import read_ring


def summarize(paths, seconds=5):
    groups = defaultdict(list)
    diagnostics = []
    for path in paths:
        events, header = read_ring(path)
        if header['stream'] != 'host-decode':
            continue
        diagnostics.append(header)
        for event in events:
            if event['event'] == 26 and event['frame'] == 1024:
                groups[event['pid'], event['object'], event['d']].append(event)
    rows = []
    for (pid, ring, mode), events in groups.items():
        end = max(e['ns'] for e in events)
        selected = [e for e in events if e['a'] >= end-seconds*1e9]
        if not selected:
            continue
        elapsed = (end-min(e['a'] for e in selected))/1e9
        commands = sum(e['frame'] for e in selected)
        lookups = sum(e['b'] for e in selected)
        decode_ms = sum(e['c'] for e in selected)/1e6
        rows.append(dict(pid=pid, ring=ring, batch=bool(mode), seconds=elapsed,
                         commands=commands, lookups=lookups, decode_ms=decode_ms,
                         commands_per_second=commands/elapsed,
                         decoder_ms_per_second=decode_ms/elapsed,
                         locks=commands if mode else lookups))
    return dict(rings=rows, diagnostics=diagnostics)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--last-seconds', type=float, default=5)
    args = parser.parse_args()
    print(json.dumps(summarize(args.directory.glob('*.bin'), args.last_seconds), indent=2))


if __name__ == '__main__':
    main()
