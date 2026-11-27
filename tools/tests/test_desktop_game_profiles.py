import hashlib
import json
import os
from pathlib import Path
import subprocess
import textwrap
import tempfile
import unittest
from tools.guest_test_env import protect_guest_tests

protect_guest_tests()


ROOT = Path(__file__).resolve().parents[2]


class DesktopGameProfileTests(unittest.TestCase):
    def test_missing_lane_environment_recovers_settings_then_boot_and_never_defaults(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            proton = root / 'proton'
            proton.mkdir()
            (proton / 'proton').write_text('import os,sys\nif sys.argv[1] == "runinprefix": print(os.environ["LIMEN_VULKAN_LANE"])\n')
            profile = root / 'profile'
            profile.write_text('limen_install_dxmt_prefix() { :; }\nlimen_install_d3d_routes() { :; }\n')
            watch = root / 'watch'
            watch.write_text('import os,sys\nos.execvp(sys.argv[1], sys.argv[1:])\n')
            cmdline = root / 'cmdline'
            routes = root / 'routes'
            helper = root / 'proton-run'
            helper.write_text(self.launcher_source(root)
                .replace('/opt/limen/proton', str(proton))
                .replace('/usr/local/bin/proton-loader-watch', str(watch))
                .replace('/usr/local/lib/limen/graphics-profile-env', str(profile))
                .replace('/proc/cmdline', str(cmdline))
                .replace('/mnt/mac/Shared/LimenSettings/graphics-routes.env', str(routes)))
            program = root / 'game.exe'
            program.touch()
            for boot, live, expected in [
                ('kosmickrisp', '', 'kosmickrisp'),
                ('moltenvk', 'LIMEN_VULKAN_LANE=kosmickrisp\n', 'kosmickrisp'),
                ('moltenvk', '# lane=kosmickrisp\n', 'kosmickrisp'),
                ('kosmickrisp', 'LIMEN_VULKAN_LANE=moltenvk\n', 'moltenvk'),
                ('kosmickrisp', 'LIMEN_VULKAN_LANE=invalid\n', None),
            ]:
                cmdline.write_text('limen.vulkan_lane='+boot+'\n')
                routes.write_text(live)
                result = subprocess.run(['sh', str(helper), str(program)],
                    env={'PATH': self.fixture_path(root), 'HOME': temporary,
                         'STEAM_COMPAT_DATA_PATH': str(root / 'prefix'),
                         'STEAM_COMPAT_CLIENT_INSTALL_PATH': str(root / 'steam')},
                    capture_output=True, text=True)
                self.assertEqual(result.returncode, 2 if expected is None else 0, result.stderr)
                if expected is None:
                    self.assertIn('actual=none:reason=invalid-settings-lane', result.stderr)
                else:
                    self.assertEqual(result.stdout.strip(), expected)

    def launcher_source(self, root):
        # Use the real helper payload under a fixture path, as the Steam tool
        # does; the Mac has no guest /usr/local/bin helpers.
        helpers = root / 'helpers'
        helpers.mkdir(exist_ok=True)
        for name in ('limen-pe-apis', 'limen-game-diagnostics', 'limen-steam-policy'):
            (helpers / name).write_text((ROOT / 'guest/runtime' / name).read_text()
                .replace('/mnt/mac/Shared/LimenLogs', str(root / 'logs')))
        (helpers / 'steam-runtime-packages.json').write_text(
            (ROOT / 'config/steam-runtime-packages.json').read_text())
        valve = root / 'proton/proton'
        valve.write_text('class Session: pass\nif __name__ == "__main__":\n' +
                         textwrap.indent(valve.read_text(), '    '))
        return ((ROOT / 'guest/runtime/proton-run').read_text()
                .replace('${LIMEN_STEAM_TOOL_ROOT:-/usr/local/bin}', str(helpers)))

    def test_standalone_title_launch_reads_managed_configs_before_child_start(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            proton = root / 'proton'
            proton.mkdir()
            (proton / 'proton').write_text(
                'import os,sys,json\n'
                'if sys.argv[1] == "runinprefix": print("CONFIG:" + json.dumps('
                '{key:os.environ.get(key) for key in ("DXVK_CONFIG_FILE","VKD3D_CONFIG")}))\n')
            watch = root / 'watch'
            watch.write_text('import os,sys\nos.execvp(sys.argv[1], sys.argv[1:])\n')
            helper = root / 'proton-run'
            source = self.launcher_source(root)
            profile = root / 'profile'
            profile.write_text(
                (ROOT / 'guest/runtime/graphics-profile-env').read_text()
                .replace('${LIMEN_STEAM_TOOL_ROOT:-/usr/local/bin}', str(root / 'helpers'))
                + '\nlimen_install_dxmt_prefix() { :; }\nlimen_install_d3d_routes() { :; }\n')
            helper.write_text(source.replace('/opt/limen/proton', str(proton))
                             .replace('/usr/local/bin/proton-loader-watch', str(watch))
                             .replace('/usr/local/lib/limen/graphics-profile-env', str(profile)))
            program = root / 'Warframe/Tools/Launcher.exe'
            program.parent.mkdir(parents=True)
            program.touch()
            config = root / '.config/limen/titles/230410'
            config.mkdir(parents=True)
            dxvk = config / 'dxvk.conf'
            dxvk.touch()
            (config / 'graphics.json').write_text(json.dumps(dict(
                schema_version=1, dxvk_config_file=dxvk.name, vkd3d_config='dxr')))
            icon_calls = root / 'icon-calls'
            (root / 'helpers/limen-exe-icon').write_text(
                'import pathlib,sys\npathlib.Path(' + repr(str(icon_calls)) +
                ').write_text("\\n".join(sys.argv[1:]))\n')
            for route in ('dxvk-kosmickrisp', 'dxmt'):
                with self.subTest(route=route):
                    result = subprocess.run(
                        ['sh', str(helper), str(program)], cwd=program.parent,
                        env=dict(PATH=self.fixture_path(root), HOME=temporary, SteamAppId='230410',
                                 LIMEN_VULKAN_LANE='kosmickrisp', LIMEN_GAME_API='d3d11',
                                 LIMEN_API_D3D11_PROFILE=route,
                                 DISPLAY=':fixture', STEAM_COMPAT_DATA_PATH=str(root / 'prefix'),
                                 STEAM_COMPAT_CLIENT_INSTALL_PATH=str(root / 'steam')),
                        capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    child = json.loads(next(line.removeprefix('CONFIG:') for line in result.stdout.splitlines()
                                            if line.startswith('CONFIG:')))
                    self.assertEqual(child, dict(DXVK_CONFIG_FILE=str(dxvk.resolve()), VKD3D_CONFIG='dxr'))
                    self.assertEqual(icon_calls.read_text().splitlines(), [str(program), 'steam_app_230410'])

    def test_recovery_logging_silences_fex_and_preserves_explicit_diagnostics(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            proton = root / 'proton'
            proton.mkdir()
            (proton / 'proton').write_text(
                'import os,sys\n'
                'if sys.argv[1] == "runinprefix": print(os.environ["PROTON_LOG"])\n')
            profile = root / 'profile'
            profile.write_text('limen_install_dxmt_prefix() { :; }\nlimen_install_d3d_routes() { :; }\n')
            watch = root / 'watch'
            watch.write_text('import os,sys\nos.execvp(sys.argv[1], sys.argv[1:])\n')
            helper = root / 'proton-run'
            helper.write_text(self.launcher_source(root)
                .replace('/opt/limen/proton', str(proton))
                .replace('/usr/local/bin/proton-loader-watch', str(watch))
                .replace('/usr/local/lib/limen/graphics-profile-env', str(profile)))
            program = root / 'game.exe'
            program.touch()
            for value, expected in [(None, '-fex'), ('0', '-fex'),
                                    ('-fex', '-fex'), ('+fex,+seh', '+fex,+seh')]:
                with self.subTest(value=value):
                    env = {'PATH': self.fixture_path(root), 'HOME': temporary,
                           'STEAM_COMPAT_DATA_PATH': str(root / 'prefix'),
                           'STEAM_COMPAT_CLIENT_INSTALL_PATH': str(root / 'steam')}
                    if value is not None:
                        env['PROTON_LOG'] = value
                    result = subprocess.run(['sh', str(helper), str(program)],
                                            env=env, capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip(), expected)

    def fixture_path(self, root):
        for name in ('xdpyinfo', 'xprop', 'xwininfo', 'xrandr', 'xset', 'glxinfo'):
            stub = root / name
            stub.write_text('#!/bin/sh\nexit 1\n')
            stub.chmod(0o755)
        # macOS has no flock CLI. Keep this launcher fixture's inherited FD
        # locking real, without depending on a guest /usr/bin executable.
        flock = root / 'flock'
        flock.write_text('#!/usr/bin/env python3\nimport fcntl,sys\n'
                         'fcntl.flock(int(sys.argv[-1]), fcntl.LOCK_SH | fcntl.LOCK_NB)\n')
        flock.chmod(0o755)
        return str(root) + os.pathsep + os.environ['PATH']

    def test_heaven_uses_upstream_driconf_profile_on_mesa_gl_routes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            fixture_path = self.fixture_path(root)
            proton = root / 'proton'
            proton.mkdir()
            (proton / 'proton').write_text(
                'import os,sys\n'
                'if sys.argv[1] == "runinprefix":\n'
                ' print(os.environ.get("MESA_DRICONF_EXECUTABLE_OVERRIDE", "unset"))\n')
            profile = root / 'profile'
            profile.write_text('limen_install_dxmt_prefix() { :; }\nlimen_install_d3d_routes() { :; }\n')
            # The closed-game watcher only supervises; run its command directly.
            watch = root / 'proton-loader-watch'
            watch.write_text('import os,sys\nos.execvp(sys.argv[1], sys.argv[1:])\n')
            helper = root / 'proton-run'
            helper.write_text(self.launcher_source(root)
                .replace('/opt/limen/proton', str(proton))
                .replace('/usr/local/bin/proton-loader-watch', str(watch))
                .replace('/usr/local/lib/limen/graphics-profile-env', str(profile)))
            for name, stack, override, expected, *api in [
                ('Heaven.exe', 'wined3d-zink-kosmickrisp', None, 'heaven.exe'),
                ('heaven.exe', 'wined3d-zink-moltenvk', None, 'heaven.exe'),
                ('other.exe', 'wined3d-zink-kosmickrisp', None, 'unset'),
                # Debian's Mesa also has the heaven.exe entry; the VirGL
                # routes failed Heaven's mid-shader #extension without it.
                ('Heaven.exe', 'wined3d-gl', None, 'heaven.exe'),
                ('Heaven.exe', 'virgl-cgl', None, 'heaven.exe'),
                ('Heaven.exe', 'dxvk-kosmickrisp', None, 'unset'),
                ('Heaven.exe', 'wined3d-zink-kosmickrisp', 'diagnostic', 'diagnostic'),
                # A desktop launch composes routes; its OpenGL route is Zink.
                ('Heaven.exe', 'wined3d-zink-kosmickrisp', None, 'heaven.exe', 'auto'),
            ]:
                with self.subTest(name=name, stack=stack, override=override):
                    program = root / name
                    program.touch()
                    env = {'PATH': fixture_path, 'HOME': temporary,
                           'LIMEN_API_OPENGL_PROFILE': stack,
                           'LIMEN_DESKTOP_PROFILE': 'opengl-zink-kosmickrisp',
                           'STEAM_COMPAT_DATA_PATH': str(root / 'prefix'),
                           'STEAM_COMPAT_CLIENT_INSTALL_PATH': str(root / 'steam')}
                    if override is not None:
                        env['MESA_DRICONF_EXECUTABLE_OVERRIDE'] = override
                    if not api:
                        env['LIMEN_GAME_API'] = 'opengl'
                    result = subprocess.run(['sh', str(helper), str(program)],
                                            env=env, capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip(), expected)

    def test_routes_saved_while_running_reach_the_next_launch(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            fixture_path = self.fixture_path(root)
            proton = root / 'proton'
            proton.mkdir()
            (proton / 'proton').write_text(
                'import os,sys\n'
                'if sys.argv[1] == "runinprefix":\n'
                ' print(os.environ.get("LIMEN_GRAPHICS_PROFILE", "unset"))\n')
            profile = root / 'profile'
            profile.write_text('limen_install_dxmt_prefix() { :; }\nlimen_install_d3d_routes() { :; }\n')
            watch = root / 'proton-loader-watch'
            watch.write_text('import os,sys\nos.execvp(sys.argv[1], sys.argv[1:])\n')
            routes = root / 'graphics-routes.env'
            cmdline = root / 'cmdline'
            cmdline.write_text('root=/dev/vda limen.api_profile_d3d11=dxvk-kosmickrisp\n')
            helper = root / 'proton-run'
            helper.write_text(self.launcher_source(root)
                .replace('/opt/limen/proton', str(proton))
                .replace('/usr/local/bin/proton-loader-watch', str(watch))
                .replace('/usr/local/lib/limen/graphics-profile-env', str(profile))
                .replace('/mnt/mac/Shared/LimenSettings/graphics-routes.env', str(routes))
                .replace('/proc/cmdline', str(cmdline)))
            program = root / 'game.exe'
            program.touch()
            for contents, launch, expected in [
                # No file: the boot route.
                (None, 'dxvk-kosmickrisp', 'dxvk-kosmickrisp'),
                # Settings switched D3D11 to DXMT while the VM ran.
                ('# desktop=ZinkVenusKosmickrisp\nLIMEN_API_D3D11_PROFILE=dxmt\n',
                 'dxvk-kosmickrisp', 'dxmt'),
                # A route the launch chose itself wins over the file.
                ('LIMEN_API_D3D11_PROFILE=dxmt\n', 'dxvk-moltenvk', 'dxvk-moltenvk'),
                # Malformed settings stop the launch instead of keeping an
                # older route that isn't selected.
                ('LIMEN_API_D3D11_PROFILE=dx;mt\n', 'dxvk-kosmickrisp', 'dxvk-kosmickrisp'),
            ]:
                with self.subTest(contents=contents, launch=launch):
                    if contents is None:
                        routes.unlink(missing_ok=True)
                    else:
                        routes.write_text(contents)
                    env = {'PATH': fixture_path, 'HOME': temporary,
                           'LIMEN_GAME_API': 'd3d11',
                           'LIMEN_API_D3D11_PROFILE': launch,
                           'STEAM_COMPAT_DATA_PATH': str(root / 'prefix'),
                           'STEAM_COMPAT_CLIENT_INSTALL_PATH': str(root / 'steam')}
                    result = subprocess.run(['sh', str(helper), str(program)],
                                            env=env, capture_output=True, text=True)
                    if contents and 'dx;mt' in contents:
                        self.assertEqual(result.returncode, 2)
                        self.assertIn('actual=none:reason=invalid-settings-profile', result.stderr)
                        continue
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip(), expected)
            # An empty value removes a route, as a missing boot parameter does.
            cmdline.write_text('limen.api_profile_d3d12=vkd3d-proton\n')
            routes.write_text('LIMEN_API_D3D12_PROFILE=\n')
            result = subprocess.run(
                ['sh', str(helper), str(program)],
                env={'PATH': fixture_path, 'HOME': temporary,
                     'LIMEN_GAME_API': 'd3d12', 'LIMEN_API_D3D12_PROFILE': 'vkd3d-proton',
                     'STEAM_COMPAT_DATA_PATH': str(root / 'prefix'),
                     'STEAM_COMPAT_CLIENT_INSTALL_PATH': str(root / 'steam')},
                capture_output=True, text=True)
            self.assertEqual(result.returncode, 2)
            self.assertIn('no-policy-for-api', result.stderr)

    def test_title_compatibility_options_are_isolated_and_launch_options_win(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            fixture_path = self.fixture_path(root)
            proton = root / 'proton'
            proton.mkdir()
            capture = ('import os,json\nprint("CHILD_ENV:" + json.dumps({key: os.environ.get(key) '
                       'for key in ("DXVK_CONFIG", "VKD3D_SHADER_MODEL", "VKD3D_FEATURE_LEVEL", '
                       '"VKD3D_CONFIG", "VKD3D_VULKAN_DEVICE")}))\n')
            (proton / 'proton').write_text(
                'import sys\nif sys.argv[1] == "runinprefix":\n' + textwrap.indent(capture, ' '))
            profile = root / 'profile'
            profile.write_text('limen_install_dxmt_prefix() { :; }\nlimen_install_d3d_routes() { :; }\n')
            watch = root / 'watch'
            watch.write_text('import os,sys\nos.execvp(sys.argv[1], sys.argv[1:])\n')
            cmdline = root / 'cmdline'
            routes = root / 'titles.json'
            helper = root / 'proton-run'
            helper.write_text(self.launcher_source(root)
                .replace('/opt/limen/proton', str(proton))
                .replace('/usr/local/bin/proton-loader-watch', str(watch))
                .replace('/usr/local/lib/limen/graphics-profile-env', str(profile))
                .replace('/proc/cmdline', str(cmdline))
                .replace('/mnt/mac/Shared/LimenSettings/graphics-routes.env', str(root / 'no-live'))
                .replace('/mnt/mac/Shared/LimenSettings/graphics-title-routes.json', str(routes)))
            helpers = root / 'helpers'
            (helpers / 'limen-title-routes').write_text(
                (ROOT / 'guest/runtime/limen-title-routes').read_text())
            # Only Wine itself is replaced. The real launcher and title reader
            # decide the exact environment passed into this fake Steam child.
            (helpers / 'limen-proton-steam').write_text(capture)
            profiles = dict.fromkeys(('LIMEN_API_' + api + '_PROFILE' for api in
                ('VULKAN', 'OPENGL', 'D3D8', 'D3D9', 'D3D10', 'D3D11', 'D3D12')), '')
            profiles['LIMEN_API_D3D11_PROFILE'] = 'dxvk-kosmickrisp'
            on = {'reported-gpu': 'nvidia-rtx-3070', 'd3d12-shader-model-66': True,
                  'd3d12-claimed-feature-level': '12_1'}
            off = {'reported-gpu': 'actual', 'd3d12-shader-model-66': False,
                   'd3d12-claimed-feature-level': 'actual'}
            boot = ('limen.reported_gpu=1002:73bf limen.d3d12_shader_model=6_6 '
                    'limen.d3d12_feature_level=12_0')
            keys = ('DXVK_CONFIG', 'VKD3D_SHADER_MODEL', 'VKD3D_FEATURE_LEVEL')
            nvidia = 'dxgi.customVendorId = 10de; dxgi.customDeviceId = 2484'
            amd = 'dxgi.customVendorId = 1002; dxgi.customDeviceId = 73bf'
            explicit = dict(zip(keys, ('player configuration', '6_5', '11_0')))
            cases = [
                ('title-only', '', '7', on, {}, (nvidia, '6_6', '12_1')),
                ('another-title', '', '8', on, {}, (None, None, None)),
                ('title-over-session', boot, '7', on, {}, (nvidia, '6_6', '12_1')),
                ('disable-session', boot, '7', off, {}, (None, None, None)),
                ('partial-title', boot, '7', {'reported-gpu': 'actual'}, {}, (None, '6_6', '12_0')),
                ('player-over-title', boot, '7', on, explicit,
                 (nvidia + '; player configuration', '6_5', '11_0')),
                ('player-over-off', boot, '7', off, explicit, tuple(explicit.values())),
                ('explicit-empty', boot, '7', on, dict.fromkeys(keys, ''), ('', '', '')),
                ('direct-session', boot, None, on, {}, (amd, '6_6', '12_0')),
            ]
            program = root / 'game.exe'
            program.touch()
            for label, boot_words, app_id, options, overrides, expected in cases:
                with self.subTest(case=label):
                    cmdline.write_text(boot_words + '\n')
                    routes.write_text(json.dumps(dict(schema_version=2, profiles=profiles,
                        titles={'7': dict(profiles=profiles, compatibility_options=options)})))
                    env = {
                        'PATH': fixture_path, 'HOME': temporary, 'LIMEN_GAME_API': 'd3d11',
                        'LIMEN_API_D3D11_PROFILE': 'dxvk-kosmickrisp',
                        'STEAM_COMPAT_DATA_PATH': str(root / 'prefix'),
                        'STEAM_COMPAT_CLIENT_INSTALL_PATH': str(root / 'steam'),
                        # Stale internal metadata must not become another
                        # process's title selection.
                        'LIMEN_TITLE_REPORTED_GPU': '8086:56a0',
                        'LIMEN_TITLE_D3D12_SHADER_MODEL': '6_6',
                        'LIMEN_TITLE_D3D12_FEATURE_LEVEL': '12_1',
                        **overrides,
                    }
                    command = ['sh', str(helper)]
                    if app_id is not None:
                        env['STEAM_COMPAT_APP_ID'] = app_id
                        command += ['--steam', 'run']
                    result = subprocess.run(command + [str(program)], env=env,
                                            capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    child = json.loads(next(line.removeprefix('CHILD_ENV:')
                        for line in result.stdout.splitlines() if line.startswith('CHILD_ENV:')))
                    self.assertEqual(tuple(child[key] for key in keys), expected)
                    self.assertIsNone(child['VKD3D_CONFIG'])
                    self.assertIsNone(child['VKD3D_VULKAN_DEVICE'])
                    if label == 'disable-session':
                        self.assertIn('option=reported-gpu:value=actual', result.stderr)
                        self.assertIn('option=d3d12-shader-model:value=off', result.stderr)
                        self.assertIn('option=d3d12-claimed-feature-level:value=actual', result.stderr)

            # Exercise the real shell/reader handoff, not just the merge helper:
            # GPL Off/On/Auto, compute Off/On, every GPU choice, and conflicting
            # or unrelated user keys. VKD3D tuning/device selection is independent
            # of the reported DXGI identity and remains byte-for-byte unchanged.
            from itertools import product
            from tools.tests.test_title_routes import snapshot_v3
            identities = {'actual': None, 'amd-rx-6800': ('1002', '73bf'),
                          'nvidia-rtx-3070': ('10de', '2484'), 'intel-arc-a770': ('8086', '56a0')}
            user_configs = [None, '', 'dxvk.hud = fps',
                            'dxgi.customVendorId = 1234', 'dxgi.customDeviceId = abcd',
                            'dxgi.customVendorId = 1002; dxgi.customDeviceId = 73bf',
                            'dxvk.enableGraphicsPipelineLibrary = Auto; '
                            'dxvk.enableComputePipelineLibrary = False; dxvk.hud = fps']
            profiles['LIMEN_API_D3D12_PROFILE'] = 'vkd3d-proton-kosmickrisp'
            for mode, fast, (gpu, pair), user in product(
                    ('off', 'on', 'auto'), (False, True), identities.items(), user_configs):
                with self.subTest(gpl=mode, compute=fast, gpu=gpu, user=user):
                    title = dict(profiles=profiles, compatibility_options={
                        'reported-gpu': gpu, 'd3d12-shader-model-66': True,
                        'd3d12-claimed-feature-level': '12_1'},
                        faster_shader_preparation=fast, background_shader_mode=mode)
                    routes.write_text(json.dumps(snapshot_v3(profiles, {'7': title},
                        options={'reported-gpu': 'amd-rx-6800'})))
                    env = {'PATH': fixture_path, 'HOME': temporary,
                           'LIMEN_GAME_API': 'd3d12', 'STEAM_COMPAT_APP_ID': '7',
                           'LIMEN_API_D3D12_PROFILE': 'vkd3d-proton-kosmickrisp',
                           'STEAM_COMPAT_DATA_PATH': str(root / 'prefix'),
                           'STEAM_COMPAT_CLIENT_INSTALL_PATH': str(root / 'steam'),
                           'VKD3D_CONFIG': '' if user == '' else 'no_upload_hvv,dxr',
                           'VKD3D_VULKAN_DEVICE': '' if user == '' else '0'}
                    if user is not None:
                        env['DXVK_CONFIG'] = user
                    result = subprocess.run(['sh', str(helper), '--steam', 'run', str(program)],
                                            env=env, capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    child = json.loads(next(line.removeprefix('CHILD_ENV:')
                        for line in result.stdout.splitlines() if line.startswith('CHILD_ENV:')))
                    expected = {'dxvk.enableGraphicsPipelineLibrary':
                                {'off': 'False', 'on': 'True', 'auto': 'Auto'}[mode],
                                'dxvk.enableComputePipelineLibrary': 'True' if fast else 'False'}
                    if pair:
                        expected.update(zip(('dxgi.customVendorId', 'dxgi.customDeviceId'), pair))
                    if user == '':
                        self.assertEqual(child['DXVK_CONFIG'], '')
                    else:
                        if user:
                            expected.update(entry.strip().split(' = ', 1) for entry in user.split(';'))
                            self.assertTrue(child['DXVK_CONFIG'].endswith(user))
                        entries = [entry.strip().split(' = ', 1) for entry in child['DXVK_CONFIG'].split(';')]
                        self.assertEqual(dict(entries), expected)
                        self.assertEqual(len(entries), len(expected))
                    self.assertEqual(child['VKD3D_CONFIG'], env['VKD3D_CONFIG'])
                    self.assertEqual(child['VKD3D_VULKAN_DEVICE'], env['VKD3D_VULKAN_DEVICE'])
                    self.assertEqual(child['VKD3D_SHADER_MODEL'], '6_6')
                    self.assertEqual(child['VKD3D_FEATURE_LEVEL'], '12_1')

            # A title without overrides must also receive a global GPU choice
            # alongside the global compilation defaults, not the stale boot IDs.
            env.pop('DXVK_CONFIG', None)
            for gpu, pair in identities.items():
                with self.subTest(global_gpu=gpu):
                    policy = snapshot_v3(profiles, options={'reported-gpu': gpu})
                    policy['compilation_defaults'] = {'faster_shader_preparation': True}
                    routes.write_text(json.dumps(policy))
                    result = subprocess.run(['sh', str(helper), '--steam', 'run', str(program)],
                                            env=env, capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    child = json.loads(next(line.removeprefix('CHILD_ENV:')
                        for line in result.stdout.splitlines() if line.startswith('CHILD_ENV:')))
                    expected = {'dxvk.enableGraphicsPipelineLibrary': 'False',
                                'dxvk.enableComputePipelineLibrary': 'True'}
                    if pair:
                        expected.update(zip(('dxgi.customVendorId', 'dxgi.customDeviceId'), pair))
                    self.assertEqual(dict(entry.strip().split(' = ', 1)
                                          for entry in child['DXVK_CONFIG'].split(';')), expected)
                    self.assertIsNone(child['VKD3D_SHADER_MODEL'])
                    self.assertIsNone(child['VKD3D_FEATURE_LEVEL'])

    def test_one_policy_generation_replaces_stale_env_and_keeps_explicit_denials(self):
        from tools.tests.test_title_routes import snapshot_v3

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            proton = root / 'proton'
            proton.mkdir()
            keys = ('LIMEN_GRAPHICS_PROFILE', 'LIMEN_VULKAN_LANE',
                    'LIMEN_GRAPHICS_POLICY_GENERATION', 'LIMEN_API_D3D9_PROFILE',
                    'LIMEN_API_D3D9_STATE', 'DXVK_CONFIG', 'VKD3D_SHADER_MODEL')
            capture = ('import os,json\nprint("CHILD_ENV:" + json.dumps({key: os.environ.get(key) '
                       'for key in ' + repr(keys) + '}))\n')
            (proton / 'proton').write_text(
                'import sys\nif sys.argv[1] == "runinprefix":\n' + textwrap.indent(capture, ' '))
            profile = root / 'profile'
            profile.write_text('limen_install_dxmt_prefix() { :; }\nlimen_install_d3d_routes() { :; }\n')
            watch = root / 'watch'
            watch.write_text('import os,sys\nos.execvp(sys.argv[1], sys.argv[1:])\n')
            cmdline = root / 'cmdline'
            cmdline.write_text('limen.api_profile_d3d11=dxvk-moltenvk limen.vulkan_lane=moltenvk '
                               'limen.reported_gpu=1002:73bf limen.d3d12_shader_model=6_6\n')
            live = root / 'old.env'
            # Must never be read together with the JSON generation.
            live.write_text('LIMEN_VULKAN_LANE=invalid\nLIMEN_API_D3D11_PROFILE=stale;invalid\n')
            routes = root / 'policy.json'
            helper = root / 'proton-run'
            helper.write_text(self.launcher_source(root)
                .replace('/opt/limen/proton', str(proton))
                .replace('/usr/local/bin/proton-loader-watch', str(watch))
                .replace('/usr/local/lib/limen/graphics-profile-env', str(profile))
                .replace('/proc/cmdline', str(cmdline))
                .replace('/mnt/mac/Shared/LimenSettings/graphics-routes.env', str(live))
                .replace('/mnt/mac/Shared/LimenSettings/graphics-title-routes.json', str(routes)))
            (root / 'helpers/limen-title-routes').write_text(
                (ROOT / 'guest/runtime/limen-title-routes').read_text())
            (root / 'helpers/limen-proton-steam').write_text(capture)
            profiles = dict.fromkeys(('LIMEN_API_' + api + '_PROFILE' for api in
                ('VULKAN', 'OPENGL', 'D3D8', 'D3D9', 'D3D10', 'D3D11', 'D3D12')), '')
            profiles['LIMEN_API_D3D11_PROFILE'] = 'dxvk-kosmickrisp'
            title = dict(profiles=dict(profiles, LIMEN_API_D3D11_PROFILE='dxvk-moltenvk'),
                         compatibility_options={'reported-gpu': 'nvidia-rtx-3070'})
            routes.write_text(json.dumps(snapshot_v3(profiles, {'7': title}, generation=9)))
            program = root / 'game.exe'
            program.touch()
            base = {'PATH': self.fixture_path(root), 'HOME': temporary,
                    'LIMEN_GAME_API': 'd3d11', 'LIMEN_API_D3D11_PROFILE': 'dxvk-moltenvk',
                    'STEAM_COMPAT_DATA_PATH': str(root / 'prefix'),
                    'STEAM_COMPAT_CLIENT_INSTALL_PATH': str(root / 'steam')}
            cases = [
                ({}, [], 'dxvk-kosmickrisp', None),
                ({'LIMEN_API_D3D11_PROFILE': 'dxmt'}, [], 'dxmt', None),
                ({'STEAM_COMPAT_APP_ID': '7'}, ['--steam', 'run'], 'dxvk-moltenvk',
                 'dxgi.customVendorId = 10de; dxgi.customDeviceId = 2484'),
            ]
            for override, arguments, expected_route, expected_gpu in cases:
                with self.subTest(override=override):
                    result = subprocess.run(['sh', str(helper)] + arguments + [str(program)],
                                            env=base | override, text=True, capture_output=True)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    child = json.loads(next(line.removeprefix('CHILD_ENV:')
                        for line in result.stdout.splitlines() if line.startswith('CHILD_ENV:')))
                    self.assertEqual(child['LIMEN_GRAPHICS_PROFILE'], expected_route)
                    self.assertEqual(child['LIMEN_VULKAN_LANE'], 'kosmickrisp')
                    self.assertEqual(child['LIMEN_GRAPHICS_POLICY_GENERATION'], '9')
                    self.assertEqual(child['LIMEN_API_D3D9_PROFILE'], '')
                    self.assertEqual(child['LIMEN_API_D3D9_STATE'], 'unsupported')
                    # Schema 3 always carries the selected GPL policy. GPU
                    # identity still has to reach the same child alongside it.
                    expected_config = {'dxvk.enableGraphicsPipelineLibrary = False'}
                    if expected_gpu:
                        expected_config.update(expected_gpu.split('; '))
                    self.assertEqual(set(child['DXVK_CONFIG'].split('; ')), expected_config)
                    self.assertIsNone(child['VKD3D_SHADER_MODEL'])

            profiles['LIMEN_API_D3D11_PROFILE'] = ''
            routes.write_text(json.dumps(snapshot_v3(profiles, generation=10)))
            result = subprocess.run(['sh', str(helper), str(program)],
                                    env=base, text=True, capture_output=True)
            self.assertEqual(result.returncode, 2)
            self.assertIn('no-policy-for-api', result.stderr)
            self.assertNotIn('CHILD_ENV:', result.stdout)
            routes.write_text('{"schema_version": 99}')
            result = subprocess.run(['sh', str(helper), str(program)],
                                    env=base, text=True, capture_output=True)
            self.assertEqual(result.returncode, 2)
            self.assertIn('policy-reader-failed', result.stderr)
            self.assertNotIn('CHILD_ENV:', result.stdout)

    def test_app_zink_desktop_rejects_a_game_only_guest_component(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = (ROOT / 'guest/runtime/graphics-profile-env').read_text()
            profile = root / 'graphics-profile-env'
            profile.write_text(source.replace('/opt/limen', str(root)))
            result = subprocess.run(
                ['sh', '-c', '. "$1"', 'profile-test', str(profile)],
                capture_output=True,
                text=True,
                env={
                    'PATH': os.environ['PATH'],
                    'LIMEN_GRAPHICS_PROFILE': 'opengl-zink-kosmickrisp',
                    'LIMEN_VULKAN_LANE': 'kosmickrisp',
                    'LIMEN_VULKAN_LANE_QUALIFIED': '1',
                    'LIMEN_REQUIRE_ZINK_DESKTOP': '1',
                },
            )
            self.assertEqual(result.returncode, 2)
            self.assertIn('desktop-zink-artifacts-required', result.stderr)
            self.assertNotIn('LIMEN_ZINK_COMPONENT:', result.stdout)

    def test_explicit_desktop_api_preserves_selected_zink_gl(self):
        # Wine explorer can use GL even when the game is known to use D3D.
        # Execute the real launcher and route selector, then inspect the
        # environment inherited by the launched child. No graphics API runs.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            fixture_path = self.fixture_path(root)
            proton = root / 'proton'
            proton.mkdir()
            (proton / 'proton').write_text(
                'import os,sys,json\n'
                'if sys.argv[1] == "runinprefix":\n'
                ' print("CHILD_ENV:" + json.dumps({key: os.environ.get(key) for key in '
                '("GALLIUM_DRIVER", "MESA_LOADER_DRIVER_OVERRIDE", "LD_LIBRARY_PATH", '
                '"LIBGL_DRIVERS_PATH", "VK_DRIVER_FILES", "VN_LIMEN_HOST_LANE", '
                '"LIMEN_PROCESS_APIS", "LIMEN_D3D11_DEVICE", "LIMEN_D3D12_DEVICE")}))\n')
            zink = root / 'zink'
            zink.mkdir()
            lock = zink / 'build.lock'
            lock.write_text('fixture-only; no executable graphics libraries\n')
            (zink / 'artifacts.sha256').write_text(
                hashlib.sha256(lock.read_bytes()).hexdigest() + '  ' + str(lock) + '\n')
            library = zink / 'lib/aarch64-linux-gnu'
            (library / 'dri').mkdir(parents=True)
            profile = root / 'profile'
            profile.write_text(
                (ROOT / 'guest/runtime/graphics-profile-env').read_text()
                .replace('/opt/limen/zink', str(zink)) +
                # Prefix installation is independent of route selection.
                '\nlimen_install_dxmt_prefix() { :; }\n'
                'limen_install_d3d_routes() { :; }\n')
            watch = root / 'watch'
            watch.write_text('import os,sys\nos.execvp(sys.argv[1], sys.argv[1:])\n')
            cmdline = root / 'cmdline'
            cmdline.write_text('')
            helper = root / 'proton-run'
            helper.write_text(self.launcher_source(root)
                .replace('/opt/limen/proton', str(proton))
                .replace('/usr/local/bin/proton-loader-watch', str(watch))
                .replace('/usr/local/lib/limen/graphics-profile-env', str(profile))
                .replace('/proc/cmdline', str(cmdline))
                .replace('/mnt/mac/Shared/LimenSettings/graphics-routes.env',
                         str(root / 'no-live-settings')))
            program = root / 'game.exe'
            program.touch()
            for api, family in [('d3d11', 'dxvk'), ('d3d12', 'vkd3d-proton')]:
                for lane in ('kosmickrisp', 'moltenvk'):
                    with self.subTest(api=api, lane=lane):
                        env = {
                            'PATH': fixture_path, 'HOME': temporary,
                            'STEAM_COMPAT_DATA_PATH': str(root / 'prefix'),
                            'STEAM_COMPAT_CLIENT_INSTALL_PATH': str(root / 'steam'),
                            'LIMEN_GAME_API': api,
                            'LIMEN_DESKTOP_PROFILE': 'opengl-zink-kosmickrisp',
                            'LIMEN_API_OPENGL_PROFILE': 'opengl-zink-kosmickrisp',
                            'LIMEN_API_D3D11_PROFILE': 'dxvk-kosmickrisp',
                            'LIMEN_API_D3D12_PROFILE': 'vkd3d-proton-kosmickrisp',
                            'LIMEN_VULKAN_LANE': 'kosmickrisp',
                            'LIMEN_VULKAN_LANE_QUALIFIED': '1',
                            'LIMEN_PROCESS_APIS': 'opengl',
                            'GALLIUM_DRIVER': 'zink',
                            'MESA_LOADER_DRIVER_OVERRIDE': 'zink',
                            'LD_LIBRARY_PATH': str(library),
                        }
                        env['LIMEN_API_' + api.upper() + '_PROFILE'] = family + '-' + lane
                        result = subprocess.run(['sh', str(helper), str(program)],
                            env=env, capture_output=True, text=True)
                        self.assertEqual(result.returncode, 0, result.stderr)
                        child = json.loads(next(line.removeprefix('CHILD_ENV:')
                            for line in result.stdout.splitlines()
                            if line.startswith('CHILD_ENV:')))
                        self.assertEqual(child['GALLIUM_DRIVER'], 'zink')
                        self.assertEqual(child['MESA_LOADER_DRIVER_OVERRIDE'], 'zink')
                        self.assertEqual(child['LD_LIBRARY_PATH'], str(library))
                        self.assertEqual(child['LIBGL_DRIVERS_PATH'], str(library / 'dri'))
                        self.assertEqual(child['VK_DRIVER_FILES'],
                                         '/usr/share/vulkan/icd.d/virtio_icd.json')
                        self.assertEqual(child['VN_LIMEN_HOST_LANE'], lane)
                        self.assertEqual(child['LIMEN_PROCESS_APIS'], api)
                        self.assertEqual(child['LIMEN_' + api.upper() + '_DEVICE'], lane)

    def test_game_child_clears_desktop_renderer_without_mutating_parent(self):
        result = subprocess.run(
            ["sh", "-c", '''
                LIMEN_GRAPHICS_PROFILE=opengl-virgl
                . "$1" >/dev/null
                export GALLIUM_DRIVER MESA_LOADER_DRIVER_OVERRIDE
                (
                    LIMEN_GRAPHICS_PROFILE=dxvk-moltenvk
                    . "$1" >/dev/null
                    test "${GALLIUM_DRIVER-unset}" = unset
                    test "${MESA_LOADER_DRIVER_OVERRIDE-unset}" = unset
                    test "$WINEDLLOVERRIDES" = 'd3d9,d3d10core,d3d11,dxgi=n'
                ) || exit 1
                test "$GALLIUM_DRIVER" = virgl
                test "${WINEDLLOVERRIDES-unset}" = unset
            ''', "profile-test", str(ROOT / "guest/runtime/graphics-profile-env")],
            capture_output=True, text=True,
            env={"PATH": os.environ["PATH"], "LIMEN_VULKAN_LANE": "moltenvk"},
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_game_helper_never_borrows_d3d11_policy_for_unconfigured_api(self):
        with tempfile.TemporaryDirectory() as temporary:
            program = Path(temporary) / "game.exe"
            program.write_bytes(b"fixture")
            result = subprocess.run(
                ["sh", str(ROOT / "guest/runtime/proton-run"), str(program)],
                env={"PATH": os.environ["PATH"], "HOME": temporary,
                     "LIMEN_GAME_API": "d3d12", "LIMEN_GAME_GRAPHICS_PROFILE": "dxvk-moltenvk"},
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 2)
            self.assertIn("no-policy-for-api", result.stderr)
            self.assertFalse((Path(temporary) / "build").exists())
