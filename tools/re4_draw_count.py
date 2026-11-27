#!/usr/bin/env python3
"""Native Vulkan indirect-count correctness and render-encoder A/B probe."""
import argparse
import json
import os
from pathlib import Path
import subprocess

from msc_host_common import verify_loaded_libraries


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--driver', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    a = p.parse_args()
    root = Path(__file__).resolve().parents[1]
    out, d = a.output.resolve(), a.driver.resolve()
    out.mkdir(parents=True, exist_ok=False)
    subprocess.run(['clang', '-O2', '-Wall', '-Wextra', '-Werror',
                    '-I'+str(root/'build/upstream/vulkan-headers-build/install/include'),
                    str(root/'tools/tests/kk_draw_count.c'), '-L'+str(d/'loader/lib'),
                    '-lvulkan', '-o', str(out/'probe')], check=True)
    subprocess.run(['glslangValidator', '-V', str(root/'tools/tests/kk_draw_count.vert'),
                    '-o', str(out/'vert.spv')], check=True, capture_output=True)
    env = {k: v for k, v in os.environ.items() if k != 'DISPLAY' and
           not k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_KK_'))}
    converter = d/'lib/libmetalirconverter.dylib'
    env.update(DYLD_LIBRARY_PATH=f'{d}/lib:{d}/loader/lib', DYLD_PRINT_LIBRARIES='1',
               VK_DRIVER_FILES=str(d/'icd.d/kosmickrisp_mesa_icd.aarch64.json'),
               LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_SHADER_COMPILER='msc',
               LIMEN_KK_MSC_COMPARE='0', LIMEN_KK_METAL_CACHE_DIR='0',
               MESA_SHADER_CACHE_DISABLE='true')
    rows = []
    # FNV matches the existing per-app policy bridge and the app's catalogue map.
    h = 14695981039346656037
    for b in b'limen-draw-count-probe':
        h = ((h ^ b)*1099511628211) & ((1 << 64)-1)
    for mode in ('off', 'on', 'app-off', 'app-on'):
        for indexed in (0, 1):
            for stride in ((5, 8) if indexed else (4, 5, 8)):
                env['LIMEN_KK_INDIRECT_COUNT_VERTEX'] = '0' if mode in ('off', 'app-on') else '1'
                env['LIMEN_KK_INDIRECT_COUNT_VERTEX_APPS'] = (
                    f'{h:016x}={int(mode == "app-on")}' if mode.startswith('app-') else '')
                log = out/f'{mode}-{indexed}-{stride}.log'
                with log.open('w') as f:
                    r = subprocess.run([str(out/'probe'), str(out/'vert.spv'), str(indexed), str(stride)],
                                       env=env, stdout=f, stderr=subprocess.STDOUT, timeout=90)
                text = log.read_text(errors='replace')
                loader = verify_loaded_libraries(text, d, converter, 'msc')
                counters = [json.loads(line.split('LIMEN_KK_ENCODERS:', 1)[1])
                            for line in text.splitlines() if line.startswith('LIMEN_KK_ENCODERS:')]
                total = {key: sum(row[key] for row in counters) for key in
                         ('render_encoders', 'compute_interrupts', 'predicate_count_kernels',
                          'count_vertex', 'count_fallback_off')}
                enabled = mode in ('on', 'app-on')
                expected = dict(render_encoders=32 if enabled else 160,
                                compute_interrupts=0 if enabled else 128,
                                predicate_count_kernels=0 if enabled else 128,
                                count_vertex=128 if enabled else 0,
                                count_fallback_off=0 if enabled else 128)
                passed = r.returncode == 0 and 'COUNT_PASS:' in text and loader['verified'] and total == expected
                row = dict(mode=mode, indexed=indexed, stride=stride, exit=r.returncode,
                           counters=total, expected=expected, loader=loader, passed=passed, log=log.name)
                rows.append(row)
                (out/'results.json').write_text(json.dumps(rows, indent=2)+'\n')
                print(json.dumps({k: v for k, v in row.items() if k != 'loader'}), flush=True)
    return int(any(not r['passed'] for r in rows))


if __name__ == '__main__':
    raise SystemExit(main())
