#!/usr/bin/env python3
"""Run RE4-relevant host CTS groups with exact loader and per-case evidence."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import subprocess

from cts_results import summarize_qpa
from msc_host_common import verify_loaded_libraries


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--driver', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--batch', type=int, default=8)
    p.add_argument('--count-vertex', choices=('0', '1'), default='1')
    p.add_argument('--timeout', type=int, default=3600)
    p.add_argument('--group', action='append')
    p.add_argument('--metal-cache', type=Path, help='Exercise persistent libraries/archives across processes')
    a = p.parse_args()
    root = Path(__file__).resolve().parents[1]
    driver = a.driver.resolve()
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    cts = root / 'build/runtime/vulkan-cts-1.4.6.2/bin/deqp-vk'
    converter = driver / 'lib/libmetalirconverter.dylib'
    groups = a.group or [
        'dEQP-VK.tessellation.*', 'dEQP-VK.draw.*indirect*count*',
        'dEQP-VK.conditional_rendering.*', 'dEQP-VK.geometry.*',
        'dEQP-VK.synchronization*.op.single_queue*.*write*compute*read*vertex*',
        'dEQP-VK.synchronization*.op.single_queue*.*write*compute*read*fragment*',
    ]
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_KK_')) and k != 'DISPLAY'}
    env.update(DYLD_LIBRARY_PATH=f'{driver}/lib:{driver}/loader/lib',
               DYLD_PRINT_LIBRARIES='1',
               VK_DRIVER_FILES=str(driver/'icd.d/kosmickrisp_mesa_icd.aarch64.json'),
               LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_SHADER_COMPILER='msc',
               LIMEN_KK_MSC_COMPARE='0', LIMEN_KK_METAL_CACHE_DIR='0',
               MESA_SHADER_CACHE_DISABLE='true', LIMEN_KK_TESS_BATCH=str(a.batch))
    env['LIMEN_KK_INDIRECT_COUNT_VERTEX'] = a.count_vertex
    if a.metal_cache:
        env['LIMEN_KK_METAL_CACHE_DIR'] = str(a.metal_cache.resolve())
        env['LIMEN_KK_CACHE_LOG'] = '1'
    inputs = dict(environment={k: v for k, v in env.items() if k.startswith(
        ('DYLD_', 'VK_', 'MESA_', 'LIMEN_'))}, groups=groups,
        sha256={str(x): hashlib.sha256(x.read_bytes()).hexdigest() for x in (
            cts, converter, driver/'lib/libvulkan_kosmickrisp.dylib')})
    (out/'inputs.json').write_text(json.dumps(inputs, indent=2)+'\n')
    rows = []
    for i, group in enumerate(groups):
        tag = out/f'{i:02}'
        command = [str(cts), '--deqp-case='+group,
                   '--deqp-archive-dir='+str(root/'build/upstream/vk-gl-cts-1.4.6.2/external/vulkancts/data'),
                   '--deqp-log-filename='+str(tag.with_suffix('.qpa')),
                   '--deqp-log-images=disable']
        with tag.with_suffix('.stdout').open('w') as stdout, tag.with_suffix('.stderr').open('w') as stderr:
            try:
                code = subprocess.run(command, cwd=cts.parent, env=env,
                                      stdout=stdout, stderr=stderr, timeout=a.timeout).returncode
            except subprocess.TimeoutExpired:
                code = 'timeout'
        qpa = tag.with_suffix('.qpa')
        checked = summarize_qpa(qpa.read_text(errors='replace') if qpa.exists() else '')
        loaded = verify_loaded_libraries(tag.with_suffix('.stderr').read_text(errors='replace'),
                                         driver, converter, 'msl')
        row = dict(group=group, exit=code, loader=loaded, **checked)
        rows.append(row)
        (out/'results.json').write_text(json.dumps(rows, indent=2)+'\n')
        print(json.dumps({k: v for k, v in row.items() if k != 'cases'}), flush=True)
    print(json.dumps(dict(counts=dict(Counter(c['status'] for r in rows for c in r['cases'])),
                          complete=all(r['complete'] and r['loader']['verified'] for r in rows))), flush=True)
    return int(any(not r['complete'] or not r['loader']['verified'] for r in rows))


if __name__ == '__main__':
    raise SystemExit(main())
