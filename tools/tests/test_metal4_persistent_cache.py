"""Archive hit checks use real offscreen GPU results, without timing claims."""
import os
import hashlib
from pathlib import Path
import platform
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


@unittest.skipUnless(platform.system() == 'Darwin' and platform.machine() == 'arm64', 'native Apple Metal 4 control')
class Metal4CacheTests(unittest.TestCase):
    def test_source_disk_budget_spans_old_driver_generations(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'source-budget'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', '-I', str(ROOT / 'tools'),
                            str(ROOT / 'tools/tests/metal4_source_disk_budget.m'), '-framework',
                            'Metal', '-framework', 'Foundation', '-o', str(binary)], check=True)
            result = subprocess.run([str(binary), str(Path(temporary) / 'cache')],
                                    capture_output=True, text=True, check=True, timeout=15)
            self.assertIn('all-generations=1:recent-kept=1:byte-budget=1:oversize-removed=1', result.stdout)

    def test_exact_source_libraries_reuse_and_coalesce_without_global_compile_lock(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'source-libraries'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', '-I', str(ROOT / 'tools'),
                            str(ROOT / 'tools/tests/metal4_source_libraries.m'), '-framework',
                            'Metal', '-framework', 'Foundation', '-pthread', '-o', str(binary)], check=True)
            result = subprocess.run([str(binary)], env=dict(os.environ, LIMEN_KK_CACHE_LOG='1'),
                                    capture_output=True, text=True, check=True, timeout=15)
            self.assertIn('METAL4_LIBRARY_PASS:threads=16:unique=64:requests=2048:calls=64:retry=1:options-isolated=1:identity-unchanged=1:checkpoint-hit=1:', result.stdout)
            self.assertRegex(result.stderr, r'LIMEN_METAL_SOURCE_REQUEST:phase=begin:worker=\d+:thread=\d+:key=[0-9a-f]{64}:source-bytes=')
            self.assertIn(':success=0', result.stderr)
            self.assertIn('LIMEN_METAL_SOURCE_REQUEST:phase=memory:', result.stderr)

    def test_idle_checkpoint_does_not_run_on_request_and_final_release_joins(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'idle'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', '-I', str(ROOT / 'tools'),
                            str(ROOT / 'tools/tests/metal4_cache_idle.m'), '-framework',
                            'Metal', '-framework', 'Foundation', '-pthread', '-o', str(binary)], check=True)
            result = subprocess.run([str(binary)], capture_output=True, text=True, check=True, timeout=15)
            self.assertIn('METAL4_IDLE_PASS:request-never-saves=1:active-create-exclusion=1:time-bound=15:final-joins=1:final-cancels-idle=1', result.stdout)
            self.assertIn('METAL4_RETRY_THROTTLE_PASS:attempts-before-retry=1:', result.stdout)
            self.assertIn(':dirty-retained=1:final-cancels-backoff=1', result.stdout)

    def test_binary_singleflight_retains_thousands_and_retries_failure(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'singleflight'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', '-I', str(ROOT / 'tools'),
                            str(ROOT / 'tools/tests/metal4_cache_singleflight.m'), '-framework',
                            'Metal', '-framework', 'Foundation', '-pthread', '-o', str(binary)], check=True)
            result = subprocess.run([str(binary)], capture_output=True,
                                    env=dict(os.environ, LIMEN_KK_CACHE_TIMING='1'),
                                    text=True, check=True, timeout=30)
            self.assertIn('unique=2048:requests=34816:compiles=2048:retry=1', result.stdout)
            self.assertIn('METAL4_CHECKPOINT_LOCK_PASS:periodic-deferred=1:serializer-preserved=1:final-attempt=1', result.stdout)
            self.assertIn('METAL4_BUDGET_PASS:segments=300:count-cap=0:hit-lru=1:byte-budget=1', result.stdout)
            self.assertIn('METAL4_DIRTY_RETRY_PASS:serialize-no=2:fsync-failure=1:rename-failure=1:fresh-worker-publish=1:serializer-calls=1:bytes-and-selectors=1', result.stdout)
            self.assertIn('METAL4_METADATA_RETRY_PASS:recency=1:foreign-stage-budget-safe=1', result.stdout)
            self.assertIn('LIMEN_METAL_CACHE_TIMING:kind=binary:', result.stderr)
            self.assertIn(':reuse=memory:probes=0:', result.stderr)
            self.assertNotIn('LIMEN_METAL_CACHE:kind=', result.stderr)

    def test_indexed_lookup_retains_more_than_sixteen_segments(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'scaling'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', '-I', str(ROOT / 'tools'),
                            str(ROOT / 'tools/tests/metal4_cache_scaling.m'), '-framework',
                            'Metal', '-framework', 'Foundation', '-pthread', '-o', str(binary)], check=True)
            for phase in ('cold', 'warm'):
                result = subprocess.run([str(binary), str(Path(temporary) / 'cache'), phase],
                    env=dict(os.environ, MTL_DEBUG_LAYER='1', LIMEN_KK_CACHE_LOG='1'), capture_output=True, text=True, check=True, timeout=90)
                self.assertIn('segments=40:values=640', result.stdout)
                self.assertEqual(result.stderr.count(f'kind=compute:archive-hit={int(phase == "warm")}'), 40)

    def test_binary_interpolation_body_and_linked_pipeline_persist(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'interpolation-air'
            subprocess.run(['xcrun', 'clang', '-Wall', '-Wextra', '-Werror',
                            '-mmacosx-version-min=26.0',
                            str(ROOT / 'tools/tests/kosmickrisp_gpl_interpolation_air.m'),
                            '-framework', 'Metal', '-framework', 'Foundation',
                            '-o', str(binary)], check=True)
            for mode in ((), ('--linear',)):
                for encoding in ((), ('--metal4',)):
                    result = subprocess.run([str(binary), *mode, *encoding],
                        env=dict(os.environ, MTL_DEBUG_LAYER='1', LIMEN_KK_CACHE_LOG='1'), capture_output=True,
                        text=True, check=True, timeout=60)
                    self.assertRegex(result.stdout, r'\bsamples=1024 components=4096 max_error=0\s')
                    self.assertIn('link_source_requests=0 link_binary_requests=0', result.stdout)
                cache = Path(temporary) / ('linear' if mode else 'perspective')
                for phase in ('cold', 'warm'):
                    result = subprocess.run([str(binary), *mode, '--metal4', '--cache', str(cache)],
                        env=dict(os.environ, MTL_DEBUG_LAYER='1', LIMEN_KK_CACHE_LOG='1'), capture_output=True,
                        text=True, check=True, timeout=60)
                    self.assertNotIn('binary-archive-exception=', result.stderr)
                    self.assertRegex(result.stdout, r'\bsamples=1024 components=4096 max_error=0\s')
                    for kind in ('binary-function', 'render'):
                        self.assertIn(f'kind={kind}:archive-hit={int(phase == "warm")}', result.stderr)
                    if phase == 'warm':
                        self.assertNotIn('compile-required=1', result.stderr)
                changed = subprocess.run([str(binary), *mode, '--metal4', '--cache', str(cache),
                                          '--corrupt-result'],
                    env=dict(os.environ, MTL_DEBUG_LAYER='1', LIMEN_KK_CACHE_LOG='1'), capture_output=True, text=True, timeout=60)
                self.assertEqual(changed.returncode, 1)
                self.assertNotIn('binary-archive-exception=', changed.stderr)
                self.assertIn('GPU reference: failed', changed.stderr)
                self.assertIn('kind=binary-function:archive-hit=0:binary-compile-required=1', changed.stderr)
                self.assertIn('kind=render:archive-hit=', changed.stderr)
                mismatch = re.search(r'GPU_REFERENCE_MISMATCH .* error=(\S+)', changed.stderr)
                self.assertIsNotNone(mismatch)
                self.assertAlmostEqual(float(mismatch[1]), 0.1, places=5)
            bad = subprocess.run([str(binary), '--corrupt-result'],
                env=dict(os.environ, MTL_DEBUG_LAYER='1', LIMEN_KK_CACHE_LOG='1'), capture_output=True, text=True, timeout=60)
            self.assertEqual(bad.returncode, 1)
            self.assertIn('GPU reference: failed', bad.stderr)

    def test_checkpoint_drains_parallel_creates_and_reloads_before_release(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'checkpoint'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', '-I', str(ROOT / 'tools'),
                            str(ROOT / 'tools/tests/metal4_cache_checkpoint.m'), '-framework',
                            'Metal', '-framework', 'Foundation', '-pthread', '-o', str(binary)], check=True)
            for phase in ('cold','warm'):
                result = subprocess.run(['nice','-n','10',str(binary),str(Path(temporary)/'cache'),phase],
                    env=dict(os.environ, MTL_DEBUG_LAYER='1', LIMEN_KK_CACHE_LOG='1'),capture_output=True,text=True,check=True,timeout=60)
                self.assertIn('archive-before-release=1:values=32',result.stdout)
                if phase=='cold': self.assertIn('LIMEN_METAL_CACHE:store:saved=1',result.stderr)
                else: self.assertNotIn('pipeline-compile-required=1',result.stderr)

    def test_async_compiles_stay_synchronous_with_an_archive_serializer(self):
        """macOS 27.0.1 crashes async Metal 4 tasks on a serializing compiler."""
        with tempfile.TemporaryDirectory() as temporary:
            temp = Path(temporary)
            binary = temp / 'async-serializer'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', '-I', str(ROOT / 'tools'),
                            str(ROOT / 'tools/tests/metal4_async_serializer.m'), '-framework',
                            'Metal', '-framework', 'Foundation', '-o', str(binary)], check=True)
            for name, cache, expect in (('serialized', str(temp / 'cache'), '0'), ('uncached', '0', '1')):
                # A never-compiled kernel makes Metal send a real compile request.
                source = temp / f'{name}.metal'
                source.write_text('#include <metal_stdlib>\nusing namespace metal;\n'
                                  'kernel void limen_async_gate(device float *b [[buffer(0)]], uint i [[thread_position_in_grid]])'
                                  f' {{ b[i] = sin(b[i]) * {int.from_bytes(os.urandom(4), "little")}.0; }}\n')
                air = temp / f'{name}.air'
                library = temp / f'{name}.metallib'
                subprocess.run(['xcrun', 'metal', '-std=metal4.0', '-c', str(source), '-o', str(air)], check=True)
                subprocess.run(['xcrun', 'metallib', str(air), '-o', str(library)], check=True)
                result = subprocess.run([str(binary), str(library), cache, expect],
                                        capture_output=True, text=True, timeout=60)
                self.assertEqual(result.returncode, 0, result.stderr[-2000:])
                self.assertIn(f'METAL4_ASYNC_SERIALIZER_PASS:serializer={int(expect == "0")}:async={expect}:pipelines=24',
                              result.stdout)
                if expect == '0':
                    self.assertIn('LIMEN_METAL_TASKS:async-refused=1 reason=pipeline-data-set-serializer', result.stderr)

    def test_captured_script_and_libraries_build_offline_gpu_binaries(self):
        """LIMEN_KK_METAL_CAPTURE=1 output must let metal-tt rebuild every pipeline."""
        import json, sys
        sys.path.insert(0, str(ROOT / 'tools'))
        import metal_gpu_package
        with tempfile.TemporaryDirectory() as temporary:
            temp = Path(temporary)
            binary = temp / 'capture'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', '-I', str(ROOT / 'tools'),
                            str(ROOT / 'tools/tests/metal4_capture.m'), '-framework',
                            'Metal', '-framework', 'Foundation', '-o', str(binary)], check=True)
            nonce = int.from_bytes(os.urandom(4), 'little')
            source = temp / 'source.metal'
            source.write_text('#include <metal_stdlib>\nusing namespace metal;\n'
                f'kernel void limen_capture_kernel(device float *b [[buffer(0)]], uint i [[thread_position_in_grid]]) {{ b[i] = cos(b[i]) * {nonce}.0; }}\n'
                'vertex float4 limen_capture_vertex(uint v [[vertex_id]]) { return float4(float(v & 1), float(v >> 1), 0, 1); }\n'
                f'fragment float4 limen_capture_fragment() {{ return float4({nonce % 7}.0 / 7.0, 0, 0, 1); }}\n')
            data = temp / 'data.metal'
            data.write_text('#include <metal_stdlib>\nusing namespace metal;\n'
                f'kernel void limen_capture_data(device float *b [[buffer(0)]], uint i [[thread_position_in_grid]]) {{ b[i] = exp(b[i]) + {nonce}.0; }}\n')
            subprocess.run(['xcrun', 'metal', '-std=metal4.0', '-c', str(data), '-o', str(temp / 'data.air')], check=True)
            subprocess.run(['xcrun', 'metallib', str(temp / 'data.air'), '-o', str(temp / 'data.metallib')], check=True)
            cache = temp / 'cache'
            result = subprocess.run([str(binary), 'capture', str(source), str(temp / 'data.metallib'), str(cache)],
                                    capture_output=True, text=True, timeout=120)
            self.assertEqual(result.returncode, 0, result.stderr[-2000:])
            self.assertIn('METAL4_CAPTURE_PASS:mode=capture', result.stdout)
            self.assertIn('LIMEN_METAL_CAPTURE:script=1', result.stderr)
            self.assertIn('LIMEN_METAL_CACHE:store:saved=1', result.stderr)
            architecture = re.search(r'architecture=(\S+?):', result.stdout)[1]
            [capture] = list(cache.glob('device-*/capture'))
            [script] = list((capture / 'scripts').glob('*.mtl4-json'))
            libraries = json.loads(script.read_text())['libraries']
            # Every library is named by content; none needs its MSL source.
            self.assertEqual(len(libraries), 2, libraries)
            for library in libraries:
                self.assertIn('from_data', library['path'])
                self.assertTrue((capture / 'libs' / (library['label'].lower() + '.metallib')).is_file())
            self.assertEqual(json.loads((capture / 'device.json').read_text())['architecture'], architecture)
            archive = temp / 'package.metalarc'
            summary = metal_gpu_package.build(capture, archive, [architecture])
            self.assertEqual(summary['exit'], 0, summary['stderr'])
            self.assertEqual(summary['missing_libraries'], 0)
            self.assertEqual(sum(k['kept'] for k in summary['pipelines'].values()), 7, summary)
            lookup = subprocess.run([str(binary), 'lookup', str(source), str(temp / 'data.metallib'), str(archive)],
                                    capture_output=True, text=True, timeout=120)
            self.assertEqual(lookup.returncode, 0, lookup.stdout + lookup.stderr[-2000:])
            self.assertIn('METAL4_CAPTURE_PASS:mode=lookup:hits=7:control-hits=0', lookup.stdout)

    def test_capture_is_off_unless_enabled(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'metal-cache'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', '-I', str(ROOT / 'tools'),
                            str(ROOT / 'tools/tests/metal4_persistent_cache.m'), '-framework',
                            'Metal', '-framework', 'Foundation', '-o', str(binary)], check=True)
            env = {k: v for k, v in os.environ.items() if k != 'LIMEN_KK_METAL_CAPTURE'}
            result = subprocess.run([str(binary), str(Path(temporary) / 'cache'), 'cold'],
                                    env=env, capture_output=True, text=True, check=True)
            self.assertNotIn('LIMEN_METAL_CAPTURE', result.stderr)
            self.assertEqual(list(Path(temporary).glob('cache/device-*/capture')), [])

    def test_compiler_task_admission_and_ownership(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'compiler-tasks'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', '-I', str(ROOT / 'tools'),
                            str(ROOT / 'tools/tests/metal_compiler_tasks.m'), '-framework',
                            'Metal', '-framework', 'Foundation', '-pthread', '-o', str(binary)], check=True)
            result = subprocess.run([str(binary)], capture_output=True, text=True, check=True, timeout=60)
            self.assertIn('METAL_TASKS:sync/async success/error, admission, ownership', result.stdout)

    def test_fresh_process_reuses_compute_and_render_binaries(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'metal-cache'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', '-I', str(ROOT / 'tools'),
                            str(ROOT / 'tools/tests/metal4_persistent_cache.m'), '-framework',
                            'Metal', '-framework', 'Foundation', '-o', str(binary)], check=True)
            for phase in ('cold', 'warm'):
                result = subprocess.run([str(binary), str(Path(temporary) / 'cache'), phase],
                    env=dict(os.environ, MTL_DEBUG_LAYER='1', LIMEN_KK_CACHE_LOG='1'), capture_output=True, text=True, check=True)
                self.assertIn('values=16:pixels=16', result.stdout)
                for kind in ('compute', 'render'):
                    self.assertIn(f'kind={kind}:archive-hit={int(phase == "warm")}', result.stderr)
                if phase == 'warm':
                    self.assertNotIn('pipeline-compile-required=1', result.stderr)
                    self.assertIn('METAL4_SOURCE_DISK_PASS:calls=0:hits=1:misses=0:rejected=0', result.stdout)
                else:
                    self.assertIn('METAL4_SOURCE_DISK_PASS:calls=1:hits=0:misses=1:rejected=0', result.stdout)
            miss = subprocess.run([str(binary), str(Path(temporary) / 'cache'), 'warm', 'miss'],
                env=dict(os.environ, MTL_DEBUG_LAYER='1', LIMEN_KK_CACHE_LOG='1'), capture_output=True, text=True, check=True)
            self.assertIn('pipeline-compile-required=1:previously-seen=1', miss.stderr)
            self.assertIn('METAL4_REPEAT_MISS_PASS:new-function:verified-values=16', miss.stdout)

            # Truncated, checksum-invalid and valid bytes under the wrong key
            # must recompile while still using the original PSO archive.
            records = list(Path(temporary).glob('cache/device-*/source-libraries-v2/*/*.aircache'))
            self.assertEqual(len(records), 2)
            original = {p: p.read_bytes() for p in records}
            for damage in ('truncated', 'checksum', 'swapped', 'metal-invalid'):
                for i, path in enumerate(records):
                    data = original[path]
                    path.write_bytes(b'bad' if damage == 'truncated' else
                                     (bytes([data[0] ^ 1]) + data[1:]) if damage == 'checksum' else
                                     original[records[1-i]] if damage == 'swapped' else
                                     hashlib.sha256(path.stem.encode() + b'invalid AIR').digest() + b'invalid AIR')
                retry = subprocess.run([str(binary), str(Path(temporary) / 'cache'), 'warm'],
                    env=dict(os.environ, LIMEN_KK_CACHE_LOG='1'), capture_output=True, text=True, check=True)
                self.assertIn('calls=1:hits=0:misses=1:rejected=1', retry.stdout)
                self.assertIn('values=16:pixels=16', retry.stdout)

            for name, flags, expected in (
                ('rebuilt', ['-DLIMEN_TEST_DRIVER_NAMESPACE=1'], 'calls=0:hits=1:misses=0:rejected=0'),
                ('codegen', ['-DLIMEN_KK_CODEGEN_ID=' + 'a' * 64], 'calls=1:hits=0:misses=1:rejected=0'),
                ('os-build', ['-DLIMEN_TEST_OS_BUILD=1'], 'calls=1:hits=0:misses=1:rejected=0')):
                changed_binary = Path(temporary) / name
                subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', *flags,
                                '-I', str(ROOT / 'tools'), str(ROOT / 'tools/tests/metal4_persistent_cache.m'),
                                '-framework', 'Metal', '-framework', 'Foundation', '-o', str(changed_binary)], check=True)
                subprocess.run(['codesign', '--force', '--timestamp=none', '-s', '-', str(changed_binary)], check=True,
                               capture_output=True)
                self.assertNotEqual(hashlib.sha256(binary.read_bytes()).digest(),
                                    hashlib.sha256(changed_binary.read_bytes()).digest())
                changed_driver = subprocess.run([str(changed_binary), str(Path(temporary) / 'cache'),
                                                'cold' if name == 'os-build' else 'warm'],
                    env=dict(os.environ, MTL_DEBUG_LAYER='1', LIMEN_KK_CACHE_LOG='1'),
                    capture_output=True, text=True, timeout=60)
                self.assertEqual(changed_driver.returncode, 0, name + changed_driver.stderr)
                self.assertIn(expected, changed_driver.stdout, name)
                self.assertIn('values=16:pixels=16', changed_driver.stdout)
