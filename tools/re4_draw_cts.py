#!/usr/bin/env python3
"""Finish a host CTS group, recording crashes and resuming untouched cases.

A crashed process isn't a passing suite. Preserve every attempt, mark its
unfinished case as Crash, then run the cases it never reached. A baseline
can import already completed results only when the driver hash matches.
"""
import argparse
from collections import Counter
import fnmatch
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

from cts_results import summarize_qpa
from msc_host_common import verify_loaded_libraries


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--driver', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--resume', type=Path)
    p.add_argument('--import-qpa', type=Path,
                   help='Import an interrupted attempt with matching loader proof (.qpa/.stderr)')
    p.add_argument('--max-device-losses', type=int, default=2,
                   help='Stop after repeated GPU device loss; report remaining cases incomplete')
    p.add_argument('--group', default='dEQP-VK.draw.*',
                   help='CTS pattern; crash accounting also works for synchronization/WSI')
    p.add_argument('--draw-upload-reuse', choices=('0', '1'),
                   help='Explicit R12 recording policy; omitted uses the driver default')
    p.add_argument('--exclude', action='append', default=[],
                   help='Explicitly omit a hazardous case family; record every omitted name')
    a = p.parse_args()
    root = Path(__file__).resolve().parents[1]
    d, out = a.driver.resolve(), a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    cts = root/'build/runtime/vulkan-cts-1.4.6.2/bin/deqp-vk'
    converter = d/'lib/libmetalirconverter.dylib'
    env = {k: v for k, v in os.environ.items() if k != 'DISPLAY' and
           not k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_KK_'))}
    env.update(DYLD_LIBRARY_PATH=f'{d}/lib:{d}/loader/lib', DYLD_PRINT_LIBRARIES='1',
               VK_DRIVER_FILES=str(d/'icd.d/kosmickrisp_mesa_icd.aarch64.json'),
               LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_SHADER_COMPILER='msc',
               LIMEN_KK_MSC_COMPARE='0', LIMEN_KK_METAL_CACHE_DIR='0',
               MESA_SHADER_CACHE_DISABLE='true', LIMEN_KK_TESS_BATCH='8',
               LIMEN_KK_INDIRECT_COUNT_VERTEX='1')
    if a.draw_upload_reuse is not None:
        env['LIMEN_KK_DRAW_UPLOAD_REUSE'] = a.draw_upload_reuse
    sha = hashlib.sha256((d/'lib/libvulkan_kosmickrisp.dylib').read_bytes()).hexdigest()
    common = [str(cts), '--deqp-archive-dir='+str(
        root/'build/upstream/vk-gl-cts-1.4.6.2/external/vulkancts/data'), '--deqp-log-images=disable']
    listing = out/'cases.txt'
    subprocess.run(common+['--deqp-case='+a.group, '--deqp-runmode=txt-caselist',
                           '--deqp-caselist-export-file='+str(listing),
                           '--deqp-log-filename='+str(out/'listing.qpa')], cwd=out,
                   env={**env, 'DYLD_PRINT_TO_FILE': str(out/'listing.dyld.log')},
                   check=True, stdout=subprocess.DEVNULL)
    listed = [line[6:] for line in listing.read_text().splitlines() if line.startswith('TEST: ')]
    excluded = [case for case in listed if any(fnmatch.fnmatchcase(case, pattern) for pattern in a.exclude)]
    excluded_set = set(excluded)
    cases = [case for case in listed if case not in excluded_set]
    (out/'selection.json').write_text(json.dumps(dict(group=a.group, listed=len(listed),
        exclude_patterns=a.exclude, excluded=excluded, selected=len(cases)), indent=2)+'\n')
    if not cases:
        raise RuntimeError('CTS pattern matched no cases: '+a.group)
    case_set = set(cases)
    records, attempts = {}, []

    def snapshot():
        return dict(group=a.group, driver_sha256=sha, draw_upload_reuse=a.draw_upload_reuse,
                    expected=len(cases), complete=len(records)==len(cases),
                    counts=dict(Counter(records.values())), cases=[dict(case=k, status=v)
                    for k, v in records.items()], attempts=attempts)

    def consume(tag, code):
        text = tag.with_suffix('.qpa').read_text(errors='replace')
        summary = summarize_qpa(text)
        if summary['errors']:
            raise RuntimeError(summary['errors'])
        for row in summary['cases']:
            if row['case'] not in case_set:
                raise RuntimeError('result outside the selected pattern: '+row['case'])
            if row['case'] in records:
                raise RuntimeError('duplicate result: '+row['case'])
            records[row['case']] = row['status']
        unfinished = set(re.findall(r'^#beginTestCaseResult\s+(\S+)', text, re.M))-set(records)
        if code is not None and code < 0 and len(unfinished) == 1:
            records[unfinished.pop()] = 'Crash'
        elif (not summary['complete'] and not unfinished and summary['cases']
              and summary['cases'][-1]['status'] == 'DeviceLost'):
            # CTS aborts a run after device loss, with a real failing case
            # result but no endSession. Preserve it and resume untouched cases.
            pass
        elif not summary['complete']:
            raise RuntimeError('interrupted without one identifiable crash: '+str(tag))
        # Compiler children and CTS can split stderr writes in the middle of
        # a dyld path. Keep loader diagnostics separate from application logs.
        loader_log = tag.with_suffix('.dyld.log')
        if not loader_log.exists():
            loader_log = tag.with_suffix('.stderr')
        loaded = verify_loaded_libraries(loader_log.read_text(errors='replace'),
                                         d, converter, 'msc')
        if not loaded['verified']:
            raise RuntimeError(loaded)
        attempts.append(dict(tag=str(tag), exit=code, loader=loaded))

    if a.import_qpa:
        consume(a.import_qpa.resolve().with_suffix(''), None)
    if a.resume:
        old = a.resume.resolve()
        inputs = json.loads((old/'inputs.json').read_text())
        if sha not in inputs['sha256'].values():
            raise RuntimeError('resume driver hash mismatch')
        row = next(row for row in json.loads((old/'results.json').read_text())
                   if row['group'] == a.group)
        consume(old/'01', row['exit'])
    if records:
        (out/'results.json').write_text(json.dumps(snapshot(), indent=2)+'\n')
    for i in range(64):
        pending = [case for case in cases if case not in records]
        if not pending:
            break
        tag = out/f'{i:02}'
        tag.with_suffix('.txt').write_text('\n'.join(pending)+'\n')
        with tag.with_suffix('.stdout').open('w') as stdout, tag.with_suffix('.stderr').open('w') as stderr:
            code = subprocess.run(common+['--deqp-caselist-file='+str(tag.with_suffix('.txt')),
                                         '--deqp-log-filename='+str(tag.with_suffix('.qpa'))],
                                  cwd=out, env={**env, 'DYLD_PRINT_TO_FILE': str(tag.with_suffix('.dyld.log'))},
                                  stdout=stdout, stderr=stderr, timeout=7200).returncode
        before = len(records)
        consume(tag, code)
        if len(records) <= before:
            raise RuntimeError('no progress: '+str(tag))
        result = snapshot()
        (out/'results.json').write_text(json.dumps(result, indent=2)+'\n')
        print(json.dumps({k: v for k, v in result.items() if k not in ('cases', 'attempts')}), flush=True)
        if result['counts'].get('DeviceLost', 0) >= a.max_device_losses:
            result['stop_reason'] = 'repeated_device_loss'
            (out/'results.json').write_text(json.dumps(result, indent=2)+'\n')
            break
    else:
        raise RuntimeError('too many crashing attempts')
    return int(len(records) != len(cases))


if __name__ == '__main__':
    raise SystemExit(main())
