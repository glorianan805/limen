"""Check the DRM-to-labwc resize handoff without booting a VM."""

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
from pathlib import Path
import subprocess
import json
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
LOADER = SourceFileLoader(
    "limen_wayland_display_follow",
    str(ROOT / "guest/runtime/limen-wayland-display-follow"),
)
FOLLOW = module_from_spec(spec_from_loader(LOADER.name, LOADER))
LOADER.exec_module(FOLLOW)
REAL_DISPLAY_MODE_OWNED = FOLLOW.display_mode_owned


class WaylandDisplayFollowTests(unittest.TestCase):
    def setUp(self):
        ownership = patch.object(FOLLOW, 'display_mode_owned', return_value=False)
        self.ownership = ownership.start()
        self.addCleanup(ownership.stop)

    def test_fullscreen_or_unknown_ownership_never_queries_or_changes_modes(self):
        for owned in (True, None):
            self.ownership.return_value = owned
            with patch.object(FOLLOW, 'requested_modes') as modes, \
                 patch.object(FOLLOW.subprocess, 'run') as run:
                self.assertIsNone(FOLLOW.reconcile())
            modes.assert_not_called()
            run.assert_not_called()

    def test_fullscreen_starting_during_retry_prevents_another_modeset(self):
        self.ownership.side_effect = [False, True]
        with patch.object(FOLLOW, 'requested_modes', return_value={'Virtual-1': '1280x720'}), \
             patch.object(FOLLOW, 'query_current_modes', return_value={'Virtual-1': '800x500'}), \
             patch.object(FOLLOW.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, '', '')) as run, \
             patch.object(FOLLOW.time, 'sleep'), patch('builtins.print'):
            self.assertIsNone(FOLLOW.reconcile())
        self.assertEqual(run.call_count, 1)

    def test_missing_bridge_is_unknown(self):
        with patch.dict(FOLLOW.os.environ, {'XDG_RUNTIME_DIR': '/nonexistent/limen-test'}):
            # Call the real function while the default observation is mocked.
            self.assertIsNone(REAL_DISPLAY_MODE_OWNED())

    def test_only_successful_boolean_socket_reports_authorize_modesets(self):
        for report, expected in [
                ({'display_mode_owned': False}, False),
                ({'display_mode_owned': True}, True),
                ({'display_mode_owned': False, 'error': True}, None),
                ({}, None), ({'display_mode_owned': 0}, None), ([], None)]:
            with self.subTest(report=report), \
                 patch.dict(FOLLOW.os.environ, {'XDG_RUNTIME_DIR': '/run/user/1000'}), \
                 patch.object(FOLLOW.socket, 'socket') as socket:
                client = socket.return_value.__enter__.return_value
                client.makefile.return_value.readline.return_value = json.dumps(report).encode() + b'\n'
                self.assertIs(REAL_DISPLAY_MODE_OWNED(), expected)

    def test_matching_size_at_wrong_or_missing_rate_does_not_pass(self):
        self.assertFalse(FOLLOW.same_mode('1280x720@60', '1280x720@120'))
        self.assertFalse(FOLLOW.same_mode('1280x720', '1280x720@30'))
        self.assertTrue(FOLLOW.same_mode('1280x720@119.998', '1280x720@120'))

    def test_rate_selection_requires_observed_adoption(self):
        with patch.object(FOLLOW, 'requested_modes', return_value={'Virtual-1': '1280x720@30.000'}), \
             patch.object(FOLLOW, 'query_current_timings', return_value={'Virtual-1': '1280x720@60.000'}), \
             patch.object(FOLLOW.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, '', '')) as run, \
             patch.object(FOLLOW.time, 'sleep'), patch('builtins.print'):
            self.assertFalse(FOLLOW.reconcile())
        self.assertEqual(run.call_count, 3)
        self.assertEqual(run.call_args.args[0], ['wlr-randr', '--output', 'Virtual-1', '--custom-mode', '1280x720@30.000'])

    def test_kernel_preferred_mode_wins_over_stale_compositor_list(self):
        with tempfile.TemporaryDirectory() as directory:
            connector = Path(directory) / "card0-Virtual-1"
            connector.mkdir()
            (connector / "status").write_text("connected\n")
            (connector / "modes").write_text("3024x1700\n4096x2160\n")
            self.assertEqual(
                FOLLOW.requested_modes(Path(directory)),
                {"Virtual-1": "3024x1700"},
            )

    def test_current_mode_parsing_ignores_preferred_without_current(self):
        output = '''Virtual-1 "(null) (null) (Virtual-1)"
  Modes:
    2560x1440 px, 59.973999 Hz (preferred)
    1920x1080 px, 60.000000 Hz (current)
'''
        self.assertEqual(FOLLOW.current_modes(output), {"Virtual-1": "1920x1080"})

    def test_current_custom_mode_has_no_refresh_comma(self):
        output = '''Virtual-1 "(null) (null) (Virtual-1)"
  Modes:
    2560x1440 px, 59.973999 Hz (preferred)
    3024x1700 px (current)
'''
        self.assertEqual(FOLLOW.current_modes(output), {"Virtual-1": "3024x1700"})

    def test_reconcile_requests_custom_mode_and_verifies_adoption(self):
        with patch.object(FOLLOW, "requested_modes", return_value={"Virtual-1": "3024x1700"}), \
             patch.object(FOLLOW, "query_current_modes", side_effect=[
                 {"Virtual-1": "2560x1440"}, {"Virtual-1": "3024x1700"},
             ]), \
             patch.object(FOLLOW.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "", "")) as run, \
             patch("builtins.print"):
            self.assertTrue(FOLLOW.reconcile())
        run.assert_called_once_with(
            ["wlr-randr", "--output", "Virtual-1", "--custom-mode", "3024x1700"],
            capture_output=True, text=True, timeout=3, check=False,
        )

    def test_already_current_mode_does_not_submit_another_modeset(self):
        with patch.object(FOLLOW, "requested_modes", return_value={"Virtual-1": "3024x1700"}), \
             patch.object(FOLLOW, "query_current_modes", return_value={"Virtual-1": "3024x1700"}), \
             patch.object(FOLLOW.subprocess, "run") as run:
            self.assertTrue(FOLLOW.reconcile())
        run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
