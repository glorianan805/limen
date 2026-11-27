from pathlib import Path
import plistlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check_app_zink_desktop as checks


class IsolatedAppConfigurationTests(unittest.TestCase):
    def test_quiet_power_accepts_normal_and_high_power_on_ac(self):
        for mode in (0, 2):
            self.assertEqual(checks.require_quiet_power(f' powermode {mode}\n',
                             "Now drawing from 'AC Power'"), mode)

    def test_quiet_power_rejects_low_unknown_and_battery(self):
        for settings, source in [('powermode 1', 'AC Power'),
                                 ('', 'AC Power'), ('powermode 2', 'Battery Power')]:
            with self.assertRaises(ValueError):
                checks.require_quiet_power(settings, source)

    def test_quiet_check_rejects_a_change_between_allowed_modes(self):
        checks.require_unchanged_power('powermode 2', 'AC Power', 2)
        with self.assertRaisesRegex(ValueError, 'power mode changed'):
            checks.require_unchanged_power('powermode 0', 'AC Power', 2)

    def setUp(self):
        (checks.ROOT / 'build/bundles').mkdir(parents=True, exist_ok=True)
        self.bundle_directory = tempfile.TemporaryDirectory(dir=checks.ROOT / 'build/bundles')
        self.root_directory = tempfile.TemporaryDirectory(
            prefix='app-zink-embedded-', dir=checks.ROOT / 'build/results')
        self.addCleanup(self.bundle_directory.cleanup)
        self.addCleanup(self.root_directory.cleanup)
        self.bundle = Path(self.bundle_directory.name)
        self.root = Path(self.root_directory.name)
        (self.bundle / 'Contents').mkdir()
        self.info = {
            'LimenTestApplicationSupportRoot': str(self.root),
            'LimenTestDesktopBackend': 'labwc',
        }
        self.write_info()
        (self.root / 'preferences.toml').write_text('''
[graphics]
desktop = "zink-venus-kosmickrisp"
[display]
resize_policy = "follow-window"
''')

    def write_info(self):
        with (self.bundle / 'Contents/Info.plist').open('wb') as stream:
            plistlib.dump(self.info, stream)

    def test_preparation_returns_a_plan_without_running_host_checks(self):
        plan = checks.checked_configuration(self.bundle, self.root)
        self.assertFalse(plan['automatic_qualification'])
        self.assertEqual(plan['data_root'], str(self.root))
        self.assertEqual(plan['release_fence_protocol'], 'default-off')

    def test_unsigned_data_root_is_rejected_without_a_default(self):
        del self.info['LimenTestApplicationSupportRoot']
        self.write_info()
        with self.assertRaisesRegex(ValueError, 'no Application Support fallback'):
            checks.checked_configuration(self.bundle, self.root)

    def test_other_tasks_disks_are_rejected(self):
        with tempfile.TemporaryDirectory(prefix='other-task-', dir=checks.ROOT / 'build/results') as root:
            with self.assertRaisesRegex(ValueError, 'app-zink-embedded'):
                checks.checked_configuration(self.bundle, Path(root))

    def test_legacy_desktop_is_not_substituted(self):
        (self.root / 'preferences.toml').write_text('''
[graphics]
desktop = "virgl-angle"
[display]
resize_policy = "follow-window"
''')
        with self.assertRaisesRegex(ValueError, 'explicitly select zink'):
            checks.checked_configuration(self.bundle, self.root)

    def test_explicit_virgl_comparison_arm_is_accepted(self):
        (self.root / 'preferences.toml').write_text('''
[graphics]
desktop = "virgl-angle"
[display]
resize_policy = "follow-window"
''')
        plan = checks.checked_configuration(self.bundle, self.root, 'virgl-angle')
        self.assertEqual(plan['desktop_profile'], 'virgl-angle')
        self.assertFalse(plan['automatic_qualification'])

    def test_unknown_desktop_comparison_arm_is_rejected(self):
        with self.assertRaisesRegex(ValueError, 'unsupported desktop'):
            checks.checked_configuration(self.bundle, self.root, 'automatic')
