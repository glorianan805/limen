#!/usr/bin/env python3
"""A/B existing native fixtures for host recording cost and stale-submit logs.

Recording is CPU-only command encoding. The separate UAB and draw-skip controls
submit to the GPU and check their existing output oracles. Assisted-by: LLM.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries, verify_compiler_selection


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('before', 'after', 'fixture', 'uab', 'skip', 'shaders',
                 'skip-vertex', 'skip-fragment', 'output'):
        p.add_argument('--' + name, type=Path, required=True)
    p.add_argument('--pairs', type=int, default=7)
    p.add_argument('--draws', type=int, default=50000)
    a = p.parse_args()
    if not 1 <= a.pairs <= 12 or not 1 <= a.draws <= 100000:
        p.error('pairs must be 1..12 and draws 1..100000')
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    drivers = {key: getattr(a, key).resolve() for key in ('before', 'after')}
    fixture, uab, skip, shaders = [getattr(a, key).resolve() for key in
                                  ('fixture', 'uab', 'skip', 'shaders')]
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_', 'MTL_'))}
    base.pop('DISPLAY', None)
    rows = []

    def run(arm, name, command, extra=None, expect_exit=0, selection=True):
        driver = drivers[arm]
        env = dict(base, DYLD_LIBRARY_PATH=f'{driver}/lib:{driver}/loader/lib',
                   DYLD_PRINT_LIBRARIES='1',
                   VK_DRIVER_FILES=str(driver / 'icd.d/kosmickrisp_mesa_icd.aarch64.json'),
                   LIMEN_KK_SHADER_COMPILER='msc', LIMEN_KK_MSC_COMPARE='1',
                   LIMEN_KK_MSC_LEAN='1', LIMEN_KK_MSC_PRUNE='1',
                   LIMEN_KK_MSC_OBSERVED='1', LIMEN_KK_QUERY_AUDIT='0',
                   LIMEN_KK_MSC_WARM_WORKERS='1', LIMEN_KK_MSC_WORKERS='4',
                   LIMEN_KK_FUTURE_WAIT_IDLE='1', LIMEN_KK_COMPILE_QOS='1',
                   LIMEN_KK_GPL='1', MESA_KK_EXPERIMENTAL='custom_border',
                   MESA_SHADER_CACHE_DIR=str(out / arm / 'mesa'),
                   LIMEN_KK_METAL_CACHE_DIR=str(out / arm / 'metal'))
        env.update(extra or {})
        result = subprocess.run(list(map(str, command)), env=env, capture_output=True,
                                text=True, timeout=120)
        tag = f'{arm}-{name}'
        (out / (tag + '.stdout')).write_text(result.stdout)
        (out / (tag + '.stderr')).write_text(result.stderr)
        loader = verify_loaded_libraries(result.stderr, driver,
                                         driver / 'lib/libmetalirconverter.dylib', 'msc')
        compiler = verify_compiler_selection(result.stderr)
        row = dict(arm=arm, name=name, command=list(map(str, command)),
                   exit=result.returncode, loader=loader, compiler=compiler,
                   passed=result.returncode == expect_exit and loader['verified'] and
                          (compiler['verified'] or not selection))
        rows.append(row)
        (out / 'results.json').write_text(json.dumps(rows, indent=2) + '\n')
        assert row['passed'], (tag, row, result.stderr[-2000:])
        return row, result

    for pair in range(-1, a.pairs):
        for vary in (False, True):
            for arm in (('before', 'after') if pair % 2 else ('after', 'before')):
                command = [fixture / 'msc-vertex-robustness', fixture / 'active.vert.spv',
                           fixture / 'color.frag.spv', 'valid', '--record-only',
                           f'--draw-repeats={a.draws}']
                if vary:
                    command.append('--vary-binding')
                row, result = run(arm, f'record-{pair}-{int(vary)}', command)
                row.update(measurement=json.loads(result.stdout), warmup=pair == -1,
                           binding_changes=vary)
                assert row['measurement']['recording_cpu_ns'] > 0
                print(arm, pair, vary, row['measurement']['cpu_ns_per_draw'], flush=True)

    for arm in drivers:
        row, result = run(arm, 'resubmit', [uab, shaders / 'float-combined.spv', 0, 0, 0, 0],
                          dict(LIMEN_LEAN_TEST_RESUBMITS='1000', LIMEN_LEAN_TEST_DRAIN='1'))
        summaries = [json.loads(line) for line in result.stdout.splitlines()
                     if line.startswith('{') and json.loads(line).get('kind') == 'summary']
        lines = [line for line in result.stderr.splitlines()
                 if line.startswith('LIMEN_MSC_SUBMIT:')]
        row.update(submit_log_lines=len(lines), submit_log_bytes=sum(len(s) + 1 for s in lines),
                   summaries=summaries)
        assert len(lines) == (1000 if arm == 'before' else 1)
        assert len(summaries) == 1 and summaries[0]['mismatches'] == 0

    color = [a.skip_vertex.resolve(), a.skip_fragment.resolve()]
    for mode, kind, occlusion in [('off', 'none', 0), ('skip-until-ready', 'none', 0),
                                ('bounded', 'none', 0), ('skip-until-ready', 'query', 0),
                                ('skip-until-ready', 'precise', 0),
                                ('skip-until-ready', 'statistics', 0),
                                ('skip-until-ready', 'frames', 0),
                                ('skip-until-ready', 'clear', 0),
                                ('skip-until-ready', 'precise', 1),
                                ('skip-until-ready', 'fail', 0)]:
        failed = kind == 'fail'
        row, result = run('after', f'skip-{mode}-{kind}-{occlusion}',
                          [skip, *color, mode, kind],
                          dict(LIMEN_KK_DRAW_SKIP_OCCLUSION=str(occlusion)),
                          expect_exit=1 if failed else 0, selection=not failed)
        if failed:
            assert '-4' in result.stderr
        else:
            assert 'DRAW_SKIP:clear, barrier, copy, restored repeated command buffer and colour oracle pass' in result.stdout

    summary = {}
    for vary in (False, True):
        values = {}
        for arm in drivers:
            samples = [r['measurement']['cpu_ns_per_draw'] for r in rows
                       if r['arm'] == arm and 'measurement' in r and not r['warmup'] and
                       r['binding_changes'] == vary]
            values[arm] = dict(median=statistics.median(samples), samples=samples)
        values['improvement_percent'] = 100 * (1 - values['after']['median'] / values['before']['median'])
        summary['changed' if vary else 'stable'] = values
    paths = [Path(__file__), uab, skip, *color, fixture / 'msc-vertex-robustness',
             fixture / 'active.vert.spv', fixture / 'color.frag.spv', shaders / 'float-combined.spv']
    for driver in drivers.values():
        paths += [driver / 'build.lock', driver / 'lib/libvulkan_kosmickrisp.dylib']
    (out / 'results.json').write_text(json.dumps(rows, indent=2) + '\n')
    (out / 'summary.json').write_text(json.dumps(dict(
        scope='Native command recording CPU time; UAB/skip output correctness, no gameplay claim',
        all_passed=True, cpu_ns_per_draw=summary,
        sha256={str(path): hashlib.sha256(path.read_bytes()).hexdigest() for path in paths}), indent=2) + '\n')
    print(json.dumps(summary), flush=True)


if __name__ == '__main__':
    main()
