#!/usr/bin/env python3
"""Recover candidate AIR from read-only Mesa records for an existing wait audit.

Historical cache-key lines lack thread IDs. Candidates must match the future's
log interval, child stage and exact response size (12-byte success framing).
This is an inference, not a directly recorded future-to-key identity. Ambiguous
matches remain unresolved. Neither source shaders nor selected lowerings are
recoverable from these AIR records alone.
"""
import argparse
from collections import Counter
import gzip
import hashlib
import json
from pathlib import Path
import re
import struct
import subprocess
import zlib


def decode(data, key):
    for offset in range(8, min(len(data), 512)):
        if data[offset] != 0x78:
            continue
        try:
            raw = zlib.decompress(data[offset:])
        except zlib.error:
            continue
        if len(raw) < 272 or raw[:4] != b'MSC1' or raw[48:80].hex() != key:
            continue
        if hashlib.sha256(raw[:80] + raw[112:]).digest() != raw[80:112]:
            continue
        kind, stage, size, payload = struct.unpack_from('<4I', raw, 8)
        resources = struct.unpack_from('<I', raw, 32)[0]
        if size != len(raw) or len(raw) != 272 + 16 * resources + payload:
            continue
        # Mesa util_hash_crc32 keeps the final complement unapplied.
        if zlib.crc32(data[offset:]) ^ 0xffffffff != struct.unpack_from('<I', data, offset - 8)[0]:
            continue
        return dict(key=key, kind=kind, stage=stage, size=size,
                    payload=payload, resources=resources, data=raw)
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cache', type=Path, required=True)
    parser.add_argument('--waits', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('logs', nargs='+', type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    lines = []
    for path in args.logs:
        with (gzip.open if path.suffix == '.gz' else open)(path, 'rt') as stream:
            lines.extend(stream)
    audit = json.loads(args.waits.read_text())
    records, out = {}, []
    for wait in audit['worst']:
        identity = f'"worker":{audit["worker"]},"id":{wait["future"]},'
        start = next(i for i, line in enumerate(lines) if identity in line and '"phase":"begin"' in line)
        end = next(i for i, line in enumerate(lines) if identity in line and '"phase":"end"' in line)
        keys = set(re.findall(r'LIMEN_KK_MSC_CACHE kind=air result=\w+ key=([a-f0-9]{64})', ''.join(lines[start:end])))
        for key in keys - records.keys():
            path = args.cache / key[:2] / key[2:]
            records[key] = decode(path.read_bytes(), key) if path.exists() else None
        stages = []
        for parent in wait['parents']:
            candidates = [records[key] for key in sorted(keys) if records[key] and
                          records[key]['kind'] == 2 and records[key]['stage'] == int(parent['stage']) and
                          records[key]['size'] + 12 == int(parent['response_bytes'])]
            row = dict(stage=int(parent['stage']), candidate_keys=[c['key'] for c in candidates])
            observations = []
            for c in candidates:
                suffix = '-' + c['key'][:12] if len(candidates) > 1 else ''
                base = args.output / f"{wait['future']}-stage{parent['stage']}{suffix}"
                binary = c['data'][272 + 16 * c['resources']:]
                base.with_suffix('.metallib').write_bytes(binary)
                dis = subprocess.run(['xcrun', 'metal-objdump', '-d', str(base.with_suffix('.metallib'))],
                                     capture_output=True, text=True, check=True, timeout=30)
                base.with_suffix('.ll').write_text(dis.stdout)
                observations.append(dict(key=c['key'], instructions=len(re.findall(r'^\s+(?:%[\w.]+ = |call |store |br |ret |switch )', dis.stdout, re.M)),
                           samples=len(re.findall(r'call [^@\n]*@air\.sample', dis.stdout)),
                           calls=dict(Counter(re.findall(r'call [^@\n]*@(air\.[a-z_]+)', dis.stdout))),
                           air_sha256=hashlib.sha256(binary).hexdigest()))
            row['candidates'] = observations
            if observations and len({x['air_sha256'] for x in observations}) == 1:
                row.update({k: v for k, v in observations[0].items() if k != 'key'})
            stages.append(row)
        out.append(dict(future=wait['future'], stages=stages))
        print(wait['future'], [(s['stage'], s.get('instructions'), s.get('samples'), len(s['candidate_keys'])) for s in stages])
    (args.output / 'recovered-shaders.json').write_text(json.dumps(dict(
        attribution='unique candidate by log interval, stage and response size; no direct future/key record',
        counts='AIR instruction and air.sample call-site counts; not native GPU instructions or dynamic texture accesses',
        pipelines=out), indent=2) + '\n')


if __name__ == '__main__':
    main()
