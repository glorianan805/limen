#!/usr/bin/env python3
"""Exercise real FEX disk-cache writes using static ELF files in an owned root.

Run on AArch64 Linux with the candidate FEX and clang/lld installed. This
checks correctness only; elapsed time is deliberately absent from results.
"""
import argparse
import ctypes
import hashlib
import json
import os
import re
import shutil
from pathlib import Path
import struct
import subprocess


def entries(path):
    data = path.read_bytes()
    offset = 16
    keys = []
    while offset < len(data):
        if offset + 56 > len(data):
            break
        key = data[offset:offset + 40]
        if key != b'\xff' * 40 and not re.fullmatch(rb'[0-9a-f]{32}\x00{8}', key):
            break
        size = struct.unpack_from('<I', data, offset + 40)[0]
        if offset + 56 + size > len(data):
            break
        keys.append(data[offset:offset + 40].hex())
        offset += 56 + size
    # exit_group can stop the async writer in its last, unpublished record.
    # Record that tail; only complete payloads can identify cached blocks.
    return keys, len(data) - offset


def index_keys(path):
    data = path.read_bytes()
    offset, keys = 16, set()
    while offset + 56 <= len(data):
        key = data[offset:offset + 40]
        if key != b'\xff' * 40 and not re.fullmatch(rb'[0-9a-f]{32}\x00{8}', key):
            break
        size = struct.unpack_from('<I', data, offset + 40)[0]
        if offset + 56 + size > len(data):
            break
        if size >= 28:
            keys.add(struct.unpack_from('<Q', data, offset + 56)[0])
        offset += 56 + size
    return keys


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--fex', required=True)
    parser.add_argument('--root', type=Path, required=True)
    parser.add_argument('--clang', default='clang-19')
    parser.add_argument('--previous-fex')
    parser.add_argument('--expected-version', type=int, default=31)
    parser.add_argument('--source', type=Path, required=True, help='verified source used to build FEX')
    parser.add_argument('--writer-grace-ns', type=int, default=100000000,
                        help='correctness-only nanosleep before exit_group; use 0 for rapid-exit diagnosis')
    args = parser.parse_args()
    if not 0 <= args.writer_grace_ns <= 999999999:
        parser.error('--writer-grace-ns must be between 0 and 999999999')
    root = args.root.resolve()
    root.mkdir(parents=True, exist_ok=False)
    assembly = root / 'fixture.S'
    executable = root / 'fixture'
    assembly.write_text('.global _start\n.text\n_start:\n' +
                        ''.join(f'block{i}:\nadd $1, %r12\njmp block{i+1}\n' for i in range(300)) +
                        'block300:\nmov $1, %rax\nmov $1, %rdi\nlea message(%rip), %rsi\n'
                        'mov $13, %rdx\nsyscall\n'
                        # This is a cache-write correctness fixture, not a
                        # throughput workload. Let the asynchronous writer
                        # finish before exit_group stops every host thread.
                        'mov $35, %rax\nlea delay(%rip), %rdi\nxor %rsi, %rsi\nsyscall\n'
                        'mov $231, %rax\nxor %rdi, %rdi\nsyscall\n'
                        '.section .rodata\nmessage: .ascii "FEX_CACHE_OK\\n"\n'
                        f'.balign 8\ndelay: .quad 0, {args.writer_grace_ns}\n')
    env = os.environ.copy()
    env.update(FEX_ROOTFS='/', FEX_DISKCACHE='1', FEX_MULTIBLOCK='0',
               XDG_CACHE_HOME=str(root / 'cache'), HOME=str(root / 'home'))
    (root / 'home').mkdir()

    def build(identity):
        subprocess.run([args.clang, '--target=x86_64-linux-gnu', '-nostdlib',
                        '-fuse-ld=lld', '-static', f'-Wl,--build-id=0x{identity}',
                        str(assembly), '-o', str(executable)], check=True)

    def run(extra=None, fex=None):
        # FEXServer can inherit stdout/stderr. Pipes would wait for the
        # daemon's EOF after the tested program has already exited normally.
        stdout = root / 'stdout.log'
        stderr = root / 'stderr.log'
        with stdout.open('w') as out, stderr.open('w') as err:
            result = subprocess.run([fex or args.fex, str(executable)], env=env | (extra or {}),
                                    stdout=out, stderr=err, timeout=120)
        with (root / 'execution.log').open('a') as log:
            log.write(stdout.read_text() + stderr.read_text())
        result.check_returncode()
        assert stdout.read_text() == 'FEX_CACHE_OK\n', stdout.read_text()

    def snapshot():
        return {str(p.relative_to(root)): {'size': p.stat().st_size,
                'sha256': hashlib.sha256(p.read_bytes()).hexdigest(),
                'metadata_format_version': struct.unpack_from('<H', p.read_bytes(), 72)[0],
                'keys': entries(p)[0], 'unpublished_tail_bytes': entries(p)[1]}
                for p in (root / 'cache').rglob('RWCacheDB*.foz') if not p.name.endswith('_idx.foz')}

    xxhash = ctypes.CDLL('libxxhash.so.0').XXH3_64bits
    xxhash.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
    xxhash.restype = ctypes.c_uint64

    def hash64(data):
        return xxhash(data, len(data))

    def build_id_key(identity):
        data = executable.read_bytes()
        entry, phoff = struct.unpack_from('<QQ', data, 24)
        phsize, phnum = struct.unpack_from('<HH', data, 54)
        loads = [struct.unpack_from('<Q', data, phoff + i * phsize + 16)[0]
                 for i in range(phnum) if struct.unpack_from('<I', data, phoff + i * phsize)[0] == 1]
        file_id = hash64(str(executable).encode()) ^ hash64(bytes.fromhex(identity))
        code_key = hash64(struct.pack('<QQ', entry - min(loads), file_id))
        index = next((root / 'cache').rglob('*_idx.foz'))
        machine_hash = int(index.parent.name, 16)
        process_hash = int(index.name.split('_')[1], 16)
        lookup_key = hash64(struct.pack('<QQQB', code_key, process_hash, machine_hash, 0))
        return lookup_key, index_keys(index)

    build('11' * 20)
    header = (args.source / 'FEXCore/Source/Interface/Core/DiskCache.h').read_text()
    version = int(re.search(r'FormatVersion = (\d+);', header)[1])
    assert version == args.expected_version, version
    config = json.loads((args.source / 'FEXCore/Source/Interface/Config/Config.json.in').read_text())
    # Config's grouping is an upstream detail; search for the option itself.
    def option(node, name):
        if isinstance(node, dict):
            if name in node:
                return node[name]
            for value in node.values():
                found = option(value, name)
                if found is not None:
                    return found
        return None
    assert option(config, 'DiskCacheMaxFileSize')['Default'] == '1073741824'
    old = {}
    if args.previous_fex:
        old_root = Path(args.previous_fex).parent.parent
        run({'LD_LIBRARY_PATH': str(old_root / 'lib/aarch64-linux-gnu'),
             'PATH': str(old_root / 'bin') + ':' + env['PATH']}, args.previous_fex)
        old = snapshot()
        assert old, 'previous FEX did not write a cache'
    run()
    first = snapshot()
    assert all(v['unpublished_tail_bytes'] == 0 for v in first.values()), 'rapid normal exit left an incomplete record'
    for index in (root / 'cache').rglob('*_idx.foz'):
        assert entries(index)[1] == 0, 'rapid normal exit left an incomplete index'
    (root / 'format-check.json').write_text(json.dumps({
        'previous': old, 'candidate': first}, indent=2) + '\n')
    assert first and any(len(x['keys']) > 1 for x in first.values()), 'no actual cache entries'
    assert all(x['metadata_format_version'] == version for x in first.values()), 'actual cache metadata version mismatch'
    assert all(x['metadata_format_version'] != version for x in old.values()), 'old-cache control has the candidate version'
    assert not set(old) & set(first), 'old-format cache was reused'
    if old:
        assert all(not (root / p).exists() for p in old), 'old-format cache not pruned'
    warm = first
    warm_history = [first]
    # Normal exit must drain the asynchronous writer, even with no grace.
    # Repeated fast exits must keep the entry point reachable through the
    # actual index and must not continually append duplicate compilations.
    for _ in range(20):
        run()
        current = snapshot()
        warm_history.append(current)
        assert all(v['unpublished_tail_bytes'] == 0 for v in current.values())
        for index in (root / 'cache').rglob('*_idx.foz'):
            assert entries(index)[1] == 0, 'rapid relaunch corrupted the index'
        if {p: set(v['keys']) for p, v in current.items()} == {p: set(v['keys']) for p, v in warm.items()}:
            warm = current
            if len(warm_history) == 21:
                break
            continue
        assert args.writer_grace_ns != 0, 'rapid relaunch appended uncached records'
        warm = current
    else:
        raise AssertionError('cache did not settle across twenty repeated runs')
    first_lookup, first_index = build_id_key('11' * 20)
    assert first_lookup in first_index, 'first build-id entry-point key absent from actual index'
    build('22' * 20)
    for _ in range(10):
        run()
        second_lookup, second_index = build_id_key('22' * 20)
        if second_lookup in second_index:
            break
    else:
        raise AssertionError('changed build-id entry-point key absent from actual index')
    second = snapshot()
    assert second_lookup != first_lookup
    stale = root / 'cache/fex-emu/DiskCache/old-version-fixture'
    stale.mkdir()
    (stale / 'sentinel').write_text('owned fixture only')
    run()
    assert not stale.exists(), 'stale machine bucket was not pruned'
    limited_cache = root / 'limited'
    for _ in range(3):
        run({'XDG_CACHE_HOME': str(limited_cache), 'FEX_DISKCACHEMAXFILESIZE': '4096'})
    limited = list(limited_cache.rglob('RWCacheDB_*.foz'))
    main_files = [p for p in limited if not p.name.endswith('_idx.foz')]
    assert main_files and all(p.stat().st_size <= 4096 for p in main_files)
    # Test the real default threshold with a sparse, owned diagnostic file.
    # Index entries remain valid; the extra bytes are unpublished capacity.
    quota = root / 'default-quota'
    shutil.copytree(root / 'cache', quota)
    quota_main = next(p for p in quota.rglob('RWCacheDB*.foz') if not p.name.endswith('_idx.foz'))
    with quota_main.open('r+b') as stream:
        stream.truncate(1073741824)
    build('33' * 20)
    run({'XDG_CACHE_HOME': str(quota)})
    assert quota_main.stat().st_size == 1073741824, 'default 1 GiB threshold allowed growth'
    # Leave room for a compiled blob but not its 56-byte FOZ key/header.
    # This checks the actual boundary accounting, rather than only an
    # already-full file or a conveniently aligned small limit.
    edge_cache = root / 'edge-limit'
    run({'XDG_CACHE_HOME': str(edge_cache), 'FEX_DISKCACHEMAXFILESIZE': '749'})
    edge_files = [p for p in edge_cache.rglob('RWCacheDB*.foz') if not p.name.endswith('_idx.foz')]
    edge_sizes = [p.stat().st_size for p in edge_files]
    default_edge = root / 'default-edge'
    shutil.copytree(root / 'cache', default_edge)
    default_edge_main = next(p for p in default_edge.rglob('RWCacheDB*.foz') if not p.name.endswith('_idx.foz'))
    with default_edge_main.open('r+b') as stream:
        stream.truncate(1073741824 - 249)
    build('44' * 20)
    run({'XDG_CACHE_HOME': str(default_edge)})
    default_edge_size = default_edge_main.stat().st_size
    print(json.dumps({'cache_version_from_verified_source': version, 'default_main_file_limit': 1073741824,
                      'writer_grace_ns': args.writer_grace_ns,
                      'previous': old, 'first': first,
                      'warm': warm, 'warm_history': warm_history, 'changed_build_id': second,
                      'entry_point_lookup_keys': [hex(first_lookup), hex(second_lookup)],
                      'default_full_cache_executes_without_growth': True,
                      'edge_limit_bytes': 749, 'edge_main_file_sizes': edge_sizes,
                      'default_edge_main_file_size': default_edge_size,
                      'stale_bucket_pruned': True, 'small_limit_bytes': 4096,
                      'limited_files': {str(p.relative_to(root)): p.stat().st_size for p in limited}}, indent=2))
    assert edge_sizes and max(edge_sizes) <= 749, 'FOZ key/header permits cache limit overshoot; see JSON'
    assert default_edge_size <= 1073741824, 'default 1 GiB boundary permitted an oversized record'
    assert all(v['unpublished_tail_bytes'] == 0 for state in (first, warm, second)
               for v in state.values()), 'interrupted or malformed main cache record; see JSON'
    for index in (root / 'cache').rglob('*_idx.foz'):
        assert entries(index)[1] == 0, 'interrupted or malformed cache index record'


if __name__ == '__main__':
    main()
