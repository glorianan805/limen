"""Crash classification, once-per-launch delivery and diagnostic quota failure."""
from tools.guest_test_env import protect_guest_tests
protect_guest_tests()
import errno
import json
import os
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
D = runpy.run_path(str(ROOT / 'guest/runtime/limen-game-diagnostics'))
L = runpy.run_path(str(ROOT / 'guest/runtime/limen-run-logged'))


class CrashHandoffTests(unittest.TestCase):
    def test_crash_tail_survives_a_capped_diagnostic_file(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            log = D['CappedLog'](root / 'capped.log', limit=512)
            log.stream.write('startup padding\n' * 2000)
            log.stream.write('wine: Unhandled page fault at address 1234, starting debugger...\n')
            log.close()
            self.assertNotIn(b'Unhandled', (root / 'capped.log').read_bytes())
            env = dict(SteamAppId='440')
            game = D['GameSessionRecord'](env, 'Game.exe', root / 'control')
            game.output_log = log
            game.finish(5, env)
            events = list((root / 'control/crashes').glob('*.json'))
            self.assertEqual(len(events), 1)
            self.assertIn('Unhandled page fault', json.loads(events[0].read_text())['log'])

    def test_retry_replays_only_its_private_recipe_once(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            identity = 'a' * 32
            env = dict(SteamAppId='480', STEAM_COMPAT_DATA_PATH='/own/prefix',
                       PROTON_LOG_DIR='/temporary/expired', LIMEN_DIAGNOSTICS_LOG_FALLBACK='1')
            D['remember_crash_retry'](identity, '/own/Game.exe', ['--option'], env, root)
            request = root / 'request'
            request.write_text(json.dumps(dict(id=identity)))
            launch = unittest.mock.Mock()
            self.assertTrue(D['retry_crash'](request, root, launch))
            self.assertFalse(D['retry_crash'](request, root, launch))
            launch.assert_called_once()
            self.assertEqual(launch.call_args.args[0], ['/usr/local/bin/proton-run', '/own/Game.exe', '--option'])
            self.assertEqual(launch.call_args.kwargs['env']['STEAM_COMPAT_DATA_PATH'], '/own/prefix')
            self.assertNotEqual(launch.call_args.kwargs['env'].get('PROTON_LOG_DIR'), '/temporary/expired')

    def test_only_fatal_exits_and_terminal_exceptions_once_per_launch(self):
        for status, message, crash in [
                (0, '', False), (1, '', False), (37, '', False), (124, '', False),
                (-1, '', False), (0xc0000005, '', True), (139, '', True),
                (0, 'trace:seh:dispatch_exception code=c0000005', False),
                (5, 'wine: Unhandled exception 0xc0000005 at address 1234', True),
                (0, 'wine: Unhandled illegal instruction at address 1234', True)]:
            with self.subTest(status=status, message=message), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                logs = root / 'logs'
                logs.mkdir()
                env = dict(SteamAppId='440', PROTON_LOG_DIR=str(logs))
                game = D['GameSessionRecord'](env, 'Game.exe', root / 'control')
                (logs / 'steam-440.log').write_text(message)
                game.finish(status, env)
                game.publish_crash(env)
                records = list((root / 'control/crashes').glob('*.json'))
                self.assertEqual(len(records), int(crash))
                if records:
                    event = json.loads(records[0].read_text())
                    self.assertEqual(event['title_id'], 'steam-440')
                    self.assertIn(message, event['log'])

    def test_old_exception_and_route_rejection_are_not_new_crashes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / 'steam-440.log').write_text('Unhandled exception: c0000005\n')
            env = dict(SteamAppId='440', PROTON_LOG_DIR=str(root))
            game = D['GameSessionRecord'](env, 'Game.exe', root / 'control')
            game.finish(0, env)
            self.assertFalse((root / 'control/crashes').exists())
            game.record['launch_failure'] = True
            game.finish(0xc0000005, env)
            self.assertFalse((root / 'control/crashes').exists())

    def test_oldest_copies_pruned_and_unprunable_copy_skipped(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for i in range(3):
                record = root / 'cores' / f'core-{i}'
                record.mkdir(parents=True)
                (record / 'metadata.json').write_text('{}')
                (record / 'native.core').write_bytes(b'x' * 10)
                os.utime(record, ns=(i + 1, i + 1))
            self.assertTrue(D['diagnostics_room'](root, incoming=10, limit=35))
            self.assertFalse((root / 'cores/core-0').exists())
            self.assertTrue((root / 'cores/core-1').exists())
            with patch('shutil.rmtree', side_effect=PermissionError('read only')):
                self.assertFalse(D['diagnostics_room'](root, incoming=100, limit=35))

    def test_full_logger_starts_child_once_without_notice(self):
        with patch.dict(L['run'].__globals__, start=unittest.mock.Mock(side_effect=OSError(errno.ENOSPC, 'full'))), \
                patch('subprocess.call', return_value=0) as launch, patch('subprocess.Popen') as notice:
            self.assertEqual(L['run']('/full/log', ['fixture'], startup_error_argv=['notice']), 0)
            launch.assert_called_once()
            notice.assert_not_called()
