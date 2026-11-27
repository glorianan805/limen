#!/usr/bin/env python3
"""Run native Vulkan RE4 triangle tessellation bounds/count controls on one ICD."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

from msc_host_common import verify_loaded_libraries


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--driver', required=True, type=Path)
    p.add_argument('--output', required=True, type=Path)
    p.add_argument('--quick', action='store_true')
    a = p.parse_args()
    root = Path(__file__).resolve().parents[1]
    d, out = a.driver.resolve(), a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    include = root/'build/upstream/vulkan-headers-build/install/include'
    subprocess.run(['clang', '-O2', '-Wall', '-Wextra', '-Werror', '-I'+str(include),
                    str(root/'tools/tests/kk_tess_bounds.c'), '-L'+str(d/'loader/lib'),
                    '-lvulkan', '-o', str(out/'probe')], check=True)
    for stage in ('vert', 'tesc', 'tese'):
        subprocess.run(['glslangValidator', '-V', str(root/f'tools/tests/kk_tess_bounds.{stage}'),
                        '-o', str(out/(stage+'.spv'))], check=True, capture_output=True)
    subprocess.run(['glslangValidator', '-V', '-DSPACING=fractional_odd_spacing',
                    str(root/'tools/tests/kk_tess_bounds.tese'), '-o', str(out/'odd.spv')],
                   check=True, capture_output=True)
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_KK_')) and k != 'DISPLAY'}
    converter = d/'lib/libmetalirconverter.dylib'
    env.update(DYLD_LIBRARY_PATH=f'{d}/lib:{d}/loader/lib', DYLD_PRINT_LIBRARIES='1',
               VK_DRIVER_FILES=str(d/'icd.d/kosmickrisp_mesa_icd.aarch64.json'),
               LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_SHADER_COMPILER='msc',
               LIMEN_KK_MSC_COMPARE='0', LIMEN_KK_METAL_CACHE_DIR='0',
               MESA_SHADER_CACHE_DISABLE='true')
    # Every integer boundary in RE4's [1,15] foliage range, fractional transitions,
    # hardware limit/clamping, unequal edges, inner NaN and outer culling inputs.
    factors = [(str(x),)*4 for x in (0, .5, 1, 1.00001, 1.25, 2, 2.5, 3, 3.5,
               4, 5, 6, 7, 7.99, 8, 9, 10, 11, 12, 13, 14, 14.5, 15, 16, 63, 64, 65)]
    factors += [('1', '15', '3.5', '8'), ('15', '1', '2', '1'),
                ('15', '15', '15', 'nan'), ('nan', '1', '1', '1'),
                ('-1', '1', '1', '1'), ('inf',)*4]
    cases = []
    for spacing in ('equal', 'odd'):
        for batch in (1, 8):
            for mode in range(6):
                for i, f in enumerate(factors):
                    patches = (1, 4, 21, 22, 246)[i % 5]
                    instances = 3 if i % 3 == 0 else 1
                    cases.append((spacing, batch, mode, patches, instances, f))
    if a.quick:
        cases = [(s, b, m, n, 1, ('1',)*4) for s in ('equal', 'odd')
                 for b in (1, 8) for m in (0, 3) for n in (4, 246)]
    rows = []
    for i, (spacing, batch, mode, patches, instances, f) in enumerate(cases):
        env['LIMEN_KK_TESS_BATCH'] = str(batch)
        cmd = [str(out/'probe'), str(out/'vert.spv'), str(out/'tesc.spv'),
               str(out/('tese.spv' if spacing == 'equal' else 'odd.spv')),
               str(patches*3), str(instances), str(mode), *f]
        log = out/f'{i:04}.log'
        with log.open('w') as stream:
            try:
                rc = subprocess.run(cmd, env=env, stdout=stream, stderr=subprocess.STDOUT,
                                    timeout=90).returncode
            except subprocess.TimeoutExpired:
                rc = 'timeout'
        text = log.read_text(errors='replace')
        loader = verify_loaded_libraries(text, d, converter, 'msc')
        result = next((line for line in text.splitlines() if line.startswith('TESS_BOUNDS_')), '')
        passed = rc == 0 and result.startswith('TESS_BOUNDS_PASS:') and loader['verified']
        rows.append(dict(spacing=spacing, batch=batch, mode=mode, patches=patches,
                         instances=instances, factors=f, exit=rc, passed=passed,
                         result=result, loader=loader, log=log.name))
        if (i+1) % 40 == 0:
            print(f'{i+1}/{len(cases)} cases; {sum(not r["passed"] for r in rows)} failures', flush=True)
    report = dict(driver=str(d), driver_sha256=hashlib.sha256(
        (d/'lib/libvulkan_kosmickrisp.dylib').read_bytes()).hexdigest(),
        cases=len(rows), passed=sum(r['passed'] for r in rows), rows=rows)
    (out/'results.json').write_text(json.dumps(report, indent=2)+'\n')
    print(json.dumps({k: v for k, v in report.items() if k != 'rows'}), flush=True)
    return int(report['cases'] != report['passed'])


if __name__ == '__main__':
    raise SystemExit(main())
