#!/usr/bin/env python3
"""Damage owned real FEX caches, require correct output and reusable rebuilding.

Run on AArch64 Linux. No elapsed-time or performance measurements. Mutations
with refreshed tags exercise structural validation independently of integrity.
"""
import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess


def records(data):
    offset = 16
    while offset < len(data):
        size = struct.unpack_from('<I', data, offset + 40)[0]
        yield offset, offset + 56, size
        offset += 56 + size
    assert offset == len(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--fex', required=True)
    parser.add_argument('--root', required=True, type=Path)
    parser.add_argument('--only', help='single fail-first case')
    args = parser.parse_args()
    root = args.root.resolve()
    root.mkdir(parents=True, exist_ok=False)
    fixture = root / 'fixture'
    assembly = root / 'fixture.S'
    assembly.write_text('.global _start\n.text\n_start:\nxor %r12,%r12\n' +
                        ''.join(f'b{i}:\nadd $1,%r12\njmp b{i+1}\n' for i in range(300)) +
                        'b300:\ncmp $300,%r12\njne bad\nmov $1,%rax\nmov $1,%rdi\n'
                        'lea message(%rip),%rsi\nmov $13,%rdx\nsyscall\nxor %rdi,%rdi\njmp exit\n'
                        'bad:\nmov $91,%rdi\nexit:\nmov $231,%rax\nsyscall\n'
                        '.section .rodata\nmessage: .ascii "FEX_CACHE_OK\\n"\n')
    subprocess.run(['clang-19', '--target=x86_64-linux-gnu', '-nostdlib', '-static',
                    '-fuse-ld=lld', '-Wl,--build-id=0x' + '55' * 20,
                    str(assembly), '-o', str(fixture)], check=True)
    env = os.environ | {'FEX_ROOTFS': '/', 'FEX_DISKCACHE': '1', 'FEX_MULTIBLOCK': '0',
                        'HOME': str(root / 'home')}
    (root / 'home').mkdir()

    def run(cache, label):
        with (root / (label + '.stdout')).open('w') as out, (root / (label + '.stderr')).open('w') as err:
            result = subprocess.run([args.fex, str(fixture)], env=env | {'XDG_CACHE_HOME': str(cache)},
                                    stdout=out, stderr=err, timeout=120)
        assert result.returncode == 0, (label, result.returncode)
        assert (root / (label + '.stdout')).read_text() == 'FEX_CACHE_OK\n', label

    def snapshot(cache):
        return {str(p.relative_to(cache)): hashlib.sha256(p.read_bytes()).hexdigest()
                for p in cache.rglob('*.foz')}

    baseline = root / 'baseline'
    run(baseline, 'baseline')
    before = snapshot(baseline)
    run(baseline, 'baseline-warm')
    assert snapshot(baseline) == before, 'control cannot reuse its intact cache'
    lib = ctypes.CDLL('libxxhash.so.0')
    hash64 = lib.XXH3_64bits
    hash64.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
    hash64.restype = ctypes.c_uint64

    def retag(data, record):
        start, payload, size = record
        struct.pack_into('<I', data, start + 48, 0)
        blob = bytes(data[start:payload + size])
        struct.pack_into('<I', data, start + 48, hash64(blob, len(blob)) & 0xffffffff)

    cases = ['main-header', 'index-header', 'main-tail', 'index-tail', 'main-bitflip',
             'index-bitflip', 'wrong-foz-version', 'wrong-code-version', 'odd-extents',
             'extent-overflow', 'offset-overflow', 'count-overflow', 'host-entry-overflow',
             'relocation-overflow', 'unpublished-main']
    results = []
    for case in cases:
        if args.only and args.only != case:
            continue
        cache = root / case
        shutil.copytree(baseline, cache)
        main = next(p for p in cache.rglob('*.foz') if not p.name.endswith('_idx.foz'))
        index = main.with_name(main.stem + '_idx.foz')
        path = index if case.startswith('index-') or case in ('odd-extents', 'extent-overflow', 'offset-overflow') else main
        data = bytearray(path.read_bytes())
        recs = list(records(data))
        rec = recs[1]
        start, payload, size = rec
        if case.endswith('-header'):
            data = data[:7]
        elif case.endswith('-tail'):
            data = data[:-1]
        elif case.endswith('-bitflip'):
            data[payload + (36 if path == main else 0)] ^= 0x80
        elif case == 'wrong-foz-version':
            data[15] = 255
        elif case == 'wrong-code-version':
            struct.pack_into('<H', data, recs[0][1], 30)
            retag(data, recs[0])
        elif case == 'odd-extents':
            struct.pack_into('<I', data, payload + 56, 1)
            retag(data, rec)
        elif case == 'extent-overflow':
            struct.pack_into('<II', data, payload + 60, 0xffffffff, 0xffffffff)
            retag(data, rec)
        elif case == 'offset-overflow':
            struct.pack_into('<Q', data, payload + 20, 0xffffffffffffffff)
            retag(data, rec)
        elif case == 'count-overflow':
            struct.pack_into('<I', data, payload + 8, 0xffffffff)
            retag(data, rec)
        elif case == 'host-entry-overflow':
            host_size, count = struct.unpack_from('<II', data, payload + 4)
            struct.pack_into('<I', data, payload + 36 + host_size + count * 8, 0xffffffff)
            retag(data, rec)
        elif case == 'relocation-overflow':
            host_size, count, small = struct.unpack_from('<III', data, payload + 4)
            assert small, 'fixture must exercise packed relocations'
            struct.pack_into('<I', data, payload + 36 + host_size + count * 12, 0xffffffff)
            retag(data, rec)
        elif case == 'unpublished-main':
            data += data[start:payload + size]
        path.write_bytes(data)
        damaged = snapshot(cache)
        run(cache, case + '-rebuild')
        rebuilt = snapshot(cache)
        assert set(rebuilt) - set(damaged), (case, 'no replacement pair; damaged cache is still selected')
        assert all(rebuilt[p] == digest for p, digest in damaged.items()), 'recovery modified a potentially live file'
        for repeat in range(3):
            run(cache, case + '-warm' + str(repeat))
            assert snapshot(cache) == rebuilt, (case, 'replacement cache is not reused')
        results.append({'case': case, 'correct_output': True, 'old_pair_untouched': True,
                        'rebuild_then_three_warm_reuses': True, 'replacement_files': sorted(set(rebuilt) - set(damaged))})
    print(json.dumps({'cases': results}, indent=2))


if __name__ == '__main__':
    main()
