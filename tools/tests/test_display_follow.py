"""Pure parsing and bounded process-contract tests for guest RandR following."""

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
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
LOADER = SourceFileLoader("limen_display_follow", str(ROOT / "guest/runtime/limen-display-follow"))
FOLLOW = module_from_spec(spec_from_loader(LOADER.name, LOADER))
LOADER.exec_module(FOLLOW)


class DisplayFollowTests(unittest.TestCase):
    def test_same_size_different_refresh_is_not_already_adopted(self):
        query = 'Virtual-1 connected primary 1280x720+0+0\n   1280x720 30.00+ 60.00 120.00*\n'
        self.assertEqual(FOLLOW.selected_timings(query), ('Virtual-1', '1280x720@120.000', '1280x720@30.000'))
        with patch.object(FOLLOW, 'current_state', side_effect=[
            ('Virtual-1', '1280x720@120.000', '1280x720@30.000'),
            ('Virtual-1', '1280x720@30.000', '1280x720@30.000'),
        ]), patch.object(FOLLOW.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, '', '')) as run, patch.object(FOLLOW, 'update_desktop_appearance'):
            self.assertTrue(FOLLOW.reconcile())
        self.assertEqual(run.call_args.args[0], ['xrandr', '--output', 'Virtual-1', '--mode', '1280x720', '--rate', '30.000'])

    def test_default_dock_shrinks_with_visible_desktop_at_both_scales(self):
        self.assertEqual(FOLLOW.dock_icon_size("640x360", 1), 28)
        self.assertEqual(FOLLOW.dock_icon_size("1280x720", 2), 28)
        self.assertEqual(FOLLOW.dock_icon_size("1280x720", 1), 48)

    def test_manual_dock_size_is_not_replaced(self):
        with tempfile.TemporaryDirectory() as directory:
            config = Path(directory) / "limen"
            config.mkdir()
            (config / "dock-defaults-v1").write_text("1\n")
            with patch.dict(FOLLOW.os.environ, {"XDG_CONFIG_HOME": directory}), patch.object(
                FOLLOW.subprocess, "run",
                return_value=subprocess.CompletedProcess([], 0, "40\n", ""),
            ) as run:
                FOLLOW.update_dock_size("640x360")
                FOLLOW.update_dock_size("1280x720")
            self.assertEqual((config / "dock-auto-icon-size").read_text(), "manual\n")
            self.assertEqual(run.call_count, 1)

    def test_current_geometry_is_not_the_star_in_a_stale_mode_list(self):
        query = """Screen 0: current 2560 x 1440
Virtual-1 connected primary 2560x1440+0+0 (normal)
   1872x1056 60.00+
   1920x1080 60.00
"""
        self.assertEqual(FOLLOW.selected_output(query), ("Virtual-1", "2560x1440", "1872x1056"))

    def test_prefers_primary_and_does_not_mix_output_modes(self):
        query = """Virtual-2 connected 800x600+1920+0
   800x600 60.00*+
Virtual-1 connected primary 1920x1080+0+0
   1920x1080 60.00*+
Virtual-3 disconnected
   9999x9999 60.00+
"""
        self.assertEqual(FOLLOW.selected_output(query), ("Virtual-1", "1920x1080", "1920x1080"))

    def test_missing_primary_uses_first_connected_and_missing_modes_are_safe(self):
        self.assertEqual(FOLLOW.selected_output("Virtual-1 connected\n   640x480 60+\n"), ("Virtual-1", "", "640x480"))
        self.assertIsNone(FOLLOW.selected_output("Virtual-1 disconnected\n"))
        self.assertEqual(FOLLOW.selected_output("Virtual-1 connected 640x480+0+0\n"), ("Virtual-1", "640x480", ""))

    def test_no_hardware_reprobe_from_event_handler(self):
        with patch.object(FOLLOW.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "Virtual-1 connected 640x480+0+0\n   640x480 60*+\n", "")) as run:
            FOLLOW.current_state()
        self.assertEqual(run.call_args.args[0], ["xrandr", "--current"])

    def test_command_success_is_not_mode_adoption(self):
        with patch.object(FOLLOW, "current_state", return_value=("Virtual-1", "1280x720", "1920x1080")), patch.object(FOLLOW.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "", "")) as run, patch.object(FOLLOW.time, "sleep"), patch("builtins.print"):
            self.assertFalse(FOLLOW.reconcile())
        self.assertEqual(run.call_count, 3)

    def test_verified_adoption_stops_after_one_modeset(self):
        with patch.object(FOLLOW, "current_state", side_effect=[("Virtual-1", "1280x720", "1920x1080"), ("Virtual-1", "1920x1080", "1920x1080")]), patch.object(FOLLOW.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "", "")) as run, patch.object(FOLLOW, "update_desktop_appearance"), patch("builtins.print") as report:
            self.assertTrue(FOLLOW.reconcile())
        self.assertEqual(run.call_count, 1)
        self.assertIn("CONFIRMED", report.call_args.args[0])

    def test_already_adopted_mode_spawns_no_mutator(self):
        with patch.object(FOLLOW, "current_state", return_value=("Virtual-1", "1280x720", "1280x720")), patch.object(FOLLOW.subprocess, "run") as run, patch.object(FOLLOW, "update_desktop_appearance"):
            self.assertTrue(FOLLOW.reconcile())
        run.assert_not_called()

if __name__ == "__main__":
    unittest.main()
