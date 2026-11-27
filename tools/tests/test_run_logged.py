"""Flood the real launch collector; preserve status, late errors and game writes."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest

D = runpy.run_path(str(Path(__file__).resolve().parents[2] / 'guest/runtime/limen-run-logged'))


class RunLogged(unittest.TestCase):
    def test_setup_notice_is_detached_and_keeps_the_original_open_error(self):
        from unittest import mock
        for failure in (None, FileNotFoundError('missing notice helper')):
            with self.subTest(callback_failure=bool(failure)), tempfile.TemporaryDirectory() as directory:
                log = Path(directory) / 'log-is-a-directory'
                log.mkdir()
                with mock.patch('subprocess.Popen', side_effect=failure) as spawn:
                    with self.assertRaises(IsADirectoryError):
                        D['run'](log, ['must-not-start'], startup_error_argv=['notice', '--error', 'Steam could not start'])
                spawn.assert_called_once()
                self.assertEqual(spawn.call_args.args[0][:3], ['notice', '--error', 'Steam could not start'])
                self.assertNotIn(str(log), spawn.call_args.args[0][3])
                self.assertIn('choose Help → Report a Problem… in Limen', spawn.call_args.args[0][3])
                self.assertEqual(spawn.call_args.kwargs, dict(stdin=subprocess.DEVNULL,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                 start_new_session=True))
                spawn.return_value.wait.assert_not_called()

    def test_failed_child_exec_notice_does_not_replace_the_exec_error(self):
        from unittest import mock
        with tempfile.TemporaryDirectory() as directory:
            original_error = FileNotFoundError('original client exec failure')
            with mock.patch('subprocess.Popen', side_effect=[original_error, mock.Mock()]) as spawn:
                with self.assertRaises(FileNotFoundError) as caught:
                    D['run'](Path(directory) / 'log', ['missing-client'],
                             startup_error_argv=['notice', '--error', 'Steam could not start'])
            self.assertIs(caught.exception, original_error)
            self.assertEqual(spawn.call_count, 2)
            self.assertEqual(spawn.call_args_list[0].args[0], ['missing-client'])
            self.assertEqual(spawn.call_args_list[1].args[0][:3],
                             ['notice', '--error', 'Steam could not start'])

    def test_child_exit_and_signal_status_do_not_invoke_setup_notice(self):
        from unittest import mock
        with tempfile.TemporaryDirectory() as directory:
            for status in (0, 17, 42, 143):
                with self.subTest(status=status):
                    code = ('import os,signal; os.kill(os.getpid(), signal.SIGTERM)'
                            if status == 143 else 'raise SystemExit(' + str(status) + ')')
                    with mock.patch('subprocess.Popen', wraps=subprocess.Popen) as spawn:
                        self.assertEqual(D['run'](Path(directory) / 'log',
                            [sys.executable, '-c', code], startup_error_argv=['forbidden-notice']), status)
                    self.assertEqual(spawn.call_count, 1)
                    self.assertEqual(spawn.call_args.args[0], [sys.executable, '-c', code])

    def test_flood_keeps_header_tail_exit_and_unlimited_game_file(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            log = root / 'launch.log'
            log.write_bytes(b'original launch header\n')
            game = root / 'save'
            code = ('import os, pathlib, sys\n'
                    'pathlib.Path(sys.argv[1]).write_bytes(b"s" * 1000000)\n'
                    'os.write(1, b"verbose" * 200000)\n'
                    'os.write(2, b"\\nLIMEN_GAME_RECOVERY:late failure\\n")\n'
                    'raise SystemExit(37)\n')
            self.assertEqual(D['run'](log, [sys.executable, '-c', code, str(game)], limit=4096), 37)
            self.assertLessEqual(log.stat().st_size, 4096)
            self.assertTrue(log.read_bytes().startswith(b'original launch header\n'))
            self.assertIn(b'LIMEN_LAUNCHER_LOG_CAPPED', log.read_bytes())
            self.assertTrue(log.read_bytes().endswith(b'LIMEN_GAME_RECOVERY:late failure\n'))
            self.assertEqual(game.stat().st_size, 1000000)
            self.assertEqual(D['run'](log, [sys.executable, '-c', 'print("second run")'], limit=4096), 0)
            self.assertLessEqual(log.stat().st_size, 4096)
            self.assertTrue(log.read_bytes().endswith(b'second run\n'))

    def test_old_oversize_file_is_compacted_and_symlink_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / 'launch.log'
            log.write_bytes(b'h' * 1000000 + b'previous ending\n')
            self.assertEqual(D['run'](log, [sys.executable, '-c', 'print("done")'], limit=4096), 0)
            self.assertLessEqual(log.stat().st_size, 4096)
            self.assertIn(b'previous ending\n', log.read_bytes())
            alias = log.with_name('alias')
            alias.symlink_to(log)
            with self.assertRaises(OSError):
                D['run'](alias, [sys.executable, '-c', 'raise SystemExit(99)'], limit=4096)

    def test_completed_parent_does_not_wait_for_inherited_pipe(self):
        with tempfile.TemporaryDirectory() as directory:
            # A real inherited stdout, released by a private readiness pipe;
            # no orphan processes or timing baseline is left by this test.
            read_fd, write_fd = os.pipe()
            code = ('import os, sys\n'
                    'if os.fork() == 0:\n'
                    ' os.read(int(sys.argv[1]), 1); os._exit(0)\n'
                    'raise SystemExit(17)\n')
            original = D['run'].__globals__['subprocess'].Popen
            def spawn(*args, **kwargs):
                return original(*args, **kwargs, pass_fds=(read_fd,))
            from unittest.mock import patch
            try:
                with patch('subprocess.Popen', side_effect=spawn):
                    self.assertEqual(D['run'](Path(directory) / 'log',
                        [sys.executable, '-c', code, str(read_fd)], limit=4096), 17)
            finally:
                os.write(write_fd, b'x')
                os.close(write_fd)
                os.close(read_fd)


if __name__ == '__main__':
    unittest.main()
