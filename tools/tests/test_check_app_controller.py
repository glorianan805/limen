"""The live-check script must fail closed outside a signed isolated root."""
import importlib.util
from pathlib import Path
import plistlib
import tempfile
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location(
    "check_app_controller", Path(__file__).resolve().parents[1] / "check_app_controller.py"
)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


class ControllerPlanTests(unittest.TestCase):
    def test_quiet_power_accepts_high_and_normal_only_on_ac(self):
        for mode in (0, 2):
            self.assertTrue(MODULE.quiet_power_allowed(f" powermode {mode}\n", "AC Power"))
            self.assertFalse(MODULE.quiet_power_allowed(f" powermode {mode}\n", "Battery Power"))
        self.assertFalse(MODULE.quiet_power_allowed("powermode 1", "AC Power"))
        self.assertFalse(MODULE.quiet_power_allowed("", "AC Power"))

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.bundle = self.root / "build/bundles/Limen.app"
        self.data_root = self.root / "build/results/app-controller-test"
        (self.bundle / "Contents").mkdir(parents=True)
        self.data_root.mkdir(parents=True)
        self.write_root(self.data_root)
        override = patch.object(MODULE, "ROOT", self.root)
        override.start()
        self.addCleanup(override.stop)

    def write_root(self, data_root):
        (self.bundle / "Contents/Info.plist").write_bytes(plistlib.dumps({
            "LimenTestApplicationSupportRoot": str(data_root)
        }))

    def test_plan_requires_manual_game_and_frame_review(self):
        plan = MODULE.checked_plan(self.bundle, self.data_root)
        self.assertFalse(plan["automatic_qualification"])
        self.assertEqual(plan["data_root"], str(self.data_root))
        self.assertTrue(any("actual game frame" in step for step in plan["steps"]))

    def test_signed_root_mismatch_is_rejected(self):
        self.write_root(self.root / "other")
        with self.assertRaisesRegex(ValueError, "signed isolated data root"):
            MODULE.checked_plan(self.bundle, self.data_root)

    def test_other_task_results_cannot_be_used(self):
        other = self.root / "build/results/runtime4-real-copy-20261003"
        other.mkdir()
        self.write_root(other)
        with self.assertRaisesRegex(ValueError, "app-controller"):
            MODULE.checked_plan(self.bundle, other)
