"""Per-device retention and exact-replayer dispatch; all fixtures are CPU-only.

The small executable here is a parser-boundary double. The actual C++ parser
and real production --limen-profile-check are exercised by the native tests.
"""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import contextlib
import copy
import io
import json
import os
from pathlib import Path
import runpy
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
HELPER = ROOT / 'guest/runtime/limen-shader-cache'
CACHE = runpy.run_path(str(HELPER))


class DeviceRecordingTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.home = Path(self.temp.name)
        self.tool = self.home / 'tool'
        self.tool.mkdir()
        self.native = self.tool / 'limen-fossilize-replay-exact'
        self.native.write_text('#!' + sys.executable + '\n' +
            'import json,os,sys\n' +
            'assert sys.argv[1:] == ["--limen-profile-check"]\n' +
            'p=json.load(open(os.environ["LIMEN_FOSSILIZE_DEVICE_PROFILE"]))\n' +
            'if p.get("synthetic") is not False or p.get("complete") is not True: sys.exit(1)\n' +
            'print(json.dumps(dict(schema=1,validated=True,registry_sha256=p["registry_sha256"],' +
            'session=p["session"],capture_process=p["process"],application=p["application"])))\n')
        self.native.chmod(0o755)
        self.result = self.home / 'dispatch.jsonl'
        (self.tool / 'limen-steam-policy').write_text(
            'import os,sys,json\n' +
            'with open(os.environ["RESULT"],"a") as out: out.write(json.dumps(dict(' +
            'args=sys.argv[1:],profile=os.environ.get("LIMEN_FOSSILIZE_DEVICE_PROFILE"),' +
            'capture=[k for k in os.environ if k.startswith("LIMEN_FOSSILIZE_CAPTURE_")]))+"\\n")\n')
        self.env = dict(HOME=str(self.home), VN_LIMEN_HOST_LANE='kosmickrisp',
                        LIMEN_VULKAN_LANE='kosmickrisp', LIMEN_STEAM_TOOL_ROOT=str(self.tool),
                        STEAM_COMPAT_CLIENT_INSTALL_PATH=str(self.home / 'Steam'),
                        LIMEN_SHADER_PRECOMPILE='recorded', RESULT=str(self.result))
        self.source = self.home / 'device-123-1'
        self.source.mkdir()
        self.profile = dict(synthetic=False, complete=True, process=dict(pid=123),
                            registry_sha256=CACHE['FOSSILIZE_CAPTURE_REGISTRY'],
                            session='test-fixture', application=dict(name='fixture.exe'))
        (self.source / 'profile.json').write_text(json.dumps(self.profile))
        payload = b'{}'
        (self.source / 'recording.foz').write_bytes(
            b'\x81FOSSILIZEDB\0\0\0\x06' + b'0' * 39 + b'1'
            + struct.pack('<4I', len(payload), 1, 0, len(payload)) + payload)
        self.receipt = dict(schema=1, origin='limen-fossilize-device-capture-v1',
                            source_revision=CACHE['FOSSILIZE_CAPTURE_REVISION'],
                            association='successful-vkCreateDevice', closed=True,
                            profile='profile.json', database='recording.foz',
                            coverage='unverified', device_token='device-123-1', pid=123,
                            profile_bytes=(self.source / 'profile.json').stat().st_size,
                            database_bytes=(self.source / 'recording.foz').stat().st_size,
                            database_entries=1)
        self.write_receipt()
        self.stderr = io.StringIO()
        self.redirect = contextlib.redirect_stderr(self.stderr)
        self.redirect.__enter__()
        self.addCleanup(self.redirect.__exit__, None, None, None)

    def write_receipt(self):
        (self.source / 'complete.json').write_text(json.dumps(self.receipt))

    def imported(self):
        return CACHE['import_device_recording']('42', 'kosmickrisp', self.source, self.env)

    def assert_unpublished(self):
        store = CACHE['recording_namespace'](self.env, '42') / 'recordings'
        self.assertEqual(list(store.iterdir()) if store.exists() else [], [])

    def test_real_cli_retains_binding_and_routes_exact_without_steam_replayer(self):
        result = subprocess.run([sys.executable, '-I', str(HELPER), 'import-device',
                                 '42', 'kosmickrisp', str(self.source)],
                                env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        destination = Path(result.stdout.strip())
        self.assertEqual(json.loads((destination / 'complete.json').read_text()), self.receipt)
        self.assertEqual(json.loads((destination / 'manifest.json').read_text())['schema_version'], 2)
        shutil.rmtree(self.source)
        self.env.update(LIMEN_FOSSILIZE_DEVICE_PROFILE='/stale/profile',
                        LIMEN_FOSSILIZE_CAPTURE_PID='123', LIMEN_FOSSILIZE_CAPTURE_APPLICATION='fixture.exe')
        CACHE['precompile']('42', self.env)
        dispatch = json.loads(self.result.read_text())
        self.assertEqual(dispatch['args'],
                         ['replay', '42', str(self.native), str(destination / 'recording.foz')])
        self.assertEqual(dispatch['profile'], str(destination / 'profile.json'))
        self.assertEqual(dispatch['capture'], [])
        self.assertIn('association=successful-vkCreateDevice:exact-profile-requested=1', self.stderr.getvalue())
        self.assertIn('metal-pso-coverage=unverified', self.stderr.getvalue())

    def test_missing_or_non_executable_exact_binary_never_falls_back(self):
        self.native.chmod(0o644)
        with self.assertRaisesRegex(ValueError, 'not executable'):
            self.imported()
        self.native.unlink()
        with self.assertRaisesRegex(ValueError, 'exact-profile replayer is unavailable'):
            self.imported()
        self.assert_unpublished()

    def test_bound_set_requires_exact_binary_again_at_replay(self):
        self.imported()
        self.native.unlink()
        with self.assertRaisesRegex(ValueError, 'exact-profile replayer is unavailable'):
            CACHE['precompile']('42', self.env)
        self.assertFalse(self.result.exists())

    def test_bound_sets_use_separate_profiles_and_replay_processes(self):
        first = self.imported()
        self.receipt['device_token'] = 'device-124-2'
        self.receipt['pid'] = 124
        self.profile['process']['pid'] = 124
        (self.source / 'profile.json').write_text(json.dumps(self.profile))
        self.write_receipt()
        second = self.imported()
        CACHE['precompile']('42', self.env)
        runs = [json.loads(line) for line in self.result.read_text().splitlines()]
        self.assertEqual({row['profile'] for row in runs},
                         {str(first / 'profile.json'), str(second / 'profile.json')})
        self.assertEqual(len(runs), 2)
        self.assertTrue(all(len(row['args']) == 4 for row in runs))

    def test_unclosed_failed_unknown_and_path_redirect_receipts_rejected(self):
        original = copy.deepcopy(self.receipt)
        changes = [dict(closed=False), dict(closed=1), dict(schema=True),
                   dict(source_revision='old'), dict(association='first-device'),
                   dict(profile='../profile.json'), dict(database='/elsewhere'),
                   dict(coverage='complete'), dict(pid=True), dict(pid=0),
                   dict(device_token='device-999-1'), dict(database_entries=0),
                   dict(database_bytes=513 * 1024**2), dict(extra=1)]
        for changeset in changes:
            with self.subTest(changeset=changeset):
                self.receipt = original | changeset
                self.write_receipt()
                with self.assertRaises(ValueError):
                    self.imported()
                self.assert_unpublished()

    def test_missing_completion_duplicate_nonfinite_deep_oversized_receipts_rejected(self):
        marker = self.source / 'complete.json'
        marker.unlink()
        with self.assertRaises(OSError):
            self.imported()
        valid = json.dumps(self.receipt)
        cases = [valid[:-1] + ',"pid":123}', '{"pid":NaN}',
                 '{"deep":' + '[' * 1200 + '0' + ']' * 1200 + '}',
                 ' ' * 16385, '[]', '{"bad":"\\ud800"}']
        for data in cases:
            with self.subTest(size=len(data)):
                marker.write_text(data)
                with self.assertRaises(ValueError):
                    self.imported()
                self.assert_unpublished()

    def test_profile_process_mismatch_and_synthetic_rejected_before_publish(self):
        for changes in [dict(process=dict(pid=124)), dict(synthetic=True)]:
            (self.source / 'profile.json').write_text(json.dumps(self.profile | changes))
            self.receipt['profile_bytes'] = (self.source / 'profile.json').stat().st_size
            self.write_receipt()
            with self.assertRaises((ValueError, subprocess.CalledProcessError)):
                self.imported()
            self.assert_unpublished()

    def test_symlinks_and_wrong_counts_rejected(self):
        for name in ('complete.json', 'profile.json', 'recording.foz'):
            path = self.source / name
            outside = self.home / ('outside-' + name)
            path.rename(outside)
            path.symlink_to(outside)
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.imported()
            path.unlink()
            outside.rename(path)
        for field in ('profile_bytes', 'database_bytes', 'database_entries'):
            self.receipt[field] += 1
            self.write_receipt()
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.imported()
            self.receipt[field] -= 1
        self.assert_unpublished()

    def test_truncated_duplicate_and_nonprivate_database_entries_rejected(self):
        path = self.source / 'recording.foz'
        valid = path.read_bytes()
        cases = [valid[:-1], valid + valid[16:], valid[:16],
                 valid[:56] + struct.pack('<4I', 2, 2, 0, 2) + b'{}',
                 valid[:56] + struct.pack('<4I', 2, 1, 1, 2) + b'{}',
                 valid[:16] + b'f' * 24 + valid[40:]]
        for data in cases:
            with self.subTest(size=len(data)):
                path.write_bytes(data)
                self.receipt['database_bytes'] = len(data)
                self.write_receipt()
                with self.assertRaises(ValueError):
                    self.imported()
                self.assert_unpublished()

    def test_retained_receipt_or_profile_corruption_stops_precompile(self):
        destination = self.imported()
        path = destination / 'profile.json'
        path.write_text(path.read_text().replace('123', '999'))
        with self.assertRaisesRegex(ValueError, 'profile/process mismatch'):
            CACHE['precompile']('42', self.env)
        self.assertFalse(self.result.exists())

    def test_title_lane_and_manifest_scope(self):
        destination = self.imported()
        self.assertEqual(CACHE['retained_recordings']('43', self.env, 'recorded'), ([], 0, 0))
        self.assertEqual(CACHE['retained_recordings']('42', self.env | {'VN_LIMEN_HOST_LANE':'moltenvk'},
                                                    'recorded'), ([], 0, 0))
        path = destination / 'manifest.json'
        manifest = json.loads(path.read_text())
        manifest['association'] = 'same-application-hash'
        path.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(ValueError, 'invalid device recording manifest'):
            CACHE['precompile']('42', self.env)

    def test_bounded_copy_stops_on_growth_or_budget_without_publishing(self):
        with self.assertRaisesRegex(ValueError, 'size limit'):
            CACHE['stable_copy'](self.source / 'recording.foz', self.home / 'copy', maximum=16)
        original = CACHE['import_device_recording'].__globals__['stable_copy']
        def growing(source, destination, maximum=None):
            result = original(source, destination, maximum)
            if source.name == 'complete.json':
                with (self.source / 'recording.foz').open('ab') as stream:
                    stream.write(b'grew')
            return result
        with mock.patch.dict(CACHE['import_device_recording'].__globals__, stable_copy=growing):
            with self.assertRaises(ValueError):
                self.imported()
        self.assert_unpublished()


if __name__ == '__main__':
    unittest.main()
