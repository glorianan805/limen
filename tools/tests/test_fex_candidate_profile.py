"""Candidate guards must reject unsafe requests before building or staging."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import importlib.util
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location('fex_cache_check', ROOT / 'guest/fex-qualification/cache-check.py')
cache_check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cache_check)


class CandidateGuards(unittest.TestCase):
    def run_guard(self, script, variables):
        result = subprocess.run([str(ROOT / 'scripts' / script)], cwd=ROOT,
                                env=os.environ | variables, capture_output=True, text=True, timeout=10)
        self.assertNotEqual(result.returncode, 0)
        return result.stdout + result.stderr

    def test_unknown_component_profiles_fail_before_checkout(self):
        for script, variable in [('build-proton-guest', 'LIMEN_PROTON_PROFILE'),
                                 ('build-fex-guest', 'LIMEN_FEX_PROFILE')]:
            self.assertIn('unknown', self.run_guard(script, {variable: 'invalid'}))

    def test_candidate_requires_its_own_image_root(self):
        self.assertIn('fresh LIMEN_RUNTIME_OUTPUT_ROOT', self.run_guard(
            'build-runtime-guest', {'LIMEN_RUNTIME_GUEST_VARIANT': 'fex-2610-candidate',
                                    'LIMEN_RUNTIME_OUTPUT_ROOT': '', 'LIMEN_RUNTIME_DESKTOP_ZINK': '0'}))

    def test_existing_candidate_disk_cannot_be_overwritten(self):
        results = ROOT / 'build/results'
        results.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='fex-profile-test-', dir=results) as directory:
            root = Path(directory)
            (root / 'guest').mkdir()
            disk = root / 'guest/runtime-dev.ext4'
            disk.write_bytes(b'guard sentinel, not a filesystem')
            self.assertIn('refusing to overwrite', self.run_guard('build-runtime-guest', {
                'LIMEN_RUNTIME_GUEST_VARIANT': 'fex-2610-candidate',
                'LIMEN_RUNTIME_OUTPUT_ROOT': str(root), 'LIMEN_RUNTIME_DESKTOP_ZINK': '0'}))
            self.assertEqual(disk.read_bytes(), b'guard sentinel, not a filesystem')

    def test_correctness_launcher_rejects_external_paths_before_launch(self):
        result = subprocess.run(['python3', str(ROOT / 'guest/fex-qualification/launch-check.py'),
                                 '--candidate', '/tmp/not-a-candidate.ext4',
                                 '--game', str(ROOT / 'build/results/missing-game'),
                                 '--results', str(ROOT / 'build/results/missing-run'),
                                 '--tso', 'software'], cwd=ROOT, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 2)
        self.assertIn('must be owned paths under build/results', result.stderr)

    def test_partial_index_record_is_not_reported_as_a_key(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'fixture.foz'
            record = b'a' * 32 + b'\x00' * 8 + struct.pack('<IIII', 28, 1, 0, 28) + struct.pack('<QIQQ', 123, 4, 0, 72)
            path.write_bytes(b'\x00' * 16 + record + record[:-1])
            self.assertEqual(cache_check.index_keys(path), {123})
            keys, tail = cache_check.entries(path)
            self.assertEqual(len(keys), 1)
            self.assertEqual(tail, len(record) - 1)

    def test_metadata_key_is_valid_and_malformed_key_stops_parsing(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'fixture.foz'
            record = b'\xff' * 40 + struct.pack('<IIII', 28, 1, 0, 28) + struct.pack('<QIQQ', 123, 4, 0, 72)
            malformed = b'z' * 40 + record[40:]
            path.write_bytes(b'\x00' * 16 + record + malformed + record)
            self.assertEqual(cache_check.index_keys(path), {123})
            keys, tail = cache_check.entries(path)
            self.assertEqual(len(keys), 1)
            self.assertEqual(tail, len(malformed) + len(record))


if __name__ == '__main__':
    unittest.main()
