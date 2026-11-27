#!/usr/bin/env python3
"""Measure tessellation batch encoder counts on bounded synthetic draws.

Batch 64 here is an existing diagnostic switch, not a safe product policy.
The fixture repeats eight known triangles and checks pixels through resets
and resubmissions. It does not exercise arbitrary indirect allocation sizes.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

from msc_host_common import verify_loaded_libraries


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--driver', required=True, type=Path)
    p.add_argument('--output', required=True, type=Path)
    p.add_argument('--draws', type=int, choices=range(8, 65, 8), default=64)
    p.add_argument('--batch', type=int, choices=(1, 8, 64), action='append')
    p.add_argument('--object', choices=('0', '1'), default='0')
    p.add_argument('--app-override', action='store_true',
                   help='Set the opposite global value and select this probe by app hash')
    p.add_argument('--producer', action='store_true', help='Write arguments earlier in the same pass')
    p.add_argument('--counted', action='store_true', help='Also write and consume an indirect draw count')
    p.add_argument('--metal-cache', type=Path, help='Exercise R4 source-library persistence across processes')
    p.add_argument('--pipeline-futures', action='store_true', help='Compile through the normal pipeline-futures pool')
    a = p.parse_args()
    if a.counted and (not a.producer or a.draws != 64):
        p.error('--counted requires --producer and 64 draws')
    root = Path(__file__).resolve().parents[1]
    driver, out = a.driver.resolve(), a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    converter = driver/'lib/libmetalirconverter.dylib'
    subprocess.run(['clang', '-O2', '-Wall', '-Wextra', '-Werror',
                    '-I'+str(root/'build/upstream/vulkan-headers-build/install/include'),
                    str(root/'tools/tests/kk_tess_batch.c'),
                    '-L'+str(driver/'loader/lib'), '-lvulkan', '-o', str(out/'probe')], check=True)
    shaders = []
    for stem, stage in (('kk_tess_batch', 'vert'), ('kk_tess_batch', 'tesc'),
                        ('kk_tess_batch', 'tese'), ('kosmickrisp_geometry_shader', 'frag')):
        dest = out/f'{stage}.spv'
        defines = ['-DLIMEN_TESS_DRAW_ID_COLOURS=1'] if a.counted and stage == 'vert' else []
        subprocess.run(['glslangValidator', '-V', *defines, str(root/f'tools/tests/{stem}.{stage}'),
                        '-o', str(dest)], check=True, capture_output=True)
        shaders.append(str(dest))
    env = {k: v for k, v in os.environ.items() if k != 'DISPLAY' and
           not k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_'))}
    env.update(DYLD_LIBRARY_PATH=f'{driver}/lib:{driver}/loader/lib', DYLD_PRINT_LIBRARIES='1',
               VK_DRIVER_FILES=str(driver/'icd.d/kosmickrisp_mesa_icd.aarch64.json'),
               LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_SHADER_COMPILER='msc',
               LIMEN_KK_MSC_COMPARE='0', LIMEN_KK_METAL_CACHE_DIR='0',
               MESA_SHADER_CACHE_DISABLE='true', LIMEN_GEOMETRY_REUSE_ROUNDS='32',
               LIMEN_TESS_TEST_ENCODERS='1', LIMEN_TESS_TEST_DRAWS=str(a.draws),
               LIMEN_KK_ENCODER_STATS='1')
    env['LIMEN_KK_TESS_OBJECT'] = a.object
    if a.pipeline_futures:
        env['LIMEN_KK_PIPELINE_FUTURES'] = '1'
        env['LIMEN_KK_PIPELINE_THREADS'] = '4'
    if a.metal_cache:
        env['LIMEN_KK_METAL_CACHE_DIR'] = str(a.metal_cache.resolve())
        env['LIMEN_KK_CACHE_LOG'] = '1'
    if a.producer:
        producer = out/'producer.spv'
        subprocess.run(['glslangValidator', '-V', '--target-env', 'vulkan1.2',
                        str(root/'tools/tests/kk_tess_producer.vert'), '-o', str(producer)],
                       check=True, capture_output=True)
        env['LIMEN_TESS_TEST_PRODUCER_SPV'] = str(producer)
    if a.counted:
        env['LIMEN_TESS_TEST_COUNTED'] = '1'
    if a.app_override:
        h = 14695981039346656037
        for byte in b'limen-tess-encoders-probe':
            h = ((h ^ byte)*1099511628211) & ((1 << 64)-1)
        env['LIMEN_KK_TESS_OBJECT'] = str(1-int(a.object))
        env['LIMEN_KK_TESS_OBJECT_APPS'] = f'{h:016x}={a.object}'
    rows, reference = [], None
    for batch in a.batch or (1, 8, 64):
        env['LIMEN_KK_TESS_BATCH'] = str(batch)
        log = out/f'batch-{batch}.log'
        with log.open('w') as stream:
            result = subprocess.run([str(out/'probe'), *shaders], env=env, cwd=out,
                                    stdout=stream, stderr=subprocess.STDOUT, timeout=120)
        text = log.read_text(errors='replace')
        loaded = verify_loaded_libraries(text, driver, converter, 'msc')
        counters = [json.loads(line.split(':', 1)[1]) for line in text.splitlines()
                    if line.startswith('LIMEN_KK_ENCODERS:')]
        keys = ('cmd_buffers', 'begin_rendering', 'render_encoders', 'compute_interrupts',
                'tess_batches', 'tess_batched_draws', 'tess_object', 'tess_object_state',
                'tess_object_pipeline', 'count_fallback_emulation', 'predicate_count_kernels')
        total = {k: sum(row.get(k, 0) for row in counters) for k in keys}
        groups = (a.draws + batch - 1)//batch
        # Each of 32 recordings is submitted twice. KK re-encodes resubmissions;
        # the final empty recording flushes diagnostics without GPU work.
        expected = dict(cmd_buffers=65, begin_rendering=64,
                        render_encoders=64*(1+int(a.counted)) if a.object == '1' else 64*(1+groups),
                        compute_interrupts=64*int(a.counted) if a.object == '1' else 64*groups,
                        tess_batches=64*groups if batch > 1 else 0,
                        tess_batched_draws=64*a.draws if batch > 1 else 0,
                        tess_object=64 if a.object == '1' else 0,
                        tess_object_state=0, tess_object_pipeline=0,
                        count_fallback_emulation=64 if a.counted else 0,
                        predicate_count_kernels=64 if a.counted else 0)
        hashes = re.findall(r'^reuse_round=(\d+) .*image_hash=([0-9a-f]+)$', text, re.M)
        if reference is None:
            reference = hashes
        marker = (f'TESS_BATCH_PASS:images=32:triangles-per-image=8:draws-per-image={a.draws}'
                  ':checked-components=1024')
        passed = (result.returncode == 0 and loaded['verified'] and total == expected and
                  marker in text and len(hashes) == 32 and hashes == reference and
                  len({h for _, h in hashes}) == 1)
        row = dict(batch=batch, draws=a.draws, exit=result.returncode, passed=passed,
                   counters=total, expected=expected, loader=loaded, images=hashes, log=log.name)
        rows.append(row)
        print(json.dumps({k: v for k, v in row.items() if k not in ('loader', 'images')}), flush=True)
    report = dict(driver=str(driver), driver_sha256=hashlib.sha256(
        (driver/'lib/libvulkan_kosmickrisp.dylib').read_bytes()).hexdigest(), rows=rows)
    (out/'results.json').write_text(json.dumps(report, indent=2)+'\n')
    return int(any(not row['passed'] for row in rows))


if __name__ == '__main__':
    raise SystemExit(main())
