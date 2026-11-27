import importlib.util
import json
from pathlib import Path
import sys
import socket
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import steam_validation as host

spec = importlib.util.spec_from_file_location('validation_guest', Path(__file__).resolve().parents[1] / 'steam_validation_guest.py')
guest = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guest)


class SteamValidationTests(unittest.TestCase):
    def test_placeholder_media_is_recorded_from_the_proton_log(self):
        # Lines from Revelations' 2026-11-06 log on a stale prefix registry.
        log = (
            'winegstreamer error: decodebin1: Your GStreamer installation is missing a plug-in.\n'
            'Missing decoder: Windows Media Video 9 (video/x-wmv, wmvversion=(int)3, format=(string)WMV3)\n'
            '0:00:00.06 32457 0xffff ERROR protonmediaconverter lib.c:274:create_placeholder_file: '
            'Creating tag file placeholder-video-used.\n'
            '0:00:04.35 32457 0xffff ERROR protonmediaconverter lib.c:274:create_placeholder_file: '
            'Creating tag file placeholder-video-used.\n')
        self.assertEqual(guest.media_fallbacks(log),
                         ['Missing decoder: Windows Media Video 9', 'placeholder-video-used'])
        self.assertEqual(guest.media_fallbacks('0238:fixme:wmvcore:reader_SetOutputSetting Ignoring.\n'), [])

    def test_failed_framework_install_is_never_probed_using_mono(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            prefix = root / '.local/share/limen/dependency-checks/failed-dotnet'
            (prefix / 'pfx').mkdir(parents=True)
            (prefix / 'pfx/winetricks.log').write_text('remove_mono internal\nwinxp\n')
            share = root / 'share'
            share.mkdir()
            with patch.object(guest, 'SHARE', share), patch.object(guest.Path, 'home', return_value=root), \
                 patch.object(guest, 'wine_processes', return_value=[]), patch.object(guest.subprocess, 'run') as run:
                self.assertTrue(guest.framework_probe(dict(name='probe', framework_probe='dotnet40', probe_prefix='failed-dotnet')))
                run.assert_not_called()
            result = json.loads((share / 'probe/result.json').read_text())
            self.assertEqual(result['mono_fallback'], 'forbidden')
            self.assertIn('failed', result['framework_probe_status'])

    def test_startup_wait_handles_late_steam_driver_queries(self):
        clock = [0]
        def processes():
            return [('query', 'Wine')] if 10 <= clock[0] < 40 else []
        with patch.object(guest, 'wine_processes', side_effect=processes), \
             patch.object(guest.time, 'monotonic', side_effect=lambda: clock[0]), \
             patch.object(guest.time, 'sleep', side_effect=lambda seconds: clock.__setitem__(0, clock[0] + seconds)):
            guest.wait_wine_idle()
        self.assertEqual(clock[0], 55)
    def check_cold_request_retry(self, helpers_running):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            share = root / 'SteamValidation'
            (share / 'proton').mkdir(parents=True)
            settings = root / 'LimenSettings'
            settings.mkdir()
            (settings / 'graphics-routes.env').write_text('route fixture')
            prefix = root / 'prefix'
            prefix.mkdir()
            clock = [0]
            ipc = []
            running = [helpers_running]
            session_ends = []

            def execute(args, **_):
                if args[0] == 'limen-steam':
                    ipc.append(args)
                    if len(ipc) == 2:
                        (share / 'proton/steam-123.log').write_text('new target session')
                elif args[0].endswith('/wine'):
                    session_ends.append((args, _['env']))
                    running[0] = False
                return SimpleNamespace(returncode=0)

            def processes():
                return [(Path('77'), 'Wine helper fixture')] if running[0] else []

            with patch.object(guest, 'SHARE', share), patch.object(guest, 'prepare_prefix', return_value=prefix), \
                 patch.object(guest.Path, 'home', return_value=root), \
                 patch.object(guest, 'wine_processes', side_effect=processes), \
                 patch.object(guest.subprocess, 'run', side_effect=execute), \
                 patch.object(guest.time, 'monotonic', side_effect=lambda: clock[0]), \
                 patch.object(guest.time, 'sleep', side_effect=lambda seconds: clock.__setitem__(0, clock[0] + seconds)):
                self.assertTrue(guest.observe(dict(appid=123, name='cold', prefix_route='kk', seconds=90)))
            status = json.loads((share / 'cold/result.json').read_text())
            self.assertEqual(len(ipc), 1 if helpers_running else 2)
            self.assertEqual(status['launch_retry_count'], 0 if helpers_running else 1)
            self.assertEqual(status['target_proton_log_written'], not helpers_running)
            self.assertEqual(status['gameplay'], 'unverified')
            if helpers_running:
                self.assertEqual(len(session_ends), 1)
                self.assertTrue(session_ends[0][1]['WINESERVER'].endswith('/bin-arm64/wineserver'))
                self.assertIn('helpers do not prove', status['startup'])
                self.assertFalse((share / 'cold/proton.log').exists())
            else:
                self.assertEqual(session_ends, [])
                self.assertEqual(status['session_end_exit'], 'not requested; game had already exited')

    def test_cold_request_retries_once_only_when_idle_and_target_log_missing(self):
        self.check_cold_request_retry(False)

    def test_running_wine_helpers_prevent_retry_and_do_not_prove_target_launch(self):
        self.check_cold_request_retry(True)

    def test_storage_and_single_vm_gates(self):
        with patch.object(host.subprocess, 'run') as run, patch.object(host.subprocess, 'check_output') as output:
            run.return_value.returncode = 0
            with self.assertRaisesRegex(RuntimeError, 'pgrep'):
                host.gates()
            output.assert_not_called()
            run.return_value.returncode = 1
            output.return_value = 'Filesystem Size Used Avail Capacity\ndisk 1 1 104857599 95%\n'
            with self.assertRaisesRegex(RuntimeError, '100 GiB'):
                host.gates()
            output.return_value = 'Filesystem Size Used Avail Capacity\ndisk 1 1 104857600 95%\n'
            host.gates()

    def test_prefixes_keep_original_and_route_state_and_refuse_running_game(self):
        with tempfile.TemporaryDirectory(prefix='limen-sv-', dir='/tmp') as directory:
            root = Path(directory)
            steam = root / 'Steam'
            entry = steam / 'steamapps/compatdata/123'
            entry.mkdir(parents=True)
            (entry / 'save').write_text('original')
            ipc = socket.socket(socket.AF_UNIX)
            self.addCleanup(ipc.close)
            ipc.bind(str(entry / 'stale-server.socket'))
            with patch.object(guest, 'STEAM', steam), patch.object(guest, 'PREFIXES', root / 'prefixes'), \
                 patch.object(guest, 'wine_processes', return_value=[]):
                selected = guest.prepare_prefix('123', 'kk')
                self.assertFalse((selected / 'stale-server.socket').exists())
                (selected / 'save').write_text('kk-specific')
                guest.prepare_prefix('123', 'dxmt')
                self.assertEqual((selected / 'save').read_text(), 'original')
                guest.prepare_prefix('123', 'kk')
                self.assertEqual((selected / 'save').read_text(), 'kk-specific')
                self.assertEqual((root / 'prefixes/123/original/save').read_text(), 'original')
                empty = guest.prepare_prefix('123', 'deps-new', new=True)
                self.assertFalse((empty / 'save').exists())
                self.assertTrue((empty / '.limen-copy-complete').exists())
                guest.prepare_prefix('123', 'kk')
                with patch.object(guest, 'wine_processes', return_value=['still alive']):
                    with self.assertRaisesRegex(RuntimeError, 'remain'):
                        guest.prepare_prefix('123', 'moltenvk')
                self.assertEqual((selected / 'save').read_text(), 'kk-specific')


if __name__ == '__main__':
    unittest.main()
