
try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from importlib.machinery import SourceFileLoader
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

loader = SourceFileLoader('steam_policy', str(Path(__file__).resolve().parents[2] / 'guest/runtime/limen-steam-policy'))
policy = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
loader.exec_module(policy)


class SteamPolicyTests(unittest.TestCase):
    def test_replay_from_the_system_copy_keeps_proton_runs_own_profile(self):
        # Run with Limen replays recorded shaders through /usr/local/bin, which
        # has no graphics-profile-env; the Steam tool directory has one.
        source = Path(policy.__file__).read_bytes()
        original_read_text = Path.read_text

        def read_text(path, *args, **kwargs):
            if str(path) == '/proc/cmdline':
                return 'limen.vulkan_lane=kosmickrisp'
            return original_read_text(path, *args, **kwargs)

        with tempfile.TemporaryDirectory() as directory:
            for steam_tool in (False, True):
                tool = Path(directory) / ('steam-compat' if steam_tool else 'bin')
                tool.mkdir()
                (tool / 'limen-steam-policy').write_bytes(source)
                (tool / 'steam-runtime-packages.json').write_bytes(
                    (Path(policy.__file__).resolve().parents[2] / 'config/steam-runtime-packages.json').read_bytes())
                (tool / 'limen-game-diagnostics').write_bytes(
                    Path(policy.__file__).with_name('limen-game-diagnostics').read_bytes())
                if steam_tool:
                    (tool / 'graphics-profile-env').write_text('')
                copy_loader = SourceFileLoader('steam_policy_copy', str(tool / 'limen-steam-policy'))
                copy = importlib.util.module_from_spec(importlib.util.spec_from_loader(copy_loader.name, copy_loader))
                copy_loader.exec_module(copy)
                with patch.object(copy.os, 'execve') as execve, \
                        patch.object(copy.sys, 'argv', ['limen-steam-policy', 'replay', 'exe-1', 'replayer']), \
                        patch.dict(copy.os.environ, {'LIMEN_STEAM_TOOL_ROOT': '/usr/local/bin'}), \
                        patch.object(Path, 'read_text', read_text):
                    copy.main()
                environment = execve.call_args.args[2]
                if steam_tool:
                    self.assertEqual(environment['LIMEN_STEAM_TOOL_ROOT'], str(tool.resolve()))
                else:
                    self.assertFalse('LIMEN_STEAM_TOOL_ROOT' in environment,
                                     environment.get('LIMEN_STEAM_TOOL_ROOT'))

    def test_linux_choice_honors_required_container_and_remove_returns_to_windows(self):
        from tools.tests.test_steam_builds import metadata
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'Steam'
            path = root / 'appcache/appinfo.vdf'
            path.parent.mkdir(parents=True)
            path.write_bytes(metadata(41, mappings={
                '1': {'platform': 'linux', 'tool': 'SteamLinuxRuntime_sniper', 'priority': 101},
            }, appid=440))
            with patch.object(policy.subprocess, 'run') as process:
                process.return_value.returncode = 1
                policy.enforce(root, ('440', 'linux'))
                config = root / 'config/config.vdf'
                # Limen's tool keeps sniper and adds the app's own Settings.
                self.assertIn('"limen-linux-sniper"', config.read_text())
                before = config.read_bytes()
                policy.enforce(root)
                self.assertEqual(config.read_bytes(), before)
                # This native runtime override was made inside Steam, outside
                # the managed per-title list. Removal must still reset it.
                config.write_text(config.read_text().replace('limen-linux-sniper',
                                                             'steamlinuxruntime_sniper'))
                state = root.parent / 'linux-games.json'
                state.write_text(json.dumps(dict(schema_version=1, generation='a' * 32,
                                                installed=None, versions={})))
                with patch.object(policy, 'LINUX_GAMES', state):
                    policy.configure_linux_games(root)
                tree = policy.parse(config.read_text())
                for key in policy.PATH:
                    tree = policy.find(tree, key)[1]
                self.assertEqual(policy.find(policy.find(tree, '440')[1], 'name')[1], policy.TOOL)

    def test_linux_package_generation_keeps_overrides_and_removal_resets_all_native_games(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'Steam'
            settings = Path(temporary) / 'settings/linux-games.json'
            settings.parent.mkdir()
            provider = settings.parent / ('linux-games/versions/' + 'a' * 64) / 'graphics_provider.json'
            provider.parent.mkdir(parents=True)
            provider.write_text('{}')
            state = dict(schema_version=1, generation='b' * 32, installed='a' * 64,
                         versions={'380840': 'linux', '440': 'windows'})
            settings.write_text(json.dumps(state))
            with patch.object(policy, 'LINUX_GAMES', settings), patch.object(policy.subprocess, 'run') as process:
                process.return_value.returncode = 1
                policy.configure_linux_games(root)
                config = root / 'config/config.vdf'
                self.assertIn('"native"', config.read_text())
                # Later player changes survive the same acknowledged generation.
                policy.enforce(root, ('440', 'linux'))
                before = config.read_bytes()
                policy.configure_linux_games(root)
                self.assertEqual(config.read_bytes(), before)
                # Remove resets both managed and manually selected native games.
                state.update(generation='c' * 32, installed=None, versions={'380840': 'windows', '440': 'windows'})
                settings.write_text(json.dumps(state))
                policy.configure_linux_games(root)
                tree = policy.parse(config.read_text())
                for key in policy.PATH:
                    tree = policy.find(tree, key)[1]
                for appid in ('380840', '440'):
                    self.assertEqual(policy.find(policy.find(tree, appid)[1], 'name')[1], policy.TOOL)
                process.return_value.returncode = 0
                state.update(generation='d' * 32)
                settings.write_text(json.dumps(state))
                with self.assertRaisesRegex(ValueError, 'Steam must exit'):
                    policy.configure_linux_games(root)

    def test_reviewed_windows_arguments_preserve_user_options_and_exclude_linux(self):
        user = ['waitforexitandrun', '/games/tf_win64.exe', '-steam', '+foo', 'quoted option']
        self.assertEqual(policy.windows_arguments(user, {'SteamAppId': '440'}), [*user, '-insecure'])
        self.assertEqual(user[-1], 'quoted option')
        explicit = [*user, '-insecure']
        self.assertEqual(policy.windows_arguments(explicit, {'SteamAppId': '440'}), explicit)
        for arguments, env in ((user, {'SteamAppId': '380840'}),
                               (['run', '/games/tf_linux64', '-steam'], {'SteamAppId': '440'}),
                               (['getcompatpath', '/games/tf_win64.exe'], {'SteamAppId': '440'})):
            self.assertEqual(policy.windows_arguments(arguments, env), arguments)

    def test_relocated_steam_tool_loads_its_adjacent_package_catalogue(self):
        with tempfile.TemporaryDirectory() as temporary:
            tool = Path(temporary) / 'compat-tool'
            tool.mkdir()
            source = tool / 'limen-steam-policy'
            source.write_text(Path(loader.path).read_text())
            data = tool / 'steam-runtime-packages.json'
            data.write_text(json.dumps({'native': ['9999999'], 'library_only': []}))
            relocated_loader = SourceFileLoader('relocated_steam_policy', str(source))
            relocated = importlib.util.module_from_spec(
                importlib.util.spec_from_loader(relocated_loader.name, relocated_loader))
            relocated_loader.exec_module(relocated)
            self.assertEqual(relocated.NATIVE_TOOLS, {'9999999'})
            self.assertEqual(relocated._tools_file, data.resolve())

    def test_mapping_preserves_unrelated_bytes_and_other_app_metadata(self):
        text = '// untouched comment\n"InstallConfigStore" { "Software" { "Valve" { "Steam" {\n' \
            '"AccountSecret" "never logged"\n"CompatToolMapping" { "0" { "name" "other" } ' \
            '"2938050" { "name" "old" "config" "wined3d" "priority" "1" "extra" "kept" } ' \
            '"999" { "name" "uninstalled" } }\n"tail" "stay"\n} } } }\n'
        updated = policy.enforce_text(text, {'2938050', '2249600'})
        self.assertEqual(updated.split('"CompatToolMapping"')[0], text.split('"CompatToolMapping"')[0])
        self.assertEqual(updated.split('"tail"')[1], text.split('"tail"')[1])
        self.assertIn('"extra"\t"kept"', updated)
        self.assertIn('"name"\t"uninstalled"', updated)
        self.assertEqual(updated.count(policy.TOOL), 3)
        self.assertEqual(policy.enforce_text(updated, {'2938050', '2249600'}), updated)
        policy.parse(updated)

    def test_missing_nested_objects_and_invalid_config(self):
        for text in ('', '"InstallConfigStore" { "Other" "kept" }'):
            updated = policy.enforce_text(text, {'123'})
            policy.parse(updated)
            self.assertEqual(updated.count(policy.TOOL), 2)
        for text in ('"a" {', '"a" "x" "A" "y"', '"InstallConfigStore" "scalar"'):
            with self.assertRaises(ValueError):
                policy.enforce_text(text, {'123'})

    def test_installed_external_library_and_atomic_backup(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / 'Steam'
            external = Path(directory) / 'Library'
            (root / 'steamapps').mkdir(parents=True)
            (external / 'steamapps').mkdir(parents=True)
            (root / 'steamapps/appmanifest_2938050.acf').touch()
            (external / 'steamapps/appmanifest_2249600.acf').touch()
            (root / 'steamapps/libraryfolders.vdf').write_text('"libraryfolders" { "1" { "path" "' + str(external) + '" } }')
            self.assertEqual(policy.installed_ids(root), {'2938050', '2249600'})
            config = root / 'config/config.vdf'
            config.parent.mkdir()
            config.write_text('// retained\n')
            config.chmod(0o600)
            with patch.object(policy.subprocess, 'run') as run:
                run.return_value.returncode = 1
                policy.enforce(root)
                updated = config.read_bytes()
                policy.enforce(root)
                self.assertEqual(config.read_bytes(), updated)
                backup, = config.parent.glob('*.bak')
                self.assertEqual(backup.read_text(), '// retained\n')
                self.assertEqual(config.stat().st_mode & 0o777, 0o600)
                run.return_value.returncode = 0
                policy.enforce(root)
                self.assertEqual(config.read_bytes(), updated)
                config.unlink()
                config.symlink_to(backup)
                run.return_value.returncode = 1
                with self.assertRaises(ValueError):
                    policy.enforce(root)

    def test_malformed_title_is_skipped_without_losing_valid_title_settings(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'steamapps').mkdir()
            broken = root / 'steamapps/appmanifest_111.acf'
            broken_bytes = b'"AppState" { "name" "manifest-content-must-not-be-logged"'
            broken.write_bytes(broken_bytes)
            (root / 'steamapps/appmanifest_222.acf').write_text(
                '"AppState" { "appid" "222" "installdir" "Valid title" }')
            config = root / 'config/config.vdf'
            config.parent.mkdir()
            config.write_text('"InstallConfigStore" { "Software" { "Valve" { "Steam" {'
                              '"AccountSecret" "account-content-must-not-be-logged"'
                              '"CompatToolMapping" {'
                              '"111" { "name" "existing-tool" "config" "unchanged" }'
                              '"222" { "name" "' + policy.DIAGNOSTICS_TOOL + '" '
                              '"config" "saved-config" "priority" "250" "extra" "saved-setting" }'
                              '} "LaunchOptions" "saved-launch-options" } } } }')
            original = config.read_text()
            with patch.object(policy.subprocess, 'run') as run, patch('sys.stderr', new_callable=io.StringIO) as stderr:
                run.return_value.returncode = 1
                policy.enforce(root)
            warning = stderr.getvalue()
            self.assertEqual(warning.count('LIMEN_STEAM_POLICY_SKIPPED_TITLE:'), 1)
            self.assertIn('appid=111:', warning)
            self.assertIn(str(broken), warning)
            self.assertIn('repair or restore this title manifest, then restart Steam', warning)
            self.assertIn(':installed=1', warning)
            self.assertNotIn('manifest-content-must-not-be-logged', warning)
            self.assertNotIn('account-content-must-not-be-logged', warning)
            self.assertEqual(broken.read_bytes(), broken_bytes)
            updated = config.read_text()
            self.assertIn('"LaunchOptions" "saved-launch-options"', updated)
            before, after = policy.parse(original), policy.parse(updated)
            for key in policy.PATH:
                before, after = policy.find(before, key)[1], policy.find(after, key)[1]
            fields = lambda tree, appid: [(key, value) for key, value, *_ in policy.find(tree, appid)[1]]
            self.assertEqual(fields(after, '222'), fields(before, '222'))
            self.assertEqual(fields(after, '111'), fields(before, '111'))
            self.assertEqual(policy.find(policy.find(after, '0')[1], 'name')[1], policy.TOOL)

    def test_malformed_global_config_still_prevents_policy_update(self):
        for invalid in ('config/config.vdf', 'steamapps/libraryfolders.vdf'):
            with self.subTest(invalid=invalid), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / 'steamapps').mkdir()
                (root / 'steamapps/appmanifest_222.acf').write_text('"AppState" { "appid" "222" }')
                config = root / 'config/config.vdf'
                config.parent.mkdir()
                config.write_text('// preserve global config\n')
                (root / invalid).write_text('"unclosed-global-object" {')
                original = config.read_bytes()
                with patch.object(policy.subprocess, 'run') as run:
                    run.return_value.returncode = 1
                    with self.assertRaises(ValueError):
                        policy.enforce(root)
                self.assertEqual(config.read_bytes(), original)
                self.assertEqual(list(config.parent.glob('*.bak')), [])

    def test_environment_wrappers_cannot_select_a_translator(self):
        environment = dict(PROTON_USE_WINED3D='1', PROTON_DXVK_D3D8='0', WINEDLLOVERRIDES='d3d11=b',
                           LIMEN_API_D3D11_PROFILE='dxmt', VN_LIMEN_HOST_LANE='moltenvk',
                           LD_PRELOAD='bad.so', NPT_BACKEND='metal', NPT_D3D11_LIBRARY_PATH='/bad.so',
                           VKD3D_SHADER_CACHE_PATH='/shared', DXVK_STATE_CACHE_PATH='/shared',
                           PROTON_LOG='1', DXVK_HUD='fps', PROTON_NO_FSYNC='1',
                           STEAM_COMPAT_CONFIG='wined3d,nod3d11,nofsync')
        tuning = dict(DXVK_CONFIG='dxgi.customVendorId = 1002', DXVK_CONFIG_FILE='/game/dxvk.conf',
                      VKD3D_CONFIG='dxr', VKD3D_FEATURE_LEVEL='12_0', VN_DEBUG='init', NPT_DEBUG='profile')
        result = policy.sanitize(environment | tuning)
        notices = result.pop('LIMEN_GRAPHICS_ROUTE_NOTICES')
        self.assertIn('requested=external-environment:actual=saved-route-policy', notices)
        self.assertIn('LIMEN_GRAPHICS_USER_TUNING:variable=DXVK_CONFIG\n', notices)
        self.assertNotIn('USER_TUNING:variable=PROTON_LOG', notices)
        self.assertEqual(result, dict(PROTON_LOG='1', DXVK_HUD='fps', PROTON_NO_FSYNC='1',
                                      STEAM_COMPAT_CONFIG='nofsync', **tuning))

    def test_managed_title_configs_are_explicit_and_independent_of_game_cwd(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            config = root / 'config with spaces/limen/titles/230410'
            config.mkdir(parents=True)
            dxvk = config / 'warframe.conf'
            dxvk.write_text('dxgi.syncInterval = 1\n')
            (config / 'graphics.json').write_text(json.dumps(dict(
                schema_version=1, dxvk_config_file=dxvk.name, vkd3d_config='dxr,force_static_cbv')))
            tools = root / 'Steam/steamapps/common/Warframe/Tools'
            tools.mkdir(parents=True)
            (tools / 'dxvk.conf').write_text('wrong working-directory file\n')
            env = dict(HOME=str(root), XDG_CONFIG_HOME=str(root / 'config with spaces'),
                       STEAM_COMPAT_APP_ID='230410', SteamAppId='230410')
            previous = Path.cwd()
            try:
                os.chdir(tools)
                with patch('sys.stderr', new_callable=io.StringIO):
                    result = policy.title_config(env.copy())
                    unrelated = policy.title_config(dict(env, STEAM_COMPAT_APP_ID='7', SteamAppId='7'))
                    replay = policy.title_config(dict(env, STEAM_COMPAT_APP_ID='7', SteamAppId='7'), '230410')
            finally:
                os.chdir(previous)
            self.assertEqual(result['DXVK_CONFIG_FILE'], str(dxvk.resolve()))
            self.assertEqual(result['VKD3D_CONFIG'], 'dxr,force_static_cbv')
            self.assertEqual(replay['DXVK_CONFIG_FILE'], str(dxvk.resolve()))
            self.assertNotIn('DXVK_CONFIG_FILE', unrelated)
            self.assertNotIn('VKD3D_CONFIG', unrelated)
            for explicit in ('', '/deliberate/override.conf'):
                with patch('sys.stderr', new_callable=io.StringIO):
                    result = policy.title_config(dict(env, DXVK_CONFIG_FILE=explicit, VKD3D_CONFIG=''))
                self.assertEqual(result['DXVK_CONFIG_FILE'], explicit)
                self.assertEqual(result['VKD3D_CONFIG'], '')

    def test_drag_racing_c2_default_is_title_scoped_and_not_used_for_replay(self):
        with tempfile.TemporaryDirectory() as directory:
            env = dict(HOME=directory, STEAM_COMPAT_APP_ID='2249600', SteamAppId='2249600')
            result = policy.title_config(env.copy())
            self.assertEqual(result['JAVA_TOOL_OPTIONS'], '-XX:-TieredCompilation')
            self.assertNotIn('JAVA_TOOL_OPTIONS', env)
            self.assertFalse(any(key.startswith('FEX_') for key in result))
            for appid in ('7', '480', '22496000', ''):
                unrelated = dict(env, STEAM_COMPAT_APP_ID=appid, SteamAppId=appid)
                self.assertNotIn('JAVA_TOOL_OPTIONS', policy.title_config(unrelated))
            self.assertNotIn('JAVA_TOOL_OPTIONS', policy.title_config(env.copy(), '2249600'))
            with self.assertRaisesRegex(ValueError, 'app IDs disagree'):
                policy.title_config(dict(env, SteamAppId='7'))

    def test_explicit_java_launch_options_own_drag_racing_tuning(self):
        with tempfile.TemporaryDirectory() as directory:
            env = dict(HOME=directory, STEAM_COMPAT_APP_ID='2249600')
            for key in ('JAVA_TOOL_OPTIONS', '_JAVA_OPTIONS', 'JDK_JAVA_OPTIONS'):
                for value in ('', '-Xint', '-Xmx2g -XX:+TieredCompilation'):
                    explicit = dict(env, **{key: value})
                    self.assertEqual(policy.title_config(explicit.copy()), explicit)
            config = Path(directory) / '.config/limen/titles/2249600'
            config.mkdir(parents=True)
            (config / 'graphics.json').write_text(json.dumps(dict(schema_version=1, keep_launcher=True)))
            result = policy.title_config(env.copy())
            self.assertEqual(result['JAVA_TOOL_OPTIONS'], '-XX:-TieredCompilation')
            self.assertEqual(result['LIMEN_KEEP_LAUNCHER'], '1')

    def test_title_config_command_exports_drag_racing_default_to_the_shell(self):
        with tempfile.TemporaryDirectory() as directory:
            environment = dict(os.environ, HOME=directory, STEAM_COMPAT_APP_ID='2249600', SteamAppId='2249600')
            for key in ('JAVA_TOOL_OPTIONS', '_JAVA_OPTIONS', 'JDK_JAVA_OPTIONS', 'XDG_CONFIG_HOME'):
                environment.pop(key, None)
            command = subprocess.run([sys.executable, policy.__file__, 'title-config'],
                                     env=environment, capture_output=True, text=True, check=True)
            child = subprocess.run(['/bin/sh', '-c', command.stdout + '\nprintf "%s" "$JAVA_TOOL_OPTIONS"'],
                                   env=environment, capture_output=True, text=True, check=True)
            self.assertEqual(child.stdout, '-XX:-TieredCompilation')

    def test_keep_launcher_is_per_title_boolean_and_explicit_env_wins(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            config = root / '.config/limen/titles/12210'
            config.mkdir(parents=True)
            path = config / 'graphics.json'
            env = dict(HOME=str(root), STEAM_COMPAT_APP_ID='12210')
            for value in (True, False):
                path.write_text(json.dumps(dict(schema_version=1, keep_launcher=value)))
                result = policy.title_config(env.copy())
                self.assertEqual(result['LIMEN_KEEP_LAUNCHER'], '1' if value else '0')
                self.assertNotIn('LIMEN_KEEP_LAUNCHER', policy.title_config(
                    dict(env, STEAM_COMPAT_APP_ID='7')))
                explicit = policy.title_config(dict(env, LIMEN_KEEP_LAUNCHER='0'))
                self.assertEqual(explicit['LIMEN_KEEP_LAUNCHER'], '0')
            for invalid in ('true', 1, None):
                path.write_text(json.dumps(dict(schema_version=1, keep_launcher=invalid)))
                with self.assertRaisesRegex(ValueError, 'keep_launcher'):
                    policy.title_config(env.copy())

    def test_frame_timeline_is_opt_in_title_local_and_skips_replay(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            config = root / '.config/limen/titles/570'
            config.mkdir(parents=True)
            path = config / 'graphics.json'
            env = dict(HOME=str(root), STEAM_COMPAT_APP_ID='570')
            self.assertNotIn('LIMEN_FRAME_TIMELINE', policy.title_config(env.copy()))
            for value in (True, False):
                path.write_text(json.dumps(dict(schema_version=1, frame_timeline=value)))
                self.assertEqual(policy.title_config(env.copy())['LIMEN_FRAME_TIMELINE'], '1' if value else '0')
                self.assertEqual(policy.title_config(dict(env, LIMEN_FRAME_TIMELINE='0'))['LIMEN_FRAME_TIMELINE'], '0')
                self.assertNotIn('LIMEN_FRAME_TIMELINE', policy.title_config(dict(env, STEAM_COMPAT_APP_ID='7')))
                self.assertNotIn('LIMEN_FRAME_TIMELINE', policy.title_config(env.copy(), '570'))
            for value in ('true', 1, None):
                path.write_text(json.dumps(dict(schema_version=1, frame_timeline=value)))
                with self.assertRaisesRegex(ValueError, 'frame_timeline'):
                    policy.title_config(env.copy())

    def test_managed_title_configs_fail_clearly_and_never_treat_options_as_a_filename(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            config = root / '.config/limen/titles/230410'
            config.mkdir(parents=True)
            path = config / 'graphics.json'
            env = dict(HOME=str(root), STEAM_COMPAT_APP_ID='230410')
            for invalid in (
                    dict(schema_version=1, dxvk_config_file='missing.conf'),
                    dict(schema_version=1, dxvk_config_file='.'),
                    dict(schema_version=1, dxvk_config_file=''),
                    dict(schema_version=1, vkd3d_config=['dxr']),
                    dict(schema_version=True), dict(schema_version=2),
                    dict(schema_version=1, unsupported='x')):
                with self.subTest(config=invalid):
                    path.write_text(json.dumps(invalid))
                    with self.assertRaises(ValueError):
                        policy.title_config(env.copy())
            path.write_text(json.dumps(dict(schema_version=1, vkd3d_config='no_upload_hvv,dxr')))
            with patch('sys.stderr', new_callable=io.StringIO):
                result = policy.title_config(env.copy())
            self.assertEqual(result['VKD3D_CONFIG'], 'no_upload_hvv,dxr')
            with self.assertRaisesRegex(ValueError, 'app IDs disagree'):
                policy.title_config(dict(env, SteamAppId='7'))
            with self.assertRaisesRegex(ValueError, 'absolute'):
                policy.title_config(dict(env, XDG_CONFIG_HOME='relative'))

    def test_normal_launch_drops_msc_dumps_but_diagnostics_preserve_them(self):
        for extra, preserved in (({}, False), ({'LIMEN_CRASH_DIAGNOSTICS': '0'}, False),
                                 ({'LIMEN_CRASH_DIAGNOSTICS': '1'}, True),
                                 ({'LIMEN_MSC_CAPTURE_SESSION': 'deliberate-capture'}, True)):
            with self.subTest(extra=extra), patch('sys.stderr', new_callable=io.StringIO):
                result = policy.sanitize(dict(LIMEN_KK_MSC_DUMP_DIR='/private/dumps', **extra))
            self.assertEqual('LIMEN_KK_MSC_DUMP_DIR' in result, preserved)
            self.assertNotIn('/private/dumps', result.get('LIMEN_GRAPHICS_ROUTE_NOTICES', ''))

    def test_native_runtime_tools_are_not_reconfigured_as_windows_games(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'steamapps').mkdir()
            for appid in ('2938050', '4185400', '1493710'):
                (root / f'steamapps/appmanifest_{appid}.acf').write_text('"AppState" { "appid" "'+appid+'" }')
            self.assertEqual(policy.installed_ids(root), {'2938050'})
            self.assertEqual(policy.installed_ids(root, tools=True), {'4185400', '1493710'})
            text = '"InstallConfigStore" { "Software" { "Valve" { "Steam" { "CompatToolMapping" {' \
                '"4185400" { "name" "'+policy.TOOL+'" } "1493710" { "name" "user-tool" } } } } } }'
            updated = policy.enforce_text(text, {'2938050'}, policy.NATIVE_TOOLS)
            self.assertIn('4185400', updated)
            self.assertIn('"name"\t"user-tool"', updated)
            self.assertEqual(updated.count(policy.TOOL), 2)  # global + game
            tree = policy.parse(updated)
            for key in policy.PATH:
                tree = policy.find(tree, key)[1]
            self.assertEqual(policy.find(policy.find(tree, '0')[1], 'priority')[1], '250')
            self.assertEqual(policy.find(policy.find(tree, '4185400')[1], 'name')[1], 'native')
            self.assertEqual(policy.find(policy.find(tree, '2938050')[1], 'priority')[1], '250')

    def test_a_games_diagnostics_choice_survives_and_is_undone_for_tools(self):
        text = '"InstallConfigStore" { "Software" { "Valve" { "Steam" { "CompatToolMapping" {' \
            '"0" { "name" "'+policy.DIAGNOSTICS_TOOL+'" } ' \
            '"2231770" { "name" "'+policy.DIAGNOSTICS_TOOL+'" "config" "" "priority" "250" } ' \
            '"4185400" { "name" "'+policy.DIAGNOSTICS_TOOL+'" } } } } } }'
        updated = policy.enforce_text(text, {'2231770', '2738000'}, policy.NATIVE_TOOLS)
        tree = policy.parse(updated)
        for key in policy.PATH:
            tree = policy.find(tree, key)[1]
        name = lambda appid: policy.find(policy.find(tree, appid)[1], 'name')[1]
        self.assertEqual(name('2231770'), policy.DIAGNOSTICS_TOOL)
        self.assertEqual(name('2738000'), policy.TOOL)
        self.assertEqual(name('0'), policy.TOOL)  # never a session-wide default
        self.assertEqual(name('4185400'), 'native')
        self.assertEqual(policy.enforce_text(updated, {'2231770', '2738000'}, policy.NATIVE_TOOLS), updated)

    def test_windows_wildcard_preserves_player_choices_and_protects_dependencies(self):
        text = '"InstallConfigStore" { "Software" { "Valve" { "Steam" { "CompatToolMapping" {' \
            '"380840" { "name" "native" "config" "saved" "priority" "250" } ' \
            '"440" { "name" "custom-proton" "config" "nofsync" "priority" "250" } ' \
            '"570" { "name" "native" "priority" "80" } ' \
            '"3127680" { "name" "native" "priority" "75" } } } } } }'
        updated = policy.enforce_text(text, {'380840', '440', '570'}, policy.NATIVE_TOOLS)
        tree = policy.parse(updated)
        for key in policy.PATH:
            tree = policy.find(tree, key)[1]
        entry = lambda appid, field: policy.find(policy.find(tree, appid)[1], field)[1]
        self.assertEqual(entry('0', 'priority'), '250')
        self.assertEqual(entry('380840', 'name'), 'native')
        self.assertEqual(entry('380840', 'config'), 'saved')
        self.assertEqual(entry('440', 'name'), 'custom-proton')
        self.assertEqual(entry('440', 'config'), 'nofsync')
        self.assertEqual(entry('570', 'name'), policy.TOOL)
        for appid in policy.NATIVE_TOOLS:
            self.assertEqual(entry(appid, 'name'), 'native')
            self.assertEqual(entry(appid, 'priority'), '250')
        self.assertEqual(policy.enforce_text(updated, {'380840', '440', '570'}, policy.NATIVE_TOOLS), updated)

    def test_removal_resets_limen_linux_tools_too(self):
        for name in ('limen-linux-scout', 'limen-linux-soldier', 'limen-linux-sniper'):
            self.assertIn(name, policy.NATIVE_RUNTIME_NAMES)
        self.assertEqual(set(policy.LIMEN_LINUX_TOOLS), set(policy.NATIVE_RUNTIME_TOOLS))

    def test_offline_version_selection_survives_startup_and_rejects_running_steam(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(policy.subprocess, 'run') as run:
            root = Path(directory)
            run.return_value.returncode = 1
            for version, tool in (('linux', 'limen-linux-scout'), ('windows', policy.TOOL)):
                policy.enforce(root, ('380840', version))  # also works before install
                path = root / 'config/config.vdf'
                before = path.read_bytes()
                policy.enforce(root)
                self.assertEqual(path.read_bytes(), before)

                tree = policy.parse(before.decode())
                for key in policy.PATH:
                    tree = policy.find(tree, key)[1]
                self.assertEqual(policy.find(policy.find(tree, '380840')[1], 'name')[1], tool)
            run.return_value.returncode = 0
            with self.assertRaisesRegex(ValueError, 'quit Steam'):
                policy.enforce(root, ('380840', 'linux'))
            self.assertEqual(path.read_bytes(), before)
            run.return_value.returncode = 1
            for appid, version in (('0', 'linux'), ('../1', 'windows'), ('4294967296', 'linux'),
                                   ('4185400', 'windows'), ('228980', 'linux'), ('380840', 'macos')):
                with self.assertRaises(ValueError):
                    policy.enforce(root, (appid, version))
                self.assertEqual(path.read_bytes(), before)

    def test_windows_redistributables_are_neither_native_exceptions_nor_game_choices(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(policy.subprocess, 'run') as run:
            root = Path(directory)
            (root / 'steamapps').mkdir()
            (root / 'steamapps/appmanifest_228980.acf').write_text(
                '"AppState" { "appid" "228980" "installdir" "Steamworks Shared" }')
            self.assertEqual(policy.installed_ids_by_kind(root), (set(), set()))
            run.return_value.returncode = 1
            policy.enforce(root)
            tree = policy.parse((root / 'config/config.vdf').read_text())
            for key in policy.PATH:
                tree = policy.find(tree, key)[1]
            self.assertIsNone(policy.find(tree, '228980'))
            self.assertEqual(policy.find(policy.find(tree, '0')[1], 'name')[1], policy.TOOL)

    def test_host_request_is_correlated_and_consumed_once_without_undoing_steam(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(policy.subprocess, 'run') as run:
            root = Path(directory) / 'Steam'
            request = Path(directory) / 'settings/steam-title-version.json'
            result = Path(directory) / 'logs/steam-title-version.json'
            request.parent.mkdir()
            body = dict(schema_version=1, request_id='a' * 32, app_id='380840', version='linux')
            request.write_text(json.dumps(body))
            run.return_value.returncode = 0
            with patch.object(policy, 'VERSION_REQUEST', request), patch.object(policy, 'VERSION_RESULT', result):
                policy.configure(root)
                self.assertFalse(result.exists())  # Running Steam leaves the request pending.
                run.return_value.returncode = 1
                policy.configure(root)
                self.assertEqual(json.loads(result.read_text()), dict(body, state='applied'))
                # A later per-title Steam choice must survive an unchanged host file.
                policy.enforce(root, ('380840', 'windows'))
                before = (root / 'config/config.vdf').read_bytes()
                result.unlink()  # Lost host result is exported again, not reapplied.
                policy.configure(root)
                self.assertEqual((root / 'config/config.vdf').read_bytes(), before)
                self.assertEqual(json.loads(result.read_text()), dict(body, state='applied'))
                body['version'] = 'windows'  # Reusing an ID with different content is rejected.
                request.write_text(json.dumps(body))
                policy.configure(root)
                self.assertEqual(json.loads(result.read_text())['state'], 'rejected')
                body.update(request_id='b' * 32, version='linux')
                request.write_text(json.dumps(body))
                policy.configure(root)
                self.assertEqual(json.loads(result.read_text()), dict(body, state='applied'))
                self.assertNotEqual((root / 'config/config.vdf').read_bytes(), before)

    def test_invalid_host_requests_cannot_change_title_selection_or_leak_content(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(policy.subprocess, 'run') as run:
            root = Path(directory) / 'Steam'
            request = Path(directory) / 'request.json'
            result = Path(directory) / 'result.json'
            run.return_value.returncode = 1
            policy.enforce(root)
            before = (root / 'config/config.vdf').read_bytes()
            with patch.object(policy, 'VERSION_REQUEST', request), patch.object(policy, 'VERSION_RESULT', result):
                for data in ('private-not-json', '[]', json.dumps(dict(
                        schema_version=True, request_id='a'*32, app_id='380840', version='linux')),
                        json.dumps(dict(schema_version=1, request_id='a'*32, app_id='4185400', version='windows'))):
                    request.write_text(data)
                    policy.configure(root)
                    self.assertEqual(json.loads(result.read_text())['state'], 'rejected')
                    self.assertNotIn('private-not-json', result.read_text())
                    self.assertEqual((root / 'config/config.vdf').read_bytes(), before)
                request.unlink()
                request.symlink_to(root / 'config/config.vdf')
                policy.configure(root)
                self.assertEqual(json.loads(result.read_text())['state'], 'rejected')
                self.assertEqual((root / 'config/config.vdf').read_bytes(), before)


if __name__ == '__main__':
    unittest.main()
