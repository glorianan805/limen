"""Closed-window and persistent-lock gates protect ordinary game launches."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import importlib.util
from importlib.machinery import SourceFileLoader
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

loader = SourceFileLoader('proton_loader_watch', str(
    Path(__file__).resolve().parents[2] / 'guest/runtime/proton-loader-watch'))
watch = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
loader.exec_module(watch)


class LoaderRecoveryTests(unittest.TestCase):
    def test_observed_heaven_deadlock(self):
        detector = watch.LoaderLockWait()
        self.assertIsNone(detector.feed('D 24 Thread suspended: 15C'))
        wait = ('0024:err:sync:RtlpWaitForCriticalSection section 7BFDA1D0 '
                '"dlls\\ntdll\\loader.c: loader_section" wait timed out in thread 0024, '
                'blocked by 015c, retrying (60 sec)')
        self.assertIsNone(detector.feed(wait))
        self.assertEqual(detector.feed(wait), (0x24, 0x15c))

    def test_slow_or_other_waits_are_not_deadlocks(self):
        for suspend, section, owner in ((False, 'heap', '015c'),
                                        (True, 'heap', '015c'),
                                        (True, 'loader_section', '0024')):
            detector = watch.LoaderLockWait()
            if suspend:
                detector.feed('D 24 Thread suspended: 15C')
            wait = f'{section} wait timed out in thread 0024, blocked by {owner}, retrying (60 sec)'
            for _ in range(3):
                self.assertIsNone(detector.feed(wait))

    def test_windows_must_have_existed_and_stay_gone(self):
        closed = watch.ClosedGame()
        self.assertFalse(closed.ready([], 1000))
        self.assertFalse(closed.ready(['game'], 1001))
        self.assertFalse(closed.ready([], 1002))
        self.assertFalse(closed.ready([], 1121))
        self.assertTrue(closed.ready([], 1122))
        self.assertFalse(closed.ready(None, 1123))
        self.assertFalse(closed.ready([], 1124))
        self.assertFalse(closed.ready(['game'], 1300))
        self.assertFalse(closed.ready([], 1301))

    def test_a_different_lock_wait_resets_the_count(self):
        detector = watch.LoaderLockWait()
        for owner in ('015c', '0158', '015c'):
            self.assertIsNone(detector.feed(
                f'loader_section wait timed out in thread 0024, blocked by {owner}, retrying (60 sec)'))

    def test_worker_loader_lock_timeout(self):
        detector = watch.LoaderLockWait()
        wait = 'loader_section wait timed out in thread 0154, blocked by 0168, retrying (300 sec)'
        self.assertIsNone(detector.feed(wait))
        self.assertEqual(detector.feed(wait), (0x154, 0x168))
        self.assertEqual(detector.interval, 300)

    def test_prefix_window_ownership_and_unknown_pid(self):
        from types import SimpleNamespace
        prefix = Path('/private/game')
        result = SimpleNamespace(stdout='0x1 0 123 host Arbitrary title\n0x2 0 456 host Other game\n')
        with patch.object(watch.subprocess, 'run', return_value=result), patch.object(
                Path, 'read_bytes', side_effect=[b'WINEPREFIX=/private/game/pfx\0', b'WINEPREFIX=/other/pfx\0']):
            self.assertEqual(watch.prefix_windows(prefix), ['0x1'])
        result.stdout = '0x1 0 0 host No process identity\n'
        with patch.object(watch.subprocess, 'run', return_value=result):
            self.assertIsNone(watch.prefix_windows(prefix))

    def test_stale_log_does_not_kill_a_normal_launch(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / 'steam-480.log'
            log.write_text('D 24 Thread suspended: 15C\n' + (
                'loader_section wait timed out in thread 0024, blocked by 015c, retrying (60 sec)\n') * 2)
            self.assertEqual(watch.supervise([sys.executable, '-c', 'raise SystemExit(0)'],
                                             Path(directory), log, wineserver='/must/not/run',
                                             poll_interval=0.01), 0)

    def test_recovery_reports_failure_and_targets_only_this_prefix(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            log, pidfile, proof = (root / name for name in ('steam-480.log', 'pid', 'proof'))
            child = root / 'child.py'
            child.write_text('import os, time\nfrom pathlib import Path\n'
                f'Path({str(pidfile)!r}).write_text(str(os.getpid()))\n'
                f'Path({str(log)!r}).write_text(' + repr('D 24 Thread suspended: 15C\n' + (
                    'loader_section wait timed out in thread 0024, blocked by 015c, retrying (60 sec)\n') * 2) + ')\n'
                'time.sleep(30)\n')
            server = root / 'wineserver'
            server.write_text(f'#!{sys.executable}\nimport os, signal, sys\nfrom pathlib import Path\n'
                f'Path({str(proof)!r}).write_text(os.environ["WINEPREFIX"] + "|" + sys.argv[1])\n'
                f'os.kill(int(Path({str(pidfile)!r}).read_text()), signal.SIGTERM)\n')
            server.chmod(0o755)
            observations = iter([['game'], [], [], []])
            def windows():
                return next(observations, [])
            self.assertEqual(watch.supervise([sys.executable, str(child)], root, log,
                                             str(server), poll_interval=0.01,
                                             windows=windows, closed_timeout=0), 124)
            self.assertEqual(proof.read_text(), str(root / 'pfx') + '|-k')


if __name__ == '__main__':
    unittest.main()
