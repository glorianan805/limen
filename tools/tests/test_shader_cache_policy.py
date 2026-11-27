"""Shared replay/game policy, persistence, eviction and real exec inheritance."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import contextlib
import fcntl
import io
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import struct
import sys
import tempfile
import time
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
HELPER = ROOT / 'guest/runtime/limen-shader-cache'
CACHE = runpy.run_path(str(HELPER))


def finished_replay(*_args, **_kwargs):
    """A replay process that has already exited successfully."""
    return mock.Mock(pid=0, wait=mock.Mock(return_value=0))


class ShaderCacheTests(unittest.TestCase):
    def test_recording_identity_rejects_paths_and_preserves_portable_cache_location(self):
        with tempfile.TemporaryDirectory() as home:
            env = self.env(home)
            program = str(Path(home) / 'Portable/App.exe')
            title = CACHE['launch_identity']('', program)
            self.assertRegex(title, '^exe-[0-9a-f]{64}$')
            game = CACHE['environment'](env, '', program, False)
            replay = CACHE['environment'](env, title, '/different/replayer', True)
            self.assertEqual(game['LIMEN_SHADER_CACHE_ROOT'], replay['LIMEN_SHADER_CACHE_ROOT'])
            self.assertEqual(str(CACHE['recording_namespace'](env, title)), game['LIMEN_SHADER_CACHE_ROOT'])
            for invalid in ['../App.exe', 'exe-' + 'A' * 64, 'exe-' + 'a' * 63,
                            '0', '042', '4294967296', '/tmp/App.exe']:
                with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                    CACHE['recording_namespace'](env, invalid)

    def test_real_portable_replay_keeps_app_settings_and_cache_arm(self):
        self.portable_replay_case(False)

    def test_exact_portable_replay_orders_creates_after_app_on_policy(self):
        actual = self.portable_replay_case(True, exact=True)
        self.assertEqual(actual['create'], 'sync')
        self.assertEqual(actual['prewarm'], '2')

    def test_background_replay_does_not_join_the_launch_replay_lock(self):
        self.portable_replay_case(True, exact=True, prepared=True)
        result=self.portable_replay_case(True, exact=True, prepared='4')
        cpus=len(os.sched_getaffinity(0)) if hasattr(os,'sched_getaffinity') else os.cpu_count()
        self.assertEqual(result['threads'],min(cpus,4))

    def portable_replay_case(self, faster, exact=False, prepared=False):
        from tools.tests import test_title_routes as routes
        with tempfile.TemporaryDirectory() as home:
            root = Path(home)
            tool = root / 'tool'
            tool.mkdir()
            for name in ('limen-shader-cache', 'limen-game-diagnostics', 'limen-title-routes'):
                shutil.copyfile(ROOT / 'guest/runtime' / name, tool / name)
            (tool / 'graphics-profile-env').write_text('export VN_LIMEN_HOST_LANE=kosmickrisp\n')
            cmdline = root / 'cmdline'
            cmdline.write_text('limen.vulkan_lane=kosmickrisp')
            title = CACHE['launch_identity']('', str(root / 'Portable/App.exe'))
            profiles = dict.fromkeys(routes.MODULE['KEYS'], '')
            profiles['LIMEN_API_D3D11_PROFILE'] = 'dxvk-kosmickrisp'
            snapshot = routes.snapshot_v3(profiles)
            snapshot['compilation_defaults'] = dict(faster_shader_preparation=True)
            snapshot['titles'] = routes.snapshot_v3(profiles, {title: dict(
                profiles=profiles, faster_shader_preparation=faster)})['titles']
            policy = root / 'routes.json'
            policy.write_text(json.dumps(snapshot))
            outer = self.env(home) | dict(PATH=os.environ['PATH'],
                LIMEN_STEAM_TOOL_ROOT=str(tool), XDG_CACHE_HOME=home,
                LIMEN_COMPILE_CACHE_BASE=home)
            if exact:
                # The outer precompile request sets sync before app settings.
                # The final replay entry must restore it after those settings.
                outer.update(VN_LIMEN_PIPELINE_CREATE='sync', LIMEN_FOSSILIZE_PREWARM='1')
            with mock.patch.dict(os.environ, outer):
                selected = routes.MODULE['selection'](policy, title)
            outer.update(selected)
            expected = CACHE['environment'](outer, title, str(root/'Portable/App.exe'), False)
            outer.update(expected)
            if prepared:
                outer['LIMEN_PREPARED_SHADER_THREADS']='1' if prepared is True else prepared
            # Execute the actual shell/cache replay path, stopping before Wine.
            source = (ROOT / 'guest/runtime/proton-run').read_text()
            source = source[:source.index('# A crashing game')]
            source = source.replace('/proc/cmdline', str(cmdline)).replace(
                '/mnt/mac/Shared/LimenSettings/graphics-title-routes.json', str(policy))
            launcher = tool / 'proton-run'
            launcher.write_text(source)
            replayer = tool / 'native-replayer'
            replayer.write_text('#!' + sys.executable + '\nimport os,json,sys\n'
                'print(json.dumps(dict(cache=os.environ["LIMEN_SHADER_CACHE_ROOT"],'
                'threads=int(sys.argv[sys.argv.index("--num-threads")+1]),'
                'faster=os.environ["LIMEN_FASTER_SHADER_PREPARATION"],'
                'create=os.environ.get("VN_LIMEN_PIPELINE_CREATE"),'
                'prewarm=os.environ.get("LIMEN_FOSSILIZE_PREWARM"))))\n')
            replayer.chmod(0o755)
            with (Path(expected['LIMEN_SHADER_CACHE_ROOT'])/'.replay.lock').open('a') as launch_lock:
                if prepared:fcntl.flock(launch_lock,fcntl.LOCK_EX)
                result = subprocess.run(['sh', str(launcher), '--shader-replay', title, str(replayer)],
                                        env=outer, capture_output=True, text=True,timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            actual = json.loads(result.stdout.splitlines()[-1])
            self.assertEqual(actual['cache'], expected['LIMEN_SHADER_CACHE_ROOT'])
            self.assertEqual(actual['faster'], str(int(faster)))
            return actual

    def test_replay_recovers_only_zero_filled_record_tail_without_editing_source(self):
        magic = b'\x81FOSSILIZEDB\0\0\0\x06'
        record = b'0' * 39 + b'1' + struct.pack('<IIII', 2, 1, 0, 2) + b'{}'
        valid = magic + record
        with tempfile.TemporaryDirectory() as home:
            source = Path(home) / 'steamapprun_recorded.foz'
            env = self.env(home)
            env['LIMEN_SHADER_CACHE_ROOT'] = str(Path(home) / 'namespace')
            for suffix, recover in [(b'', False), (b'\0' * 1502, True),
                                    (b'\0' * 56 + b'bad' + b'\0' * 56, False)]:
                original = valid + suffix
                source.write_bytes(original)
                with contextlib.redirect_stderr(io.StringIO()):
                    selected = CACHE['replay_cache_input'](str(source), env)
                self.assertEqual(source.read_bytes(), original)
                self.assertEqual(selected != str(source), recover)
                if recover:
                    self.assertEqual(Path(selected).read_bytes(), valid)

    def test_replay_keeps_valid_payload_that_ends_in_zeros(self):
        magic = b'\x81FOSSILIZEDB\0\0\0\x06'
        record = b'0' * 40 + struct.pack('<IIII', 128, 1, 0, 128) + b'\0' * 128
        with tempfile.TemporaryDirectory() as home:
            source = Path(home) / 'steamapprun_recorded.foz'
            source.write_bytes(magic + record)
            self.assertEqual(CACHE['replay_cache_input'](str(source), self.env(home)), str(source))

    def test_explicit_byte_budget_has_no_512m_namespace_cliff(self):
        with tempfile.TemporaryDirectory() as home:
            env = self.env(home)
            env['LIMEN_SHADER_CACHE_BUDGET_MB'] = '32768'
            game = CACHE['environment'](env, '230410', '/game.exe', False)
            self.assertEqual(game['MESA_SHADER_CACHE_MAX_SIZE'], '32768M')
            self.assertEqual(CACHE['cache_budget'](env), 32 * 1024**3)
            self.assertEqual(CACHE['cache_budget']({}), 16 * 1024**3)
            for value in ('0', '-1', '2G', 'invalid'):
                with self.assertRaises(ValueError):
                    CACHE['cache_budget']({'LIMEN_SHADER_CACHE_BUDGET_MB': value})

    def env(self, home, lane='kosmickrisp'):
        return dict(HOME=str(home), LIMEN_VULKAN_LANE=lane,
                    VN_LIMEN_HOST_LANE=lane, LIMEN_GRAPHICS_PROFILE='composed',
                    LIMEN_API_D3D11_PROFILE='dxvk-'+lane,
                    LIMEN_DESKTOP_PROFILE='opengl-virgl', LIMEN_PROCESS_APIS='d3d11')

    def test_game_and_replay_share_persistent_backend_isolated_path(self):
        with tempfile.TemporaryDirectory() as home, contextlib.redirect_stderr(io.StringIO()) as log:
            env = self.env(home)
            game = CACHE['environment'](env, '230410', '/game.exe', False)
            marker = Path(game['MESA_SHADER_CACHE_DIR']) / 'pipeline'
            marker.write_bytes(b'cached')
            replay = CACHE['environment'](env, '230410', '/fossilize_replay', True)
            self.assertEqual(game, replay)
            self.assertEqual(marker.read_bytes(), b'cached')
            self.assertIn('previously_seen=1', log.getvalue())
            other = CACHE['environment'](self.env(home, 'moltenvk'), '230410', '/game.exe', False)
            self.assertNotEqual(game['MESA_SHADER_CACHE_DIR'], other['MESA_SHADER_CACHE_DIR'])
            self.assertNotIn('prefix', game['MESA_SHADER_CACHE_DIR'])

    def test_route_receipt_restores_imported_api_and_invalidates_on_policy_change(self):
        with tempfile.TemporaryDirectory() as home:
            env = self.env(home)
            env.update(LIMEN_API_D3D11_PROFILE='dxmt', LIMEN_PROCESS_APIS='d3d12')
            CACHE['environment'](env, '42', '/game.exe', False)
            self.assertEqual(CACHE['replay_apis'](env, '42'), 'd3d12')
            env['LIMEN_API_D3D9_PROFILE'] = 'dxvk-moltenvk'
            with self.assertRaisesRegex(ValueError, 'needs-game-route-receipt'):
                CACHE['replay_apis'](env, '42')

    def test_first_replay_requires_unambiguous_lane(self):
        with tempfile.TemporaryDirectory() as home:
            env = self.env(home)
            self.assertEqual(CACHE['replay_apis'](env, '42'), '')
            env['LIMEN_API_D3D12_PROFILE'] = 'vkd3d-proton-moltenvk'
            with self.assertRaisesRegex(ValueError, 'multiple-API-lanes'):
                CACHE['replay_apis'](env, '42')

    def test_explicit_diagnostics_keep_disabled_and_boot_local_paths(self):
        with tempfile.TemporaryDirectory() as home:
            for explicit in ({'MESA_SHADER_CACHE_DISABLE': 'true'}, {'MESA_SHADER_CACHE_DIR': '/run/test'}):
                self.assertEqual(CACHE['environment'](self.env(home) | explicit, '42', '/x', False), {})

    def test_non_vulkan_profiles_do_not_require_or_invent_a_lane(self):
        with tempfile.TemporaryDirectory() as home:
            for profile in ('dxmt', 'opengl-virgl', 'wined3d', 'opengl-software'):
                env = dict(HOME=home, LIMEN_GRAPHICS_PROFILE=profile)
                self.assertEqual(CACHE['environment'](env, '42', '/x', False), {})

    def test_steam_probe_preserves_discovery_cache_and_does_not_record_a_game_route(self):
        with tempfile.TemporaryDirectory() as home, contextlib.redirect_stderr(io.StringIO()) as log:
            directory = str(Path(home) / 'Steam/shader_cache_temp_dir_d3d11_64')
            env = self.env(home) | dict(LIMEN_STEAM_DRIVER_PROBE='1', MESA_SHADER_CACHE_DIR=directory)
            self.assertEqual(CACHE['environment'](env, '', '/Steam/bin/d3ddriverquery64.exe', False), {})
            self.assertEqual(env['MESA_SHADER_CACHE_DIR'], directory)
            self.assertFalse(CACHE['root'](env).exists())
            self.assertIn('preserve-discovery-directory', log.getvalue())

    def test_real_launcher_distinguishes_steam_probe_from_game_and_skips_probe_precompile(self):
        with tempfile.TemporaryDirectory() as home:
            tool = Path(home) / 'tool'; tool.mkdir()
            for name in ('limen-shader-cache', 'limen-game-diagnostics'):
                (tool / name).write_text((ROOT / 'guest/runtime' / name).read_text())
            (tool / 'limen-title-routes').write_text('')
            (tool / 'graphics-profile-env').write_text('export VN_LIMEN_HOST_LANE=kosmickrisp\necho PROFILE_NOTICE\n')
            cmdline = Path(home) / 'cmdline'
            cmdline.write_text('limen.vulkan_lane=kosmickrisp limen.api_profile_d3d11=dxvk-kosmickrisp')
            source = (ROOT / 'guest/runtime/proton-run').read_text()
            source = source[:source.index('# A crashing game')]
            source = source.replace('/proc/cmdline', str(cmdline)).replace(
                '/mnt/mac/Shared/LimenSettings/graphics-routes.env', str(Path(home) / 'no-live-routes'))
            source += '\npython3 - <<\'PY\'\nimport os,json\nprint(json.dumps({k:os.environ.get(k) for k in ["MESA_SHADER_CACHE_DIR", "LIMEN_STEAM_DRIVER_PROBE", "LIMEN_SHADER_CACHE_ROOT", "SteamAppId", "SteamGameId", "PROTON_LOG", "LIMEN_CRASH_DIAGNOSTICS", "LIMEN_SHADER_PRECOMPILE", "LIMEN_SHADER_PRECOMPILE_EXACT_ONLY"]}))\nPY\n'
            launcher = tool / 'proton-run'; launcher.write_text(source)
            discovery = str(Path(home) / 'Steam/shader_cache_temp_dir_d3d11_64')
            for name, probe, precompile in [('d3ddriverquery64.exe', True, 'available'),
                                           ('game.exe', False, None), ('game.exe', False, 'off')]:
                program = Path(home) / name; program.touch()
                env = self.env(home) | dict(
                    PATH=os.environ['PATH'], LIMEN_STEAM_TOOL_ROOT=str(tool),
                    MESA_SHADER_CACHE_DIR=discovery, LIMEN_STEAM_DRIVER_PROBE='1',
                    PROTON_LOG='1', LIMEN_CRASH_DIAGNOSTICS='1',
                    SteamAppId='42', STEAM_COMPAT_APP_ID='42', SteamGameId='42',
                    LIMEN_SHADER_CAPTURE_APPLICATION='game.exe',
                    STEAM_COMPAT_CLIENT_INSTALL_PATH=str(Path(home) / 'Steam'))
                if precompile is not None:
                    env['LIMEN_SHADER_PRECOMPILE'] = precompile
                if probe:
                    for key in ('SteamAppId', 'STEAM_COMPAT_APP_ID', 'SteamGameId'):
                        env.pop(key)
                result = subprocess.run(['sh', str(launcher), '--steam', 'run', str(program)],
                                        env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                value = json.loads(result.stdout.splitlines()[-1])
                self.assertEqual(value['LIMEN_STEAM_DRIVER_PROBE'], '1' if probe else None)
                self.assertEqual(value['SteamAppId'], None if probe else '42')
                self.assertEqual(value['SteamGameId'], None if probe else '42')
                if probe:
                    self.assertNotIn('PROFILE_NOTICE', result.stdout)
                    self.assertIn('PROFILE_NOTICE', result.stderr)
                    self.assertEqual(value['PROTON_LOG'], '0')
                    self.assertEqual(value['LIMEN_CRASH_DIAGNOSTICS'], '0')
                    self.assertEqual(value['MESA_SHADER_CACHE_DIR'], discovery)
                    self.assertIsNone(value['LIMEN_SHADER_CACHE_ROOT'])
                else:
                    self.assertNotEqual(value['MESA_SHADER_CACHE_DIR'], discovery)
                    self.assertIsNotNone(value['LIMEN_SHADER_CACHE_ROOT'])
                    self.assertEqual(value['LIMEN_SHADER_PRECOMPILE'], precompile or 'recorded')
                    self.assertEqual(value['LIMEN_SHADER_PRECOMPILE_EXACT_ONLY'],
                                     None if precompile else '1')
                    if precompile is None:
                        self.assertIn('no-available-databases:first-use-compilation-remains', result.stderr)

    def test_steam_restores_trusted_boot_cache_policy_after_sanitization(self):
        policy = runpy.run_path(str(ROOT / 'guest/runtime/limen-steam-policy'))
        for mode in ('disabled', 'ephemeral-bounded'):
            cmdline = f'limen.graphics_cache={mode} limen.cache_key=sha256-{"a"*64}'
            with tempfile.TemporaryDirectory() as home, \
                 mock.patch.dict(os.environ, {'HOME': home}, clear=True), \
                 mock.patch.object(sys, 'argv', ['policy', 'run', 'run', '/game.exe']), \
                 mock.patch.object(Path, 'read_text', return_value=cmdline), \
                 mock.patch.object(os, 'execve') as execute:
                policy['main']()
                env = execute.call_args.args[2]
                if mode == 'disabled':
                    self.assertEqual(env['DXVK_SHADER_CACHE'], '0')
                    self.assertEqual(env['VKD3D_SHADER_CACHE_PATH'], '0')
                else:
                    self.assertEqual(env['DXVK_SHADER_CACHE_PATH'], '/run/limen/graphics-cache/'+('a'*64)+'/dxvk')

    def test_cleanup_preserves_leased_namespace_and_outside_symlink(self):
        with tempfile.TemporaryDirectory() as home:
            base = CACHE['root'](self.env(home))
            old = base / 'steam-1/moltenvk'
            busy = base / 'steam-2/kosmickrisp'
            outside = Path(home) / 'save'
            outside.mkdir(); (outside / 'save.dat').write_bytes(b'SAVE')
            for directory in (old, busy):
                directory.mkdir(parents=True); (directory / 'data').write_bytes(b'x'*100)
            (base / 'steam-3').symlink_to(outside, target_is_directory=True)
            with (busy / '.lease').open('a') as lease:
                fcntl.flock(lease, fcntl.LOCK_SH)
                CACHE['prune'](base, 1)
                self.assertFalse(old.exists())
                self.assertTrue(busy.exists())
                self.assertEqual((outside / 'save.dat').read_bytes(), b'SAVE')

    def test_exec_retains_ipc_fd_and_replay_replaces_thread_limit(self):
        with tempfile.TemporaryDirectory() as home:
            env = self.env(home)
            env.update(CACHE['environment'](env, '42', '/x', True))
            program = Path(home) / 'replayer'
            program.write_text('#!'+sys.executable+'\nimport os,sys,json\nprint(json.dumps(dict(args=sys.argv[1:],ipc=os.read(int(os.environ["IPC"]),4).decode(),wrappers={k:v for k,v in os.environ.items() if k.startswith(("FOSSILIZE_REPLAY_WRAP", "STEAM_FOSSILIZE_REPLAY_WRAP"))})))\n')
            program.chmod(0o755)
            read_fd, write_fd = os.pipe()
            try:
                os.write(write_fd, b'IPC!')
                env['IPC'] = str(read_fd)
                env.update(FOSSILIZE_REPLAY_WRAPPER='/must-not-reenter',
                           FOSSILIZE_REPLAY_WRAPPER_ORIGINAL_APP='/original',
                           STEAM_FOSSILIZE_REPLAY_WRAP='1')
                command = [sys.executable, '-I', str(HELPER), 'execute', sys.executable, '-I', str(HELPER), 'replay', str(program), '--num-threads', '18', '--num-threads=9', '--control-fd', str(read_fd)]
                result = subprocess.run(command, env=env, pass_fds=(read_fd,), capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                value = json.loads(result.stdout)
                self.assertEqual(value['ipc'], 'IPC!')
                self.assertEqual(value['wrappers'], {})
                threads = str(len(os.sched_getaffinity(0)) if hasattr(os, 'sched_getaffinity') else os.cpu_count())
                self.assertEqual(value['args'], ['--control-fd', str(read_fd), '--num-threads', threads])
                self.assertIn('LIMEN_SHADER_REPLAY:jobs=1:threads=' + threads, result.stderr)
            finally:
                os.close(read_fd); os.close(write_fd)

    def test_replay_keeps_downloads_by_default_and_recorded_scope_is_explicit(self):
        with tempfile.TemporaryDirectory() as home:
            env = self.env(home)
            env.update(CACHE['environment'](env, '42', '/x', True))
            program = Path(home) / 'replayer'
            program.write_text('#!'+sys.executable+'\nimport sys,json\nprint(json.dumps(sys.argv[1:]))\n')
            program.chmod(0o755)
            cache = home + '/steamapps/shadercache/42/fozpipelinesv6/'
            own = cache + 'steamapprun_pipeline_cache.1/steamapp_pipeline_cache.foz'
            downloaded = cache + 'steam_pipeline_cache.foz'
            run = lambda *databases: subprocess.run(
                [sys.executable, '-I', str(HELPER), 'replay', str(program), *databases, '--master-process'],
                env=env, capture_output=True, text=True)
            mixed = run(downloaded, own)
            self.assertEqual(mixed.returncode, 0, mixed.stderr)
            self.assertEqual(json.loads(mixed.stdout)[:3], [downloaded, own, '--master-process'])
            only = run(downloaded)
            self.assertEqual(only.returncode, 0, only.stderr)
            self.assertEqual(json.loads(only.stdout)[:2], [downloaded, '--master-process'])
            env['LIMEN_SHADER_REPLAY_SCOPE'] = 'recorded'
            mixed = run(downloaded, own)
            self.assertEqual(json.loads(mixed.stdout)[:2], [own, '--master-process'])
            only = run(downloaded)
            self.assertEqual((only.returncode, only.stdout), (0, ''))
            self.assertIn('skipped=no-recorded-databases', only.stderr)
            env['LIMEN_SHADER_REPLAY_SCOPE'] = 'unknown'
            self.assertNotEqual(run(downloaded).returncode, 0)

    def test_exact_replay_completion_follows_effective_driver_without_editing_profile(self):
        with tempfile.TemporaryDirectory() as home:
            profile = Path(home) / 'device.json'
            captured = b'{"timelineSemaphore":false}'
            profile.write_bytes(captured)
            program = Path(home) / 'replayer'
            program.write_text('#!' + sys.executable + '\nimport os,json\n'
                               'print(json.dumps({k:os.environ.get(k) for k in '
                               '("LIMEN_FOSSILIZE_PREWARM","LIMEN_FOSSILIZE_DEVICE_PROFILE",'
                               '"VN_LIMEN_PIPELINE_CREATE")}))\n')
            program.chmod(0o755)
            for lane, icd, expected, completion in (
                    ('kosmickrisp', '/pinned/virtio_icd.json', '2', 'kk-futures-binary-role'),
                    ('moltenvk', '/pinned/virtio_icd.json', '0', 'driver-create'),
                    # A guest software ICD takes precedence over a stale host lane.
                    ('kosmickrisp', '/pinned/lvp_icd.json', '0', 'driver-create')):
                with self.subTest(lane=lane, icd=icd):
                    env = self.env(home) | dict(VN_LIMEN_HOST_LANE=lane,
                        VK_DRIVER_FILES=icd, LIMEN_FOSSILIZE_PREWARM='1',
                        LIMEN_FOSSILIZE_DEVICE_PROFILE=str(profile),
                        VN_LIMEN_PIPELINE_CREATE='tracked')
                    result = subprocess.run([sys.executable, '-I', str(HELPER),
                        'replay', str(program)], env=env, capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    child = json.loads(result.stdout)
                    self.assertEqual(child['LIMEN_FOSSILIZE_PREWARM'], expected)
                    self.assertEqual(child['LIMEN_FOSSILIZE_DEVICE_PROFILE'], str(profile))
                    self.assertEqual(child['VN_LIMEN_PIPELINE_CREATE'], 'sync')
                    self.assertIn('completion=' + completion, result.stderr)
                    self.assertEqual(profile.read_bytes(), captured)
            env['VN_LIMEN_HOST_LANE'] = 'unknown'
            env['VK_DRIVER_FILES'] = '/pinned/unknown.json'
            result = subprocess.run([sys.executable, '-I', str(HELPER), 'replay', str(program)],
                                    env=env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, '')
            self.assertIn('exact-prewarm-needs-effective-Vulkan-lane', result.stderr)


    def recording(self, directory, name='pipelines.1.foz', payload=b'{}'):
        directory.mkdir(parents=True, exist_ok=True)
        path = directory / name
        path.write_bytes(b'\x81FOSSILIZEDB\0\0\0\x06' + b'0' * 40 +
                         struct.pack('<IIII', len(payload), 1, 0, len(payload)) + payload)
        return path

    def replay_fixture(self, home):
        base = Path(home)
        replayer = base / 'Steam/steamrtarm64/fossilize_replay'
        replayer.parent.mkdir(parents=True)
        replayer.write_text('#!/bin/sh\nexit 0\n')
        replayer.chmod(0o755)
        tool = base / 'tool'
        tool.mkdir()
        result = base / 'called.json'
        (tool / 'limen-steam-policy').write_text(
            'import os,sys,json\nfrom pathlib import Path\n'
            'Path(os.environ["RESULT"]).write_text(json.dumps(sys.argv[1:]))\n')
        env = self.env(home) | dict(STEAM_COMPAT_CLIENT_INSTALL_PATH=str(replayer.parents[1]),
                                   LIMEN_STEAM_TOOL_ROOT=str(tool),
                                   LIMEN_SHADER_PRECOMPILE='recorded', RESULT=str(result))
        return env, replayer, result

    def test_private_recording_survives_source_removal_and_replays_without_steam_jobs(self):
        with tempfile.TemporaryDirectory() as home:
            env, replayer, result = self.replay_fixture(home)
            source = Path(home) / 'launch-private'
            original = self.recording(source / 'fossilize')
            (source / 'device').mkdir()
            profile = dict(schema=1, origin='limen-vkCreateDevice-capture-v1', complete=True)
            (source / 'device/device-1.json').write_text(json.dumps(profile))
            route = dict(schema_version=1, status='configured-before-game-exec', app_id='42')
            (source / 'route.json').write_text(json.dumps(route))
            original_data = original.read_bytes()
            imported = subprocess.run(
                [sys.executable, '-I', str(HELPER), 'import', '42', 'kosmickrisp', str(source)],
                env=env, capture_output=True, text=True)
            self.assertEqual(imported.returncode, 0, imported.stderr)
            destination = Path(imported.stdout.strip())
            manifest = json.loads((destination / 'manifest.json').read_text())
            self.assertEqual((manifest['app_id'], manifest['lane']), ('42', 'kosmickrisp'))
            self.assertEqual(manifest['device_profile'], 'retained-unverified')
            self.assertEqual(manifest['replay_feature_equivalence'], 'unverified')
            self.assertEqual(manifest['metal_pso_coverage'], 'unverified')
            self.assertEqual(json.loads((destination / 'route.json').read_text()), route)
            self.assertEqual(json.loads((destination / 'device-0001.json').read_text()), profile)
            self.assertEqual(original.read_bytes(), original_data)
            shutil.rmtree(source)
            self.assertFalse((Path(home) / 'Steam/steamapps/shadercache').exists())
            with contextlib.redirect_stderr(io.StringIO()) as log:
                CACHE['precompile']('42', env)
            self.assertEqual(json.loads(result.read_text()),
                             ['replay', '42', str(replayer), str(destination / '0000.foz')])
            self.assertEqual((destination / '0000.foz').read_bytes(), original_data)
            self.assertIn('retained-sets=1:retained-device-profiles=1', log.getvalue())
            self.assertIn('feature-profile-equivalence=unverified:metal-pso-coverage=unverified',
                          log.getvalue())
            self.assertNotIn(':complete:', log.getvalue())

    def test_import_and_replay_keep_title_and_lane_isolation(self):
        with tempfile.TemporaryDirectory() as home:
            env = self.env(home)
            source = Path(home) / 'recording'
            self.recording(source)
            destination = CACHE['import_recording']('42', 'kosmickrisp', source, env)
            self.assertEqual(CACHE['retained_recordings']('42', env, 'recorded')[0],
                             [destination / '0000.foz'])
            self.assertEqual(CACHE['retained_recordings']('43', env, 'recorded'), ([], 0, 0))
            other = self.env(home, 'moltenvk')
            self.assertEqual(CACHE['retained_recordings']('42', other, 'recorded'), ([], 0, 0))
            env['LIMEN_SHADER_CACHE_ROOT'] = str(destination.parent.parent)
            with self.assertRaisesRegex(ValueError, 'differs from the active'):
                CACHE['retained_recordings']('43', env, 'available')

    def test_import_rejects_incomplete_database_without_publishing_a_partial_set(self):
        with tempfile.TemporaryDirectory() as home:
            env = self.env(home)
            source = Path(home) / 'recording'
            first = self.recording(source, 'a.foz')
            invalid = source / 'b.foz'
            valid = first.read_bytes()
            for data in (b'bad', valid[:-1], valid + b'\0' * 56, valid[:16]):
                invalid.write_bytes(data)
                with self.assertRaises(ValueError):
                    CACHE['import_recording']('42', 'kosmickrisp', source, env)
                store = CACHE['recording_namespace'](env, '42') / 'recordings'
                self.assertEqual(list(store.iterdir()), [])
                self.assertEqual(first.read_bytes(), valid)

    def test_import_rejects_wrong_title_symlinks_and_oversized_inputs(self):
        with tempfile.TemporaryDirectory() as home:
            env = self.env(home)
            source = Path(home) / 'recording'
            self.recording(source / 'fossilize')
            route = source / 'route.json'
            route.write_text(json.dumps(dict(schema_version=1,
                                             status='configured-before-game-exec', app_id='43')))
            with self.assertRaisesRegex(ValueError, 'does not match'):
                CACHE['import_recording']('42', 'kosmickrisp', source, env)
            route.unlink()
            outside = self.recording(Path(home) / 'outside')
            (source / 'linked.foz').symlink_to(outside)
            with self.assertRaisesRegex(ValueError, 'not a regular file'):
                CACHE['import_recording']('42', 'kosmickrisp', source, env)
            (source / 'linked.foz').unlink()
            self.recording(source, 'large.foz', b'x' * (1024 * 1024))
            with self.assertRaisesRegex(ValueError, 'exceeds the configured cache budget'):
                CACHE['import_recording']('42', 'kosmickrisp', source,
                                          env | {'LIMEN_SHADER_CACHE_BUDGET_MB': '1'})
            self.assertFalse(CACHE['root'](env).exists())

    def test_download_dependencies_stay_with_the_imported_set(self):
        with tempfile.TemporaryDirectory() as home, contextlib.redirect_stderr(io.StringIO()) as log:
            env = self.env(home)
            source = Path(home) / 'recording'
            self.recording(source, 'steamapp_pipeline_cache.foz')
            self.recording(source, 'steam_pipeline_cache.foz')
            destination = CACHE['import_recording']('42', 'kosmickrisp', source, env)
            self.assertEqual(len(CACHE['retained_recordings']('42', env, 'available')[0]), 2)
            self.assertEqual(CACHE['retained_recordings']('42', env, 'recorded'), ([], 0, 0))
            self.assertIn('skipped=download-dependent-set', log.getvalue())
            self.assertTrue((destination / '0000.foz').exists())

    def test_import_and_precompile_hold_the_namespace_lease_until_completion(self):
        with tempfile.TemporaryDirectory() as home:
            env, _, _ = self.replay_fixture(home)
            source = Path(home) / 'recording'
            self.recording(source)
            directory = CACHE['recording_namespace'](env, '42')
            checked = []
            def verify_lease():
                with (directory / '.lease').open('a') as lease:
                    with self.assertRaises(BlockingIOError):
                        fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
                checked.append(True)
            copy = shutil.copyfileobj
            def copied(*args, **kwargs):
                verify_lease()
                return copy(*args, **kwargs)
            with mock.patch.object(shutil, 'copyfileobj', side_effect=copied):
                CACHE['import_recording']('42', 'kosmickrisp', source, env)
            with mock.patch.object(subprocess, 'Popen',
                                   side_effect=lambda *a, **k: finished_replay(verify_lease())):
                CACHE['precompile']('42', env)
            self.assertEqual(len(checked), 2)
            with (directory / '.lease').open('a') as lease:
                fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def test_changed_recording_or_escaped_manifest_cannot_reach_replayer(self):
        with tempfile.TemporaryDirectory() as home:
            env, _, result = self.replay_fixture(home)
            source = Path(home) / 'recording'
            self.recording(source)
            destination = CACHE['import_recording']('42', 'kosmickrisp', source, env)
            manifest_path = destination / 'manifest.json'
            manifest = json.loads(manifest_path.read_text())
            manifest['databases'][0]['name'] = '../elsewhere.foz'
            manifest_path.write_text(json.dumps(manifest))
            with self.assertRaisesRegex(ValueError, 'invalid database entry'):
                CACHE['precompile']('42', env)
            manifest['databases'][0]['name'] = '0000.foz'
            manifest_path.write_text(json.dumps(manifest))
            (destination / '0000.foz').write_bytes(b'changed')
            with self.assertRaisesRegex(ValueError, 'changed after import'):
                CACHE['precompile']('42', env)
            self.assertFalse(result.exists())


    def test_import_detects_a_capture_writer_and_discards_the_partial_copy(self):
        with tempfile.TemporaryDirectory() as home:
            env = self.env(home)
            source = Path(home) / 'recording'
            path = self.recording(source)
            copy = shutil.copyfileobj
            def changed(*args, **kwargs):
                copy(*args, **kwargs)
                with path.open('ab') as stream:
                    stream.write(b'active-writer')
            with mock.patch.object(shutil, 'copyfileobj', side_effect=changed):
                with self.assertRaisesRegex(ValueError, 'changed while copying'):
                    CACHE['import_recording']('42', 'kosmickrisp', source, env)
            store = CACHE['recording_namespace'](env, '42') / 'recordings'
            self.assertEqual(list(store.iterdir()), [])

    def test_independent_capture_sets_get_independent_replay_processes(self):
        with tempfile.TemporaryDirectory() as home:
            env, replayer, _ = self.replay_fixture(home)
            destinations = []
            for index in range(2):
                source = Path(home) / f'capture-{index}'
                self.recording(source)
                destinations.append(CACHE['import_recording']('42', 'kosmickrisp', source, env))
            with mock.patch.object(subprocess, 'run'), \
                    mock.patch.object(subprocess, 'Popen', side_effect=finished_replay) as replay:
                CACHE['precompile']('42', env)
            self.assertEqual(replay.call_count, 2)
            self.assertEqual({tuple(call.args[0][5:]) for call in replay.call_args_list},
                             {(str(replayer), str(path / '0000.foz')) for path in destinations})

    def test_precompile_does_not_override_a_probe_or_explicit_diagnostic_cache(self):
        with tempfile.TemporaryDirectory() as home:
            for policy in ({'LIMEN_STEAM_DRIVER_PROBE': '1'},
                           {'MESA_SHADER_CACHE_DISABLE': 'true'},
                           {'MESA_SHADER_CACHE_DIR': '/run/diagnostic'}):
                env = self.env(home) | policy | {'LIMEN_SHADER_PRECOMPILE': 'recorded'}
                CACHE['precompile']('42', env)
                self.assertFalse(CACHE['root'](env).exists())

    def test_precompile_uses_title_library_and_stops_on_replay_failure(self):
        with tempfile.TemporaryDirectory() as home:
            root = Path(home)
            client = root / 'Steam'
            replayer = client / 'steamrtarm64/fossilize_replay'
            replayer.parent.mkdir(parents=True)
            replayer.write_text('#!/bin/sh\nexit 0\n'); replayer.chmod(0o755)
            install = root / 'external/steamapps/common/Game'
            install.mkdir(parents=True)
            cache = install.parent.parent / 'shadercache/42/fozpipelinesv6'
            cache.mkdir(parents=True)
            own = cache / 'steamapprun_test.foz'; own.write_bytes(b'x' * 72)
            downloaded = cache / 'steam_pipeline_cache.foz'; downloaded.write_bytes(b'x' * 72)
            (cache / 'unrelated.foz').write_bytes(b'x' * 72)
            tool = root / 'tool'; tool.mkdir()
            result = root / 'called.json'
            (tool / 'limen-steam-policy').write_text(
                'import os,sys,json\nfrom pathlib import Path\n'
                'Path(os.environ["RESULT"]).write_text(json.dumps(dict(args=sys.argv[1:],'
                'scope=os.environ["LIMEN_SHADER_REPLAY_SCOPE"],'
                'nested=os.environ["LIMEN_SHADER_PRECOMPILE"],'
                'wrappers={k:v for k,v in os.environ.items() if k.startswith(("FOSSILIZE_REPLAY_WRAP", "STEAM_FOSSILIZE_REPLAY_WRAP"))})))\n'
                'sys.exit(int(os.environ.get("FAIL", "0")))\n')
            env = self.env(home) | dict(
                STEAM_COMPAT_CLIENT_INSTALL_PATH=str(client),
                STEAM_COMPAT_INSTALL_PATH=str(install), LIMEN_STEAM_TOOL_ROOT=str(tool),
                LIMEN_SHADER_PRECOMPILE='available', RESULT=str(result),
                FOSSILIZE_REPLAY_WRAPPER='/must-not-reenter',
                FOSSILIZE_REPLAY_WRAPPER_ORIGINAL_APP='/original', STEAM_FOSSILIZE_REPLAY_WRAP='1')
            with contextlib.redirect_stderr(io.StringIO()):
                CACHE['precompile']('42', env)
                call = json.loads(result.read_text())
                self.assertEqual(call['args'], ['replay', '42', str(replayer), str(downloaded), str(own)])
                self.assertEqual((call['scope'], call['nested']), ('available', 'off'))
                self.assertEqual(call['wrappers'], {})
                env['LIMEN_SHADER_PRECOMPILE'] = 'recorded'
                CACHE['precompile']('42', env)
                self.assertEqual(json.loads(result.read_text())['args'][3:], [str(own)])
                env['FAIL'] = '7'
                with self.assertRaises(subprocess.CalledProcessError):
                    CACHE['precompile']('42', env)
                env['LIMEN_SHADER_PRECOMPILE'] = 'off'
                result.unlink()
                CACHE['precompile']('42', env)
                self.assertFalse(result.exists())

    def test_precompile_stops_a_slow_replay_at_the_budget_and_launches(self):
        with tempfile.TemporaryDirectory() as home:
            root = Path(home)
            client = root / 'Steam'
            replayer = client / 'steamrtarm64/fossilize_replay'
            replayer.parent.mkdir(parents=True)
            replayer.write_text('#!/bin/sh\nexit 0\n'); replayer.chmod(0o755)
            install = root / 'external/steamapps/common/Game'
            install.mkdir(parents=True)
            cache = install.parent.parent / 'shadercache/42/fozpipelinesv6'
            cache.mkdir(parents=True)
            (cache / 'steamapprun_test.foz').write_bytes(b'x' * 72)
            tool = root / 'tool'; tool.mkdir()
            started = root / 'started'
            # The replay forks a worker that would outlive a plain kill.
            (tool / 'limen-steam-policy').write_text(
                'import os,time\nfrom pathlib import Path\n'
                'Path(os.environ["STARTED"]).write_text(str(os.getpid()))\n'
                'os.fork()\ntime.sleep(60)\n')
            env = self.env(home) | dict(
                STEAM_COMPAT_CLIENT_INSTALL_PATH=str(client),
                STEAM_COMPAT_INSTALL_PATH=str(install), LIMEN_STEAM_TOOL_ROOT=str(tool),
                LIMEN_SHADER_PRECOMPILE='recorded', STARTED=str(started),
                LIMEN_SHADER_PRECOMPILE_BUDGET_SECONDS='1')
            stderr = io.StringIO()
            began = time.monotonic()
            with contextlib.redirect_stderr(stderr):
                self.assertIsNone(CACHE['precompile']('42', env))
            self.assertLess(time.monotonic() - began, 15)
            self.assertIn('budget-reached:seconds=1', stderr.getvalue())
            pid = int(started.read_text())
            with self.assertRaises(ProcessLookupError):
                os.killpg(pid, 0)
            env['LIMEN_SHADER_PRECOMPILE_BUDGET_SECONDS'] = '0'
            with self.assertRaises(ValueError):
                CACHE['precompile']('42', env)

    def test_unsupported_device_recording_is_retired_and_the_launch_continues(self):
        with tempfile.TemporaryDirectory() as home:
            env, _, result = self.replay_fixture(home)
            tool = Path(env['LIMEN_STEAM_TOOL_ROOT'])
            # Stand-in for the exact replayer: FAIL names its failure per set.
            (tool / 'limen-steam-policy').write_text(
                'import os,sys\nfrom pathlib import Path\n'
                'name=Path(sys.argv[4]).parent.name\n'
                'mode=os.environ.get("FAIL_" + name.replace("-", "_"), "")\n'
                'with open(os.environ["RESULT"], "a") as log: log.write(name + "\\n")\n'
                'if mode == "unsupported":\n'
                '    print("LIMEN_FOSSILIZE_PROFILE_ERROR unsupported-core-feature", file=sys.stderr)\n'
                '    print("Fossilize ERROR: Failed to create Vulkan device, bailing ...", file=sys.stderr)\n'
                '    sys.exit(1)\n'
                'if mode == "crash":\n'
                '    print("Fossilize ERROR: something else", file=sys.stderr)\n'
                '    sys.exit(1)\n')
            store = CACHE['recording_namespace'](env, '42') / 'recordings'
            sets = []
            for name in ('capture-old-device', 'capture-current'):
                directory = store / name
                directory.mkdir(parents=True)
                (directory / 'recording.foz').write_bytes(b'x' * 72)
                (directory / 'profile.json').write_text('{}')
                sets.append(directory)
            jobs = [dict(databases=[d / 'recording.foz'], profile=d / 'profile.json',
                         association='successful-vkCreateDevice') for d in sets]
            scope = CACHE['precompile_leased'].__globals__
            fakes = dict(retained_recordings=lambda *a, **k: ([j for j in jobs if j['profile'].exists()], 2, 2),
                         exact_replayer=lambda env: tool / 'exact', reconcile_device_captures=lambda *a, **k: None)
            stderr = io.StringIO()
            with mock.patch.dict(scope, fakes), contextlib.redirect_stderr(stderr):
                env['FAIL_capture_old_device'] = 'unsupported'
                self.assertIsNone(CACHE['precompile']('42', env))
                self.assertFalse(sets[0].exists())
                self.assertTrue(sets[1].exists())
                self.assertEqual(result.read_text().split(), ['capture-old-device', 'capture-current'])
                self.assertIn('LIMEN_SHADER_RECORDING:retired=unsupported-device-profile:'
                              'reason=unsupported-core-feature:set=capture-old-device:launch-continues',
                              stderr.getvalue())
                # The replayer's own log still reaches the game log.
                self.assertIn('Failed to create Vulkan device', stderr.getvalue())
                # Any other replay failure keeps stopping the launch and the set.
                env['FAIL_capture_current'] = 'crash'
                with self.assertRaises(subprocess.CalledProcessError):
                    CACHE['precompile']('42', env)
                self.assertTrue(sets[1].exists())
                # A set outside the store is never removed.
                outside = Path(home) / 'capture-elsewhere'
                outside.mkdir()
                with self.assertRaisesRegex(ValueError, 'outside the recording store'):
                    CACHE['retire_unsupported_recording'](dict(profile=outside / 'profile.json'), '42',
                                                         env | dict(LIMEN_SHADER_CACHE_ROOT=str(store.parent)),
                                                         'unsupported-core-feature')
                self.assertTrue(outside.exists())

    def test_precompile_reports_missing_downloads_without_claiming_coverage(self):
        with tempfile.TemporaryDirectory() as home:
            root = Path(home)
            replayer = root / 'steamrtarm64/fossilize_replay'
            replayer.parent.mkdir(); replayer.touch(); replayer.chmod(0o755)
            env = self.env(home) | dict(STEAM_COMPAT_CLIENT_INSTALL_PATH=home,
                                       LIMEN_SHADER_PRECOMPILE='available')
            with contextlib.redirect_stderr(io.StringIO()) as log:
                CACHE['precompile']('42', env)
            self.assertIn('databases=0:downloaded=0', log.getvalue())
            self.assertIn('no-available-databases:first-use-compilation-remains', log.getvalue())


if __name__ == '__main__':
    unittest.main()
