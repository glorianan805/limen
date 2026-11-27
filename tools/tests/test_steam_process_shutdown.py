"""Use private Linux proc records and native-client stubs; never signal host PIDs."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import contextlib
import importlib.machinery
import importlib.util
import io
import os
from pathlib import Path
import signal
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[2]
LOADER = importlib.machinery.SourceFileLoader(
    'steam_process_shutdown', str(ROOT / 'guest/runtime/limen-steam-observer'))
OBSERVER = importlib.util.module_from_spec(importlib.util.spec_from_loader(LOADER.name, LOADER))
LOADER.exec_module(OBSERVER)


class ProcessShutdownTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.proc = self.root / 'proc'
        self.proc.mkdir()
        self.steam = self.root / 'Steam'
        self.native = self.steam / 'steamrtarm64/steam'
        self.native.parent.mkdir(parents=True)
        header = bytearray(20)
        header[:6] = b'\x7fELF\x02\x01'
        struct.pack_into('<H', header, 18, 183)
        self.native.write_bytes(header)
        self.output = io.StringIO()
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        self.stack.enter_context(contextlib.redirect_stdout(self.output))
        self.kill = self.stack.enter_context(patch.object(OBSERVER.os, 'kill'))
        self.sleep = self.stack.enter_context(patch.object(OBSERVER.time, 'sleep'))

    def process(self, pid, name, executable=None, state='S', start='123'):
        directory = self.proc / str(pid)
        directory.mkdir(exist_ok=True)
        (directory / 'comm').write_text(name)
        (directory / 'stat').write_text(f'{pid} ({name}) ' + ' '.join([state] + ['0'] * 18 + [start]))
        (directory / 'exe').unlink(missing_ok=True)
        (directory / 'exe').symlink_to(executable or self.native.parent / name)
        return directory

    def remove(self, pid):
        for file in (self.proc / str(pid)).iterdir():
            file.unlink()
        (self.proc / str(pid)).rmdir()

    def quit(self, **options):
        return OBSERVER.quit_client(self.native, proc=self.proc, timeout=0, **options)

    def test_graceful_request_waits_for_client_webhelper_and_reaper(self):
        for pid, name in ((11, 'steam'), (12, 'steamwebhelper'), (13, 'reaper')):
            self.process(pid, name)
        request = Mock()
        def finish(**_kwargs):
            for pid in (11, 12, 13):
                self.remove(pid)
            return 0
        request.wait.side_effect = finish
        with patch.object(OBSERVER.subprocess, 'Popen', return_value=request) as launch:
            self.assertEqual(self.quit(), 0)
        self.assertEqual(launch.call_args.args[0], [str(self.native), '-shutdown'])
        self.kill.assert_not_called()

        self.assertTrue((self.steam / '.limen-quit-request').exists())
        self.assertIn('QUIT_COMPLETE', self.output.getvalue())

    def test_fallback_removes_orphan_helpers_but_never_games_or_foreign_reapers(self):
        self.process(12, 'steamwebhelper')
        self.process(13, 'reaper')
        self.process(14, 'game.exe')
        self.process(15, 'reaper', self.root / 'another-app/reaper')
        self.process(16, 'steam', state='Z')
        self.kill.side_effect = lambda pid, sig: self.remove(pid)
        with patch.object(OBSERVER.subprocess, 'Popen', return_value=Mock(wait=Mock(return_value=0))):
            self.assertEqual(self.quit(), 0)
        self.assertCountEqual([call.args for call in self.kill.call_args_list],
                         [(12, signal.SIGTERM), (13, signal.SIGTERM)])

    def test_ignored_term_gets_kill_and_both_waits_are_bounded(self):
        self.process(12, 'steamwebhelper')
        def signal_process(pid, sig):
            if sig == signal.SIGKILL:
                self.remove(pid)
        self.kill.side_effect = signal_process
        self.assertTrue(OBSERVER.stop_helpers(os.getuid(), self.steam, self.proc, 0, 0))
        self.assertEqual([call.args[1] for call in self.kill.call_args_list], [signal.SIGTERM, signal.SIGKILL])

    def test_graceful_only_timeout_preserves_client_and_helpers(self):
        self.process(11, 'steam')
        self.process(12, 'steamwebhelper')
        with patch.object(OBSERVER.subprocess, 'Popen', return_value=Mock(wait=Mock(return_value=0))):
            self.assertEqual(self.quit(graceful=True), 1)
        self.kill.assert_not_called()
        self.assertFalse((self.steam / '.limen-quit-request').exists())

    def test_hung_shutdown_command_is_reaped_then_fallback_runs(self):
        self.process(11, 'steam')
        request = Mock()
        request.wait.side_effect = [subprocess.TimeoutExpired('shutdown', 0),
                                    subprocess.TimeoutExpired('shutdown', 1), 0]
        self.kill.side_effect = lambda pid, sig: self.remove(pid)
        with patch.object(OBSERVER.subprocess, 'Popen', return_value=request):
            self.assertEqual(self.quit(), 0)
        request.terminate.assert_called_once()
        request.kill.assert_called_once()

    def test_reused_pid_is_not_signalled(self):
        with patch.object(OBSERVER, 'steam_processes', side_effect=[{12: 'old'}, {12: 'new'}]), \
             patch.object(OBSERVER, 'wait_closed', return_value=True):
            self.assertTrue(OBSERVER.stop_helpers(os.getuid(), self.steam, self.proc))
        self.kill.assert_not_called()

    def test_closed_client_never_executes_or_installs_steam(self):
        self.native.unlink()
        with patch.object(OBSERVER.subprocess, 'Popen') as launch:
            self.assertEqual(self.quit(), 0)
        launch.assert_not_called()

    def test_non_arm64_client_is_rejected(self):
        self.process(11, 'steam')
        self.native.write_text('#!/bin/sh\nexit 0\n')
        with patch.object(OBSERVER.subprocess, 'Popen') as launch:
            with self.assertRaises(ValueError):
                self.quit()
        launch.assert_not_called()

    def test_other_account_processes_are_not_targets(self):
        self.process(11, 'steam')
        self.assertEqual(OBSERVER.steam_processes(os.getuid() + 1, self.steam, self.proc), {})


if __name__ == '__main__':
    unittest.main()
