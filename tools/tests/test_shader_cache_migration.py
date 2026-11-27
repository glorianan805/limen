"""Cold-arm recovery and translator-aware community replay, without a VM."""
from tools.guest_test_env import protect_guest_tests

protect_guest_tests()

import contextlib
import fcntl
import io
import json
import os
from pathlib import Path
import runpy
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
import zlib

HELPER = Path(__file__).resolve().parents[2] / 'guest/runtime/limen-shader-cache'
CACHE = runpy.run_path(str(HELPER))


class ShaderMigration(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.home = Path(self.temporary.name).resolve()
        self.env = dict(HOME=str(self.home), XDG_CACHE_HOME=str(self.home / 'cache'),
                        VN_LIMEN_HOST_LANE='kosmickrisp')
        self.cache = CACHE['root'](self.env)
        self.target = self.cache / 'steam-570/kosmickrisp'

    def arm(self, fast=1, title='steam-570', lane='kosmickrisp'):
        return self.home / f'cache/limen-compile-arms/fast-{fast}-draw-off-gpl-off/limen/shaders/v1' / title / lane

    def write(self, path, data):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def launch(self, **extra):
        with contextlib.redirect_stderr(io.StringIO()) as log:
            result = CACHE['environment'](self.env | extra, '570', '/dota.exe', False)
        return result, log.getvalue()

    def test_warmest_component_is_copied_whole_and_other_title_lane_ignored(self):
        self.write(self.arm(0) / 'dxvk/small', b'small')
        source = self.write(self.arm(1) / 'dxvk/warm', b'warm' * 100)
        self.write(self.arm(0) / 'mesa/key', b'mesa')
        self.write(self.arm(1, lane='moltenvk') / 'dxvk/wrong', b'wrong' * 1000)
        self.write(self.arm(1, title='steam-42') / 'dxvk/wrong', b'wrong' * 1000)
        prefix = self.write(self.home / 'prefix/drive_c/save', b'player-save')
        _, log = self.launch()
        self.assertEqual((self.target / 'dxvk/warm').read_bytes(), source.read_bytes())
        self.assertFalse((self.target / 'dxvk/small').exists())
        self.assertFalse((self.target / 'dxvk/wrong').exists())
        self.assertEqual((self.target / 'mesa/key').read_bytes(), b'mesa')
        self.assertEqual(prefix.read_bytes(), b'player-save')
        self.assertIn('component=dxvk:bytes=400', log)
        self.assertEqual(source.read_bytes(), b'warm' * 100)

    def test_existing_cache_is_preserved_when_warmer_arm_wins_and_sets_never_mix(self):
        self.write(self.target / 'dxvk/current', b'keep')
        self.write(self.arm() / 'dxvk/new', b'new' * 100)
        self.write(self.arm() / 'recordings/capture-one/manifest.json', b'old')
        self.write(self.target / 'recordings/capture-one/manifest.json', b'current')
        self.write(self.arm() / 'recordings/capture-two/manifest.json', b'independent')
        self.write(self.arm() / 'recordings/capture-two/recording.foz', b'complete')
        self.launch()
        self.assertEqual((self.target / 'dxvk/new').read_bytes(), b'new' * 100)
        preserved, = (self.target / 'legacy-preserved').glob('dxvk-*')
        self.assertEqual((preserved / 'current').read_bytes(), b'keep')
        self.assertEqual((self.target / 'recordings/capture-one/manifest.json').read_bytes(), b'current')
        self.assertEqual((self.target / 'recordings/capture-two/recording.foz').read_bytes(), b'complete')

    def test_compatible_dxvk_build_beats_a_larger_incompatible_build(self):
        library = self.write(self.home / 'd3d11.dll', b'PE\0v3-current\0tail')
        for fast, version, size in [(0, b'v3-old', 10000), (1, b'v3-current', 100)]:
            self.write(self.arm(fast) / 'dxvk/game.dxvk.lut', b'DXVK' + struct.pack('<H', len(version)) + version)
            self.write(self.arm(fast) / 'dxvk/game.dxvk.bin', b'x' * size)
        with mock.patch.dict(CACHE['dxvk_cache_compatible'].__globals__, DXVK_LIBRARIES=[library]):
            _, log = self.launch()
        self.assertEqual((self.target / 'dxvk/game.dxvk.bin').stat().st_size, 100)
        self.assertIn('skipped=DXVK-version-mismatch', log)

    def test_measurement_and_disabled_cache_do_not_import(self):
        self.write(self.arm() / 'mesa/key', b'warm')
        for extra in [dict(LIMEN_COMPILE_CACHE_ISOLATED='1'), dict(MESA_SHADER_CACHE_DISABLE='true'),
                      dict(MESA_SHADER_CACHE_DIR='/run/diagnostic')]:
            self.launch(**extra)
            self.assertFalse((self.target / 'mesa/key').exists())

    def test_measurement_capture_collection_keeps_its_own_root(self):
        measurement = self.home / 'cache/limen-measurement-arms/fast-1-draw-off-gpl-off'
        (measurement / 'limen/shader-captures/v1').mkdir(parents=True)
        collect = mock.Mock()
        with mock.patch.dict(CACHE['recover_capture_stores'].__globals__, reconcile_capture_queue=collect):
            CACHE['recover_capture_stores'](self.env)
        collect.assert_called_once()
        self.assertEqual(collect.call_args.args[0]['XDG_CACHE_HOME'], str(measurement))

    def test_active_source_defers_then_retries(self):
        self.write(self.arm() / 'mesa/key', b'warm')
        with (self.arm() / '.lease').open('a') as lease:
            fcntl.flock(lease, fcntl.LOCK_SH)
            _, log = self.launch()
            self.assertIn('deferred=active-source', log)
            self.assertFalse((self.target / '.legacy-arms-v1').exists())
        self.launch()
        self.assertEqual((self.target / 'mesa/key').read_bytes(), b'warm')

    def test_active_destination_defers(self):
        self.write(self.arm() / 'mesa/key', b'warm')
        self.target.mkdir(parents=True)
        with (self.target / '.lease').open('a') as lease:
            fcntl.flock(lease, fcntl.LOCK_SH)
            _, log = self.launch()
        self.assertIn('deferred=active-destination', log)
        self.assertFalse((self.target / 'mesa/key').exists())

    def test_deferred_retry_does_not_archive_an_equal_already_seeded_component(self):
        self.write(self.arm(0) / 'dxvk/key', b'warm')
        self.write(self.arm(1) / 'mesa/key', b'busy')
        with (self.arm(1) / '.lease').open('a') as lease:
            fcntl.flock(lease, fcntl.LOCK_SH)
            self.launch()
            self.launch()
        self.launch()
        self.assertFalse((self.target / 'legacy-preserved').exists())
        self.assertEqual((self.target / 'dxvk/key').read_bytes(), b'warm')

    def test_symlink_cannot_import_outside_data(self):
        outside = self.write(self.home / 'outside/key', b'secret')
        self.arm().mkdir(parents=True)
        (self.arm() / 'mesa').symlink_to(outside.parent, target_is_directory=True)
        _, log = self.launch()
        self.assertIn('refuses symlinks', log)
        self.assertFalse((self.target / 'mesa/key').exists())

    def test_recording_destination_symlink_cannot_write_outside_cache(self):
        self.write(self.arm() / 'recordings/capture-one/recording.foz', b'corpus')
        outside = self.home / 'player-state'
        outside.mkdir()
        self.target.mkdir(parents=True)
        (self.target / 'recordings').symlink_to(outside, target_is_directory=True)
        _, log = self.launch()
        self.assertIn('destination is a symlink', log)
        self.assertEqual(list(outside.iterdir()), [])

    def test_failed_copy_never_publishes_partial_cache_and_retries(self):
        self.write(self.arm() / 'mesa/key', b'warm')
        original = CACHE['publish_cache_tree'].__globals__['stable_copy']

        def failed(source, target):
            target.write_bytes(b'partial')
            raise OSError('disk-full fixture')

        with mock.patch.dict(CACHE['publish_cache_tree'].__globals__, stable_copy=failed):
            _, log = self.launch()
        self.assertIn('disk-full fixture', log)
        self.assertFalse((self.target / '.legacy-arms-v1').exists())
        self.assertFalse((self.target / 'mesa/key').exists())
        self.assertIs(CACHE['publish_cache_tree'].__globals__['stable_copy'], original)
        self.launch()
        self.assertEqual((self.target / 'mesa/key').read_bytes(), b'warm')


class CommunityReplay(unittest.TestCase):
    setUp = ShaderMigration.setUp
    arm = ShaderMigration.arm
    write = ShaderMigration.write
    def receipt(self, apis='d3d11', old_arm=False):
        self.env.update(STEAM_COMPAT_APP_ID='570', LIMEN_API_D3D11_PROFILE='dxvk-kosmickrisp',
                        LIMEN_API_D3D12_PROFILE='vkd3d-proton-kosmickrisp')
        root = self.arm().parent.parent if old_arm else self.cache
        self.write(root / 'routes/steam-570.json', json.dumps(dict(
            policy=CACHE['policy'](self.env), apis=apis)).encode())

    def database(self, engines, compressed=False):
        data = bytearray(b'\x81FOSSILIZEDB\0\0\0\x06')
        for i, engine in enumerate(engines):
            raw = json.dumps(dict(applicationInfo=dict(engineName=engine))).encode()
            payload = zlib.compress(raw) if compressed else raw
            data += f'{0:024x}{i:016x}'.encode() + struct.pack(
                '<IIII', len(payload), 2 if compressed else 1, zlib.crc32(payload), len(raw)) + payload
        return self.write(self.home / 'steam_pipeline_cache.foz', data)

    def selected(self, database):
        with contextlib.redirect_stderr(io.StringIO()):
            return CACHE['filter_community_replay']([str(database)], self.env)

    def test_mismatch_is_skipped_only_for_saved_d3d_route(self):
        database = self.database(['Source2'], compressed=True)
        self.assertEqual(self.selected(database), [str(database)])
        self.receipt()
        self.assertEqual(self.selected(database), [])
        self.receipt('vulkan')
        self.assertEqual(self.selected(database), [str(database)])
        self.receipt('vulkan d3d11')
        self.assertEqual(self.selected(database), [str(database)])

    def test_matching_mixed_unknown_and_malformed_metadata_keep_replay(self):
        self.receipt()
        for engines in [['DXVK'], ['DXVK', 'Source2'], [None]]:
            database = self.database(engines)
            self.assertEqual(self.selected(database), [str(database)])
        self.assertEqual(self.selected(self.database(['Source2', ''])), [])
        database.write_bytes(b'bad')
        self.assertEqual(self.selected(database), [str(database)])
        database = self.database(['Source2'], compressed=True)
        database.write_bytes(database.read_bytes()[:-1])
        self.assertEqual(self.selected(database), [str(database)])

    def test_vkd3d_engine_and_old_arm_receipt(self):
        self.receipt('d3d12', old_arm=True)
        self.assertEqual(CACHE['replay_apis'](self.env, '570'), 'd3d12')
        self.assertEqual(self.selected(self.database(['vkd3d'])), [str(self.home / 'steam_pipeline_cache.foz')])
        self.assertEqual(self.selected(self.database(['Source2'])), [])

    def test_real_replay_returns_without_exec_and_preserves_recorded_job(self):
        self.receipt()
        database = self.database(['Source2'])
        replayer = self.write(self.home / 'replayer', ('#!' + sys.executable +
            '\nimport json,sys\nprint(json.dumps(sys.argv[1:]))\n').encode())
        replayer.chmod(0o755)
        args = [sys.executable, '-I', str(HELPER), 'replay', str(replayer), str(database)]
        result = subprocess.run(args, env=self.env, capture_output=True, text=True)
        self.assertEqual((result.returncode, result.stdout), (0, ''), result.stderr)
        self.assertIn('pipelines-created=0:compiled=0', result.stderr)
        own = self.write(self.home / 'recorded.foz', b'private input stays untouched')
        result = subprocess.run([*args, str(own), '--control-fd', '17'], env=self.env,
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)[:3], [str(own), '--control-fd', '17'])


if __name__ == '__main__':
    unittest.main()
