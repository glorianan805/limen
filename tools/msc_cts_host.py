#!/usr/bin/env python3
"""Run native CTS comparisons with one explicit MSC test driver and checked totals."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
from cts_results import summarize_qpa
from msc_host_common import verify_loaded_libraries, verify_compiler_selection


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--driver', type=Path, required=True)
    p.add_argument('--converter', type=Path, required=True)
    p.add_argument('--cts', type=Path, required=True)
    p.add_argument('--case', action='append', required=True)
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--mode', choices=['msl', 'msc', 'both'], default='both')
    p.add_argument('--timeout', type=int, default=120)
    p.add_argument('--diagnostics', action='store_true')
    p.add_argument('--gpl', action='store_true', help='Explicitly enable the experimental pipeline-library feature')
    p.add_argument('--experimental-features', help='Explicit MESA_KK_EXPERIMENTAL profile for separately labeled controls; omitted by default')
    p.add_argument('--archive', type=Path, help='Explicit custom CTS resource archive for controlled output fixtures')
    p.add_argument('--allow-fallback', action='store_true', help='Check normal whole-pipeline fallback; not a strict MSC qualification run')
    a = p.parse_args()
    d, converter, cts, output = [x.resolve() for x in (a.driver, a.converter, a.cts, a.output)]
    output.mkdir(parents=True, exist_ok=False)
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_KK_'))}
    env.update(DYLD_LIBRARY_PATH=f'{d}/lib:{d}/loader/lib', DYLD_PRINT_LIBRARIES='1',
               VK_DRIVER_FILES=str(d/'icd.d/kosmickrisp_mesa_icd.aarch64.json'),
               LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE='0' if a.allow_fallback else '1',
               LIMEN_KK_METAL_CACHE_DIR='0', MESA_SHADER_CACHE_DISABLE='true',
               LIMEN_KK_CACHE_LOG='1' if a.diagnostics or a.gpl else '0')
    if a.gpl:
        env['LIMEN_KK_GPL'] = '1'
    if a.experimental_features:
        env['MESA_KK_EXPERIMENTAL'] = a.experimental_features
    inputs = {'environment': {k: v for k, v in env.items()
                             if k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_'))},
              'sha256': {str(x): hashlib.sha256(x.read_bytes()).hexdigest()
                         for x in [d/'lib/libvulkan_kosmickrisp.dylib', converter, cts]},
              'cases': a.case, 'strict_msc': not a.allow_fallback,
              'resource_archive': str(a.archive.resolve()) if a.archive else None}
    (output/'inputs.json').write_text(json.dumps(inputs, indent=2)+'\n')
    results = []
    modes = ['msl', 'msc'] if a.mode == 'both' else [a.mode]
    for i, case in enumerate(a.case):
        for mode in modes if i % 2 == 0 else modes[::-1]:
            tag = f'{i:03}-{mode}'
            env['LIMEN_KK_SHADER_COMPILER'] = mode
            command = [str(cts), '--deqp-case='+case,
                       '--deqp-log-filename='+str(output/(tag+'.qpa')),
                       '--deqp-log-images=enable']
            if a.archive:
                command.append('--deqp-archive-dir='+str(a.archive.resolve()))
            with (output/(tag+'.stdout')).open('w') as stdout, (output/(tag+'.stderr')).open('w') as stderr:
                try:
                    proc = subprocess.run(command, cwd=cts.parent, env=env,
                                          stdout=stdout, stderr=stderr, timeout=a.timeout)
                    code = proc.returncode
                except subprocess.TimeoutExpired:
                    code = 'timeout'
            text = (output/(tag+'.stdout')).read_text()
            totals = {k: int(v) for k, v in re.findall(
                r'^\s*(Passed|Failed|Not supported|Warnings|Waived):\s*(\d+)/', text, re.M)}
            qpa = output/(tag+'.qpa')
            checked = summarize_qpa(qpa.read_text(errors='replace')) if qpa.exists() else {}
            loaded = verify_loaded_libraries(
                (output/(tag+'.stderr')).read_text(errors='replace'), d, converter, mode)
            diagnostics = (output/(tag+'.stderr')).read_text(errors='replace')
            evidence = verify_compiler_selection(diagnostics)
            selection = mode != 'msc' or a.allow_fallback or evidence['verified']
            row = dict(case=case, mode=mode, exit=code, totals=totals,
                       loader=loaded,
                       strict_msc=not a.allow_fallback,
                       compiler_selection_verified=selection,
                       compiler_paths=evidence['paths'],
                       compiler_evidence=evidence,
                       qpa_complete=checked.get('complete', False),
                       success=code == 0 and selection and loaded['verified'] and checked.get('passed', False) and totals.get('Passed', 0) > 0 and
                       all(totals.get(x, 0) == 0 for x in ['Failed', 'Not supported', 'Warnings', 'Waived']))
            results.append(row)
            print(json.dumps(row), flush=True)
            (output/'results.json').write_text(json.dumps(results, indent=2)+'\n')
    return int(any(not r['success'] for r in results))


if __name__ == '__main__':
    raise SystemExit(main())
