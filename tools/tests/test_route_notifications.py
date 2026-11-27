"""Route decisions reach the guest's existing dialogs without a VM, Wine or GTK."""
import contextlib
import fcntl
import io
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from tools.guest_test_env import protect_guest_tests

protect_guest_tests()
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
RUNTIME = ROOT / 'guest/runtime'
D = runpy.run_path(str(RUNTIME / 'limen-game-diagnostics'))
P = runpy.run_path(str(RUNTIME / 'limen-steam-policy'))
O = runpy.run_path(str(RUNTIME / 'limen-steam-observer'))
ADJUSTED = 'LIMEN_GRAPHICS_ROUTE_ADJUSTED:opengl:vulkan-device=moltenvk->kosmickrisp:reason=one-vulkan-device-per-process'
REJECTED = 'LIMEN_GRAPHICS_PROFILE_REJECTED:requested=wined3d-gl:actual=none:reason=classic-virgl-export-unavailable-on-zink-desktop'


def game_environment(**extra):
    env = dict(DISPLAY=':fixture', SteamAppId='230410', **extra)
    env.update(D['route_notification_environment']('run', '/games/Warframe.exe', env))
    return env


class RouteNotificationTests(unittest.TestCase):
    def test_context_is_new_and_only_for_interactive_game_runs(self):
        env = dict(DISPLAY=':fixture', SteamAppId='230410')
        first = D['route_notification_environment']('run', '/games/Warframe.exe', env)
        second = D['route_notification_environment']('waitforexitandrun', '/games/Warframe.exe', env)
        self.assertEqual(first['LIMEN_STEAM_ROUTE_NOTICE_APPID'], '230410')
        self.assertNotEqual(first['LIMEN_STEAM_ROUTE_NOTICE_ID'], second['LIMEN_STEAM_ROUTE_NOTICE_ID'])
        for name in ('d3ddriverquery64.exe', 'd3ddriverquery.exe', 'wineboot.exe',
                     'steam.exe', 'iscriptevaluator.exe', 'DXSetup.exe',
                     'vcredist_install.exe', 'msiexec.exe', 'services.exe'):
            with self.subTest(helper=name):
                self.assertEqual(D['route_notification_environment']('run', '/tools/' + name, env), {})
        for extra in ({'DISPLAY': ''}, {'SteamAppId': ''}, {'SteamAppId': '0'},
                      {'STEAM_COMPAT_APP_ID': '7'}, {'LIMEN_STEAM_DRIVER_PROBE': '1'}):
            with self.subTest(extra=extra):
                self.assertEqual(D['route_notification_environment']('run', '/game.exe', dict(env, **extra)), {})
        for extra in ({'LIMEN_CRASH_DIAGNOSTICS': '1'}, {'LIMEN_MSC_CAPTURE_SESSION': 'capture'}):
            self.assertTrue(D['route_notification_environment']('run', '/game.exe', dict(env, **extra)))
            self.assertEqual(D['route_notification_environment']('run', '/d3ddriverquery.exe', dict(env, **extra)), {})
        for verb in ('replay', 'shader-replay', 'prepareprefix', 'runinprefix'):
            self.assertEqual(D['route_notification_environment'](verb, '/game.exe', env), {})
        with contextlib.redirect_stderr(io.StringIO()):
            cleaned = P['sanitize'](dict(env, **first))
        self.assertFalse(any(key.startswith('LIMEN_STEAM_ROUTE_NOTICE_') for key in cleaned))

    def test_shared_delivery_deduplicates_and_keeps_route_reason(self):
        with tempfile.TemporaryDirectory() as directory:
            share = Path(directory)
            shown = []
            monitor = D['RouteNotificationMonitor'](share, env={'DISPLAY': ':fixture'}, notify=shown.append)
            env = game_environment()
            env['LIMEN_GRAPHICS_ROUTE_NOTICES'] = ADJUSTED + '\n' + ADJUSTED + '\nLIMEN_GRAPHICS_ROUTES:ordinary-summary\n'
            self.assertTrue(D['publish_route_notification'](env, share))
            self.assertTrue(D['publish_route_notification'](env, share))
            self.assertEqual(monitor.poll(), 1)
            self.assertEqual(monitor.poll(), 0)
            self.assertEqual(shown[0]['message'], ADJUSTED)
            with contextlib.redirect_stderr(io.StringIO()):
                D['route_notice'](REJECTED, env, share)
            self.assertEqual(monitor.poll(), 1)
            self.assertEqual(shown[1]['kind'], 'error')
            self.assertEqual(shown[1]['message'], REJECTED)
            self.assertIn(REJECTED, (share / 'graphics-routes.log').read_text())
            with mock.patch('subprocess.Popen') as spawn:
                for item in shown:
                    D['RouteNotificationMonitor'].show(item)
            self.assertEqual(spawn.call_count, 1)
            self.assertEqual(spawn.call_args_list[0].args[0][:3],
                             ['/usr/local/bin/limen-quick-settings', '--error', 'Graphics Setting Unavailable'])
            self.assertIn(shown[1]['program'], spawn.call_args_list[0].args[0][3])
            self.assertNotIn('LIMEN_', spawn.call_args_list[0].args[0][3])
            self.assertEqual(spawn.call_args.kwargs, dict(stdin=subprocess.DEVNULL,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True))

    def test_only_one_live_dialog_and_pending_notices_do_not_block(self):
        with tempfile.TemporaryDirectory() as directory:
            share = Path(directory)
            children = [mock.Mock(), mock.Mock()]
            for child in children:
                child.poll.return_value = None
            spawned = []
            def notify(item):
                child = children[len(spawned)]
                spawned.append(item)
                return child
            monitor = D['RouteNotificationMonitor'](share, env={'DISPLAY': ':fixture'}, notify=notify)
            for _ in range(2):
                self.assertTrue(D['publish_route_notification'](
                    game_environment(), share, rejected=True, message=REJECTED))
            self.assertEqual(monitor.poll(), 1)
            self.assertEqual(monitor.poll(), 0)
            self.assertEqual(len(spawned), 1)
            children[0].poll.return_value = 0
            self.assertEqual(monitor.poll(), 1)
            self.assertEqual(monitor.poll(), 0)
            self.assertEqual(len(spawned), 2)
            for child in children:
                child.wait.assert_not_called()
                child.terminate.assert_not_called()

    def test_adjustment_is_shown_once_per_game_and_setting_but_rejection_always(self):
        with tempfile.TemporaryDirectory() as directory:
            share = Path(directory) / 'share'
            state = Path(directory) / 'state/limen/graphics-notices.json'
            shown = []
            def monitor():
                # A new observer per launch; each only sees the launch it watches.
                return D['RouteNotificationMonitor'](share, env={'DISPLAY': ':fixture'},
                                                     since_ns=published[-1], notify=shown.append,
                                                     state=state)
            published = []
            real_publish = D['publish_route_notification']
            def publish(*args, **kwargs):
                published.append(time.time_ns())
                return real_publish(*args, **kwargs)
            for _ in range(2):
                env = game_environment()
                env['LIMEN_GRAPHICS_ROUTE_NOTICES'] = ADJUSTED
                self.assertTrue(publish(env, share))
                with contextlib.redirect_stderr(io.StringIO()):
                    monitor().poll()
            self.assertEqual([item['kind'] for item in shown], ['info'])
            other = dict(DISPLAY=':fixture', SteamAppId='10')
            other.update(D['route_notification_environment']('run', '/games/Other.exe', other))
            other['LIMEN_GRAPHICS_ROUTE_NOTICES'] = ADJUSTED
            self.assertTrue(publish(other, share))
            with contextlib.redirect_stderr(io.StringIO()):
                monitor().poll()
            self.assertEqual(len(shown), 2)
            for _ in range(2):
                self.assertTrue(publish(
                    game_environment(), share, rejected=True, message=REJECTED))
                with contextlib.redirect_stderr(io.StringIO()):
                    monitor().poll()
            self.assertEqual([item['kind'] for item in shown], ['info', 'info', 'error', 'error'])
            self.assertEqual(len(json.loads(state.read_text())['shown']), 2)

    def test_queue_is_bounded_and_busy_writer_never_holds_launch(self):
        with tempfile.TemporaryDirectory() as directory:
            share = Path(directory)
            for _ in range(24):
                env = game_environment()
                env['LIMEN_GRAPHICS_ROUTE_NOTICES'] = ADJUSTED
                self.assertTrue(D['publish_route_notification'](env, share))
            queue = share / 'route-notifications.json'
            self.assertLessEqual(queue.stat().st_size, D['ROUTE_BYTES'])
            self.assertEqual(len(D['_route_notice_records'](share)), D['ROUTE_NOTICE_RECORDS'])
            with (share / '.route-notifications.lock').open('r+b') as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                env = game_environment()
                started = time.monotonic()
                with contextlib.redirect_stderr(io.StringIO()):
                    self.assertFalse(D['publish_route_notification'](env, share, rejected=True, message=REJECTED))
                self.assertLess(time.monotonic() - started, 0.25)

    def test_malformed_redirected_stale_and_future_records_are_silent(self):
        with tempfile.TemporaryDirectory() as directory:
            share = Path(directory)
            env = game_environment()
            self.assertTrue(D['publish_route_notification'](env, share, rejected=True, message=REJECTED))
            queue = share / 'route-notifications.json'
            valid = json.loads(queue.read_text())
            shown = []
            monitor = D['RouteNotificationMonitor'](share, env={'DISPLAY': ':fixture'},
                                                    since_ns=time.time_ns(), notify=shown.append)
            self.assertEqual(monitor.poll(), 0)  # A restart must not replay old notices.
            future = json.loads(json.dumps(valid))
            future['notices'][0]['created_ns'] = time.time_ns() + 1_000_000_000
            invalid_record = dict(valid['notices'][0], command=['must-not-execute'])
            for malformed in ({'version': True, 'notices': []},
                              {'version': 1, 'notices': [invalid_record]},
                              {'version': 1, 'notices': [dict(valid['notices'][0], message=7)]},
                              {'version': 1, 'notices': valid['notices'] * 17},
                              future):
                queue.write_text(json.dumps(malformed))
                self.assertEqual(monitor.poll(), 0)
            queue.write_bytes(b'x' * (D['ROUTE_BYTES'] + 1))
            self.assertEqual(monitor.poll(), 0)
            queue.unlink()
            sentinel = share / 'unrelated'
            sentinel.write_text(json.dumps(valid))
            queue.symlink_to(sentinel)
            self.assertEqual(monitor.poll(), 0)
            self.assertEqual(json.loads(sentinel.read_text()), valid)
            queue.unlink()
            os.mkfifo(queue)
            started = time.monotonic()
            self.assertEqual(monitor.poll(), 0)
            self.assertLess(time.monotonic() - started, 0.25)
            self.assertEqual(shown, [])

    def test_headless_unscoped_and_failed_dialog_are_nonfatal(self):
        with tempfile.TemporaryDirectory() as directory:
            share = Path(directory)
            for env in ({'DISPLAY': ':fixture', 'SteamAppId': '230410'},
                        dict(game_environment(), DISPLAY=''),
                        dict(game_environment(), LIMEN_STEAM_DRIVER_PROBE='1')):
                self.assertFalse(D['publish_route_notification'](env, share, rejected=True, message=REJECTED))
            self.assertFalse((share / 'route-notifications.json').exists())
            env = game_environment()
            calls = []
            def fail(item):
                calls.append(item)
                raise FileNotFoundError('dialog unavailable')
            monitor = D['RouteNotificationMonitor'](share, env={'DISPLAY': ':fixture'}, notify=fail)
            self.assertTrue(D['publish_route_notification'](env, share, rejected=True, message=REJECTED))
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(monitor.poll(), 0)
                self.assertEqual(monitor.poll(), 0)
            self.assertEqual(len(calls), 1)


def steam_fixture(root, gl='opengl-zink-moltenvk'):
    """Use actual policy/profile/adapter; only Valve's session and artifacts are fixtures."""
    tool = root / 'tool'
    tool.mkdir()
    valve = root / 'valve'
    valve.mkdir()
    share = root / 'logs'
    cmdline = root / 'cmdline'
    cmdline.write_text('limen.desktop_profile=opengl-zink-kosmickrisp limen.vulkan_lane=kosmickrisp '
                       'limen.api_profile_d3d11=dxvk-kosmickrisp limen.api_profile_opengl=' + gl + '\n')
    path = str(root) + os.pathsep + os.environ['PATH']
    for name in ('limen-steam-policy', 'limen-title-routes', 'proton-run',
                 'graphics-profile-env', 'limen-proton-steam', 'limen-game-diagnostics'):
        source = (RUNTIME / name).read_text()
        source = (source.replace('/proc/cmdline', str(cmdline))
                  .replace('/mnt/mac/Shared/LimenSettings/graphics-routes.env', str(root / 'no-live-routes'))
                  .replace('/mnt/mac/Shared/LimenSettings/graphics-title-routes.json', str(root / 'no-title-routes'))
                  .replace('/mnt/mac/Shared/LimenLogs', str(share))
                  .replace('/mnt/mac/Shared/LimenControl', str(share))
                  .replace('/opt/limen/proton', str(valve))
                  .replace('/opt/limen/zink', str(root / 'zink'))
                  .replace('os.path.ismount(share.parent)', 'True')
                  .replace("environment['PATH'] = '/usr/local/bin:/usr/bin:/bin'",
                           "environment['PATH'] = " + repr(path)))
        # Artifact validation is outside notification coverage. No driver or GPU is loaded.
        source = source.replace('test -r "$zink_root/artifacts.sha256" &&\n        (cd / && sha256sum -c "$zink_root/artifacts.sha256")', 'true')
        (tool / name).write_text(source)
        (tool / name).chmod(0o755)
    for name, source in (
            ('readlink', '#!/usr/bin/env python3\nimport os,sys\nprint(os.path.realpath(sys.argv[-1]))\n'),
            ('flock', '#!/usr/bin/env python3\nimport fcntl,sys\nfcntl.flock(int(sys.argv[-1]), fcntl.LOCK_SH | fcntl.LOCK_NB)\n')):
        (root / name).write_text(source)
        (root / name).chmod(0o755)
    (tool / 'limen-pe-apis').write_text('#!/usr/bin/python3\nprint("d3d11")\n')
    shutil.copyfile(ROOT / 'config/steam-runtime-packages.json',
                    tool / 'steam-runtime-packages.json')
    shutil.copyfile(ROOT / 'config/online-multiplayer.toml', tool / 'online-multiplayer.toml')
    shutil.copyfile(RUNTIME / 'steam-compat/proton', tool / 'proton')
    (tool / 'proton').chmod(0o755)
    (valve / 'proton').write_text("""import os,json
from pathlib import Path
root=Path(__file__).parent
class Proton:
 def __init__(self,path):self.wineserver_bin='fixture-wineserver';self.wine_bin='fixture-wine'
 def arch_pe_dir(self,family,wow64):return str(root/'files/lib'/family/('i386-windows' if wow64 else 'aarch64-windows'))
 def cleanup_legacy_dist(self):pass
 def do_steampipe_fixups(self):pass
 def missing_default_prefix(self):return False
class CompatData:
 def __init__(self,path):
  self.prefix_dir=path+'/pfx/'
  for arch in ('system32','syswow64'):(Path(self.prefix_dir)/'drive_c/windows'/arch).mkdir(parents=True,exist_ok=True)
class Session:
 def __init__(self):self.env=dict(os.environ);self.compat_config=set();self.log_file=None
 def init_wine(self):pass
 def init_session(self,update):pass
 def run(self):
  (root/'game-started.json').write_text(json.dumps(self.env))
  return 17
 def run_proc(self,args,local_env=None):return 23
def setup_game_dir_drive():pass
def setup_steam_dir_drive():pass
""")
    for family in ('wine', 'wine/dxvk', 'wine/vkd3d-proton'):
        for arch in ('i386-windows', 'aarch64-windows'):
            directory = valve / 'files/lib' / family / arch
            directory.mkdir(parents=True)
            for name in ('d3d8', 'd3d9', 'd3d10', 'd3d10_1', 'd3d10core', 'd3d11', 'dxgi', 'd3d12', 'd3d12core'):
                (directory / (name + '.dll')).write_text('fixture module')
    program = root / 'Warframe.exe'
    program.touch()
    env = dict(PATH=path, HOME=str(root), DISPLAY=':fixture', SteamAppId='230410',
               STEAM_COMPAT_DATA_PATH=str(root / 'prefix'), STEAM_COMPAT_CLIENT_INSTALL_PATH=str(root / 'Steam'))
    return tool, valve, share, program, env


class SteamRouteNotificationIntegrationTests(unittest.TestCase):
    def test_real_tool_chain_reports_adjustment_and_rejection_with_stdout_redirected(self):
        for gl, expected_status, kind, reason in (
                ('opengl-zink-moltenvk', 17, 'info', 'one-vulkan-device-per-process'),
                ('wined3d-gl', 2, 'error', 'classic-virgl-export-unavailable-on-zink-desktop')):
            with self.subTest(gl=gl), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                tool, valve, share, program, env = steam_fixture(root, gl)
                proc = root / 'proc'
                proc.mkdir()
                shown = []
                monitor = D['RouteNotificationMonitor'](share, env=env, notify=shown.append)
                # Model Steam redirecting every compatibility-tool output byte.
                # Delivery must come from the actual shared publisher, not a pipe marker.
                client = ("import subprocess,sys,time; "
                          "out=open(sys.argv[3], 'wb'); "
                          "status=subprocess.call([sys.argv[1], 'run', sys.argv[2]], stdout=out, stderr=out); "
                          "out.close(); time.sleep(0.65); raise SystemExit(status)")
                with mock.patch.dict(os.environ, env, clear=True):
                    status = O['observe']([sys.executable, '-c', client, str(tool / 'proton'), str(program),
                                          str(root / 'tool.log')], proc=proc, route_notifications=monitor)
                self.assertEqual(status, expected_status, (root / 'tool.log').read_text())
                self.assertEqual(len(shown), 1, (root / 'tool.log').read_text())
                self.assertEqual(shown[0]['kind'], kind)
                self.assertEqual(shown[0]['appid'], '230410')
                self.assertIn(reason, shown[0]['message'])
                self.assertEqual((valve / 'game-started.json').exists(), kind == 'info')
                if kind == 'info':
                    actual = json.loads((valve / 'game-started.json').read_text())
                    self.assertEqual(actual['VN_LIMEN_HOST_LANE'], 'kosmickrisp')
                    self.assertEqual(actual['GALLIUM_DRIVER'], 'zink')

    def test_headless_helper_and_notification_io_failure_preserve_the_route_result(self):
        for case in ('headless', 'probe', 'queue-failure', 'dialog-failure'):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                tool, valve, share, program, env = steam_fixture(root)
                if case == 'headless':
                    env.pop('DISPLAY')
                if case == 'probe':
                    program = root / 'd3ddriverquery64.exe'
                    program.touch()
                if case == 'queue-failure':
                    share.mkdir()
                    (share / '.route-notifications.lock').mkdir()
                shown = []
                def notify(item):
                    shown.append(item)
                    if case == 'dialog-failure':
                        raise FileNotFoundError('fixture dialog missing')
                monitor = D['RouteNotificationMonitor'](share, env={'DISPLAY': ':fixture'}, notify=notify)
                result = subprocess.run([str(tool / 'proton'), 'run', str(program)], env=env,
                                        capture_output=True, text=True, timeout=8)
                self.assertEqual(result.returncode, 23 if case == 'probe' else 17, result.stdout + result.stderr)
                with contextlib.redirect_stderr(io.StringIO()):
                    monitor.poll()
                    monitor.poll()
                self.assertEqual(len(shown), 1 if case == 'dialog-failure' else 0)
                if case == 'queue-failure':
                    self.assertIn('LIMEN_ROUTE_NOTIFICATION_UNAVAILABLE:', result.stderr)

    def test_actual_diagnostic_game_rejections_are_still_visible(self):
        for extra in ({'LIMEN_CRASH_DIAGNOSTICS': '1'}, {'LIMEN_MSC_CAPTURE_SESSION': 'fixture-capture'}):
            with self.subTest(extra=extra), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                tool, _, share, program, env = steam_fixture(root, 'wined3d-gl')
                env.update(extra)
                shown = []
                monitor = D['RouteNotificationMonitor'](share, env=env, notify=shown.append)
                result = subprocess.run([str(tool / 'proton'), 'run', str(program)], env=env,
                                        capture_output=True, text=True, timeout=8)
                self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                self.assertEqual(monitor.poll(), 1)
                self.assertIn('classic-virgl-export-unavailable-on-zink-desktop', shown[0]['message'])

    def test_prefix_route_install_failure_is_visible_and_keeps_status_one(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            tool, valve, share, program, env = steam_fixture(root)
            with (root / 'cmdline').open('a') as stream:
                stream.write('limen.api_profile_d3d10=\n')
            # D3D10 is disabled, so the adapter does not install this module
            # directly. The D3D11 route's complete prefix preparation still needs it.
            (valve / 'files/lib/wine/dxvk/aarch64-windows/d3d10core.dll').unlink()
            shown = []
            monitor = D['RouteNotificationMonitor'](share, env=env, notify=shown.append)
            result = subprocess.run([str(tool / 'proton'), 'run', str(program)], env=env,
                                    capture_output=True, text=True, timeout=8)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn('LIMEN_PROCESS_ROUTE_REJECTED:missing=', result.stderr)
            self.assertEqual(monitor.poll(), 1)
            self.assertIn('graphics-prefix-install-failed', shown[0]['message'])
            self.assertFalse((valve / 'game-started.json').exists())

    def test_early_policy_rejection_is_visible_and_keeps_its_original_status(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            tool, _, share, program, env = steam_fixture(root)
            with (root / 'cmdline').open('a') as stream:
                stream.write('limen.graphics_cache=ephemeral-bounded limen.cache_key=invalid\n')
            shown = []
            monitor = D['RouteNotificationMonitor'](share, env=env, notify=shown.append)
            result = subprocess.run([str(tool / 'proton'), 'run', str(program)], env=env,
                                    capture_output=True, text=True, timeout=8)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertEqual(monitor.poll(), 1)
            self.assertIn('invalid boot-local shader cache key', shown[0]['message'])


if __name__ == '__main__':
    unittest.main()
