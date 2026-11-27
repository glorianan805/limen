#!/usr/bin/env python3
"""Count real compiler children before/after an otherwise idle VkDevice.
Assisted-by: LLM. Use with the same msc_worker_idle executable for both arms.
"""
import argparse
import json
import os
from pathlib import Path
import select
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('before', 'after', 'fixture', 'output'):
        parser.add_argument('--' + name, type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rows = []
    for arm in ('before', 'after'):
        driver = getattr(args, arm).resolve()
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_', 'MTL_'))}
        env.pop('DISPLAY', None)
        env.update(DYLD_LIBRARY_PATH=f'{driver}/lib:{driver}/loader/lib',
                   DYLD_PRINT_LIBRARIES='1',
                   VK_DRIVER_FILES=str(driver / 'icd.d/kosmickrisp_mesa_icd.aarch64.json'),
                   LIMEN_KK_SHADER_COMPILER='msc', LIMEN_KK_MSC_WARM_WORKERS='1',
                   LIMEN_KK_MSC_WORKERS='4', LIMEN_KK_METAL_CACHE_DIR='0',
                   MESA_SHADER_CACHE_DISABLE='true')
        log = out / (arm + '.stderr')
        with log.open('w') as stderr:
            process = subprocess.Popen([str(args.fixture.resolve())], env=env,
                                       stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                       stderr=stderr, text=True)
            try:
                counts = []
                for phase in ('device-created', 'device-destroyed'):
                    assert select.select([process.stdout], [], [], 30)[0], phase
                    assert process.stdout.readline().strip() == phase
                    snapshot = subprocess.check_output(
                        ['/bin/ps', '-axo', 'pid,ppid,rss,comm'], text=True)
                    relevant = [snapshot.splitlines()[0]] + [
                        line for line in snapshot.splitlines()[1:]
                        if process.pid in (int(line.split()[0]), int(line.split()[1]))]
                    (out / (arm + '-' + phase + '.ps')).write_text('\n'.join(relevant) + '\n')
                    children = [line for line in snapshot.splitlines()[1:]
                                if int(line.split()[1]) == process.pid and
                                'limen-msc-compile-worker' in line]
                    counts.append(len(children))
                    process.stdin.write('\n'); process.stdin.flush()
                assert process.wait(timeout=30) == 0
            finally:
                if process.poll() is None:
                    process.terminate(); process.wait(timeout=10)
        # The idle candidate need not load the converter at all.
        loader = verify_loaded_libraries(log.read_text(), driver,
                                         driver / 'lib/libmetalirconverter.dylib',
                                         'msc' if arm == 'before' else 'msl')
        assert loader['verified'], loader
        assert counts == ([4, 0] if arm == 'before' else [0, 0]), counts
        rows.append(dict(arm=arm, created_children=counts[0], destroyed_children=counts[1],
                         loader=loader, passed=True))
    (out / 'results.json').write_text(json.dumps(rows, indent=2) + '\n')
    print(json.dumps(rows), flush=True)


if __name__ == '__main__':
    main()
