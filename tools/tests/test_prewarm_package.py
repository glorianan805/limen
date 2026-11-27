"""Admission of a built prewarm component; no compiler/Docker/GPU is invoked.

Set LIMEN_PREWARM_TEST_PACKAGE to a freshly built package. Each case copies only
its small stage, metadata and recipe into a temporary disposable directory.
"""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import importlib.util
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tools'))
import build_prewarm_guest as builder
sys.path.pop(0)


@unittest.skipUnless(os.environ.get('LIMEN_PREWARM_TEST_PACKAGE'), 'explicit built prewarm package required')
class PrewarmPackageTests(unittest.TestCase):
    def setUp(self):
        original = Path(os.environ['LIMEN_PREWARM_TEST_PACKAGE']).resolve()
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.package = Path(self.temp.name) / 'package'
        self.package.mkdir()
        for name in ('stage', 'recipe'):
            shutil.copytree(original / name, self.package / name)
        shutil.copyfile(original / 'build.json', self.package / 'build.json')
        self.install = self.package / 'stage/opt/limen/steam-compat'

    def validate(self):
        with mock.patch.object(subprocess, 'run', side_effect=AssertionError('validation ran a process')), \
             mock.patch.object(subprocess, 'check_output', side_effect=AssertionError('validation ran a process')):
            return builder.validate_package(self.package)

    def test_current_package_admitted_without_subprocesses(self):
        self.assertTrue(self.validate()['valid'])

    def test_bad_pin_compiled_or_default_state_rejected(self):
        path = self.package / 'build.json'
        original = json.loads(path.read_text())
        for change in ({'fossilize_revision': 'old'}, {'registry_sha256': 'old'},
                       {'compiled': False}, {'compiled': 1}, {'capture_default': 'on'},
                       {'completion_schema': True}, {'unix_abi': 'x86_64-linux-gnu'},
                       {'capture_modes': ['pid']}, {'launch_control': 'old'},
                       {'launch_max_devices': 9}, {'launch_max_profile_bytes_per_device': 1048577}):
            with self.subTest(change=change):
                path.write_text(json.dumps(original | change))
                with self.assertRaisesRegex(ValueError, 'pinned prewarm contract'):
                    self.validate()

    def test_missing_binary_or_wrong_architecture_rejected(self):
        path = self.install / 'limen-fossilize-replay-exact'
        data = path.read_bytes()
        path.unlink()
        with self.assertRaisesRegex(ValueError, 'missing'):
            self.validate()
        changed = bytearray(data)
        changed[18:20] = (62).to_bytes(2, 'little')
        path.write_bytes(changed)
        path.chmod(0o755)
        with self.assertRaisesRegex(ValueError, 'not native AArch64'):
            self.validate()

    def test_stale_recipe_rejected(self):
        path = self.package / 'recipe/tools/msc_runtime_profile.hpp.in'
        with path.open('a') as stream:
            stream.write('\n// stale compiled profile mapping\n')
        with self.assertRaisesRegex(ValueError, 'stale recipe input'):
            self.validate()

    def test_manifest_escape_or_implicit_enablement_rejected(self):
        path = self.install / 'prewarm/layers/VkLayer_LIMEN_device_fossilize.json'
        original = json.loads(path.read_text())
        for change in ({'library_path': '../../unrelated.so'}, {'enable_environment': {'FOSSILIZE':'1'}}):
            value = dict(original, layer=original['layer'] | change)
            path.write_text(json.dumps(value))
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, 'private explicit layer'):
                self.validate()

    def test_symlink_or_unexpected_cpu_layer_rejected(self):
        path = self.install / 'prewarm/layers/liblimen_msc_device_capture.so'
        outside = self.package / 'outside.so'
        path.rename(outside)
        path.symlink_to(outside)
        with self.assertRaisesRegex(ValueError, 'symlink'):
            self.validate()
        path.unlink()
        outside.rename(path)
        (path.parent / 'libcapture-cpu.so').write_bytes(b'not for distribution')
        with self.assertRaisesRegex(ValueError, 'unexpected or missing staged'):
            self.validate()

    def test_lock_or_staged_metadata_drift_rejected(self):
        path = self.install / 'prewarm/build.lock'
        path.write_text(path.read_text().replace('capture_default=off', 'capture_default=on'))
        with self.assertRaisesRegex(ValueError, 'build.lock'):
            self.validate()



class PrewarmRuntimeCopyTests(unittest.TestCase):
    def test_actual_runtime_copy_resolves_both_cache_helper_contexts(self):
        # Admission is covered above. This fixture exercises the real staging
        # block and helper resolution without executing a compiler or binary.
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary).resolve()
            source = base / 'admitted'
            layers = source / 'prewarm/layers'
            layers.mkdir(parents=True)
            binary = source / 'limen-fossilize-replay-exact'
            binary.write_bytes(b'CPU staging fixture; never executed\n')
            binary.chmod(0o755)
            for name in ('build.lock', 'build.json', 'LICENSE.Fossilize'):
                (source / 'prewarm' / name).write_text('staging fixture\n')
            for name in ('liblimen_msc_device_capture.so', 'libVkLayer_fossilize.so'):
                (layers / name).write_bytes(b'CPU staging fixture; never loaded\n')
            for name, manifest in builder.recording.layer_manifests().items():
                (layers / name).write_text(json.dumps(manifest))

            stage = base / 'runtime'
            contexts = [stage / 'usr/local/bin', stage / 'opt/limen/steam-compat']
            for context in contexts:
                context.mkdir(parents=True)
            script = (ROOT / 'scripts/build-runtime-guest').read_text()
            start = script.index('# Copy only the admitted private component,')
            end = script.index(
                'install -m 0644 "$venus_runtime/lib/libvulkan_virtio.so"', start)
            subprocess.run(
                ['sh', '-eu', '-c', 'prewarm_stage=$1\nstage=$2\n' + script[start:end],
                 'prewarm-runtime-copy-test', str(source), str(stage)],
                check=True, capture_output=True, text=True)

            for context in contexts:
                helper = context / 'limen-shader-cache'
                shutil.copyfile(ROOT / 'guest/runtime/limen-shader-cache', helper)
                resolve = runpy.run_path(str(helper))['exact_replayer']
                for environment in ({}, {'LIMEN_STEAM_TOOL_ROOT': str(context)}):
                    with self.subTest(helper=str(context.relative_to(stage)),
                                      explicit_root=bool(environment)):
                        selected = resolve(environment)
                        self.assertEqual(selected, context / binary.name)
                        self.assertTrue(selected.is_file())
                        self.assertFalse(selected.is_symlink())
                        self.assertTrue(os.access(selected, os.X_OK))
                        self.assertEqual(selected.read_bytes(), binary.read_bytes())


if __name__ == '__main__':
    unittest.main()
