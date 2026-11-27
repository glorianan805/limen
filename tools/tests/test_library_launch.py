"""CPU-only Steam handoff fixtures; never execute Steam or connect to a desktop."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[2]
LOADER = SourceFileLoader('library_window_control', str(ROOT / 'guest/runtime/limen-window-control'))
CONTROL = module_from_spec(spec_from_loader(LOADER.name, LOADER))
LOADER.exec_module(CONTROL)


class LibrarySteamLaunchTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.uid = patch.object(CONTROL.os, 'getuid', return_value=1000)
        self.uid.start()
        self.addCleanup(self.uid.stop)
        self.env = patch.dict(os.environ, {
            'XDG_RUNTIME_DIR': self.directory.name, 'WAYLAND_DISPLAY': 'wayland-test',
            'DBUS_SESSION_BUS_ADDRESS': 'unix:path=/test/session-bus',
        })
        self.env.start()
        self.addCleanup(self.env.stop)
        self.child = Mock()
        self.child.poll.return_value = None
        self.popen = patch.object(CONTROL.subprocess, 'Popen', return_value=self.child)
        self.spawn = self.popen.start()
        self.addCleanup(self.popen.stop)
        self.launcher = CONTROL.SteamLauncher()

    def request(self, app_id=480, request_id=1):
        return {'action': 'launch-steam', 'app_id': app_id, 'request_id': request_id}

    def test_exact_uri_inherits_full_desktop_environment_without_shell_or_kill(self):
        self.launcher.launch(self.request())
        args, kwargs = self.spawn.call_args
        self.assertEqual(args[0], ['/usr/local/bin/limen-steam', 'steam://rungameid/480'])
        self.assertNotIn('shell', kwargs)
        self.assertNotIn('env', kwargs)
        self.assertTrue(kwargs['start_new_session'])
        self.assertIn('Opening the app in Steam', self.launcher.result['message'])
        self.child.kill.assert_not_called()
        self.child.terminate.assert_not_called()
        self.child.wait.assert_not_called()

    def test_invalid_ids_and_root_never_spawn(self):
        for value in [0, -1, True, '480', '480; touch /tmp/no', 2**32]:
            with self.assertRaises(ValueError):
                self.launcher.launch(self.request(app_id=value))
        for value in [0, True, -1, 2**64]:
            with self.assertRaises(ValueError):
                self.launcher.launch(self.request(request_id=value))
        with patch.object(CONTROL.os, 'getuid', return_value=0), self.assertRaises(ValueError):
            self.launcher.launch(self.request())
        self.spawn.assert_not_called()

    def test_duplicate_request_is_not_replayed_and_identity_reuse_refuses(self):
        self.launcher.launch(self.request())
        self.launcher.launch(self.request())
        self.assertEqual(self.spawn.call_count, 1)
        with self.assertRaisesRegex(ValueError, 'reused'):
            self.launcher.launch(self.request(app_id=20))

    def test_missing_helper_and_later_nonzero_exit_stay_visible(self):
        self.spawn.side_effect = OSError('helper missing')
        self.launcher.launch(self.request())
        self.assertTrue(self.launcher.result['error'])
        self.assertIn('helper missing', self.launcher.result['message'])
        self.spawn.side_effect = None
        self.launcher.launch(self.request(request_id=2))
        self.child.poll.return_value = 7
        self.launcher.poll()
        self.assertEqual(self.launcher.children, [])
        self.assertTrue(self.launcher.result['error'])
        self.assertIn('error 7', self.launcher.result['message'])

    def test_outstanding_children_are_bounded_without_termination(self):
        for number in range(1, 9):
            self.launcher.launch(self.request(request_id=number))
        with self.assertRaisesRegex(ValueError, 'still opening an app'):
            self.launcher.launch(self.request(request_id=9))
        self.assertEqual(self.spawn.call_count, 8)
        self.child.kill.assert_not_called()

    def test_service_advertises_and_returns_correlated_acknowledgement(self):
        service = CONTROL.WindowService()
        service.bridge = Mock()
        service.bridge.windows = {}
        service.bridge.request.return_value = {'windows': [], 'message': ''}
        report = service.request(self.request())
        self.assertTrue(report['steam_launch_supported'])
        self.assertEqual(report['steam_launch_result']['request_id'], 1)
        self.assertEqual(report['steam_launch_result']['app_id'], 480)
        self.assertFalse(report['display_mode_owned'])
        service.bridge.request.assert_called_once_with({'action': 'list'})

    def test_service_defers_modesets_without_a_window_table(self):
        service = CONTROL.WindowService()
        service.bridge = Mock(spec=['request'])
        service.bridge.request.return_value = {'windows': [], 'message': ''}
        report = service.request(self.request())
        self.assertTrue(report['display_mode_owned'])
        self.assertEqual(report['steam_launch_result']['request_id'], 1)


if __name__ == '__main__':
    unittest.main()
