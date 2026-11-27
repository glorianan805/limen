"""The acceptance wrapper must refuse personal/user-test storage before writes."""
import importlib.util
import json
from pathlib import Path
import plistlib
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('check_prerelease', Path(__file__).parents[1] / 'check_prerelease.py')
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class StorageTests(unittest.TestCase):
    def test_fsck_follows_the_published_refresh_generation_and_refuses_escape(self):
        with tempfile.TemporaryDirectory() as directory:
            support = Path(directory)
            parent = support / 'machines/default'
            parent.mkdir(parents=True)
            self.assertEqual(gate.selected_disk(support), parent / 'runtime.ext4')
            name = 'runtime-5-' + 'a' * 64 + '.ext4'
            (parent / 'machine.json').write_text(json.dumps({'disk_filename': name}))
            self.assertEqual(gate.selected_disk(support), parent / name)
            (parent / 'machine.json').write_text(json.dumps({'disk_filename': '../personal.ext4'}))
            with self.assertRaisesRegex(ValueError, 'unsafe'):
                gate.selected_disk(support)
    def test_firefox_dangling_lock_and_private_profile_are_not_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / 'source'
            profile = source / 'firefox-profile'
            profile.mkdir(parents=True)
            (profile / 'lock').symlink_to('guest-host:+638')
            (profile / 'cookies.sqlite').write_text('private fixture')
            (source / 'firefox-crashes.json').write_text('{"main_exit":0}')
            gate.copy_diagnostic_tree(source, root / 'evidence')
            self.assertFalse((root / 'evidence/firefox-profile').exists())
            self.assertEqual((root / 'evidence/firefox-crashes.json').read_text(), '{"main_exit":0}')

    def test_pending_network_does_not_hide_local_graphics_failures(self):
        selected = gate.workflow_selection(None, pending_network=True, restricted=True)
        self.assertFalse(gate.NETWORK_CHECKS.intersection(selected))
        self.assertNotIn('game-d3d9', selected)
        self.assertNotIn('steam-login', selected)
        self.assertIn('game-opengl', selected)
        self.assertIn('clipboard', selected)

    def test_default_gate_tests_the_shipped_browser(self):
        self.assertIn('browser-real-sites-5-minutes', gate.workflow_selection(None))
        self.assertNotIn('firefox-real-sites-5-minutes', gate.workflow_selection(None))

    def test_explicit_steam_check_cannot_start_a_fresh_client(self):
        with self.assertRaisesRegex(ValueError, 'approved validation machine'):
            gate.workflow_selection(['steam-login'])

    def test_download_shard_includes_its_real_browser_prerequisite(self):
        selected = gate.workflow_selection(['guest-download', 'downloaded-windows-exe'])
        self.assertIn('browser-official-download', selected)
        self.assertNotIn('browser-real-sites-5-minutes', selected)

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.results = self.root / 'build/results'
        self.results.mkdir(parents=True)
        self.bundle = self.root / 'build/bundles/Limen-Prerelease-20261011-rc1.app'
        (self.bundle / 'Contents').mkdir(parents=True)
        self.output = self.results / 'prerelease-acceptance-fixture'
        self.patch = patch.multiple(gate, ROOT=self.root, RESULTS=self.results)
        self.patch.start()
        self.addCleanup(self.patch.stop)

    def info(self, path):
        (self.bundle / 'Contents/Info.plist').write_bytes(plistlib.dumps({
            'LimenTestApplicationSupportRoot': str(path),
            'LimenTestCacheRoot': str(self.results / 'owned/cache')}))

    def test_output_under_user_root_and_protected_cache_are_rejected(self):
        self.info(self.results / 'owned/data')
        with self.assertRaises(ValueError):
            gate.checked_paths(self.bundle, self.results / 'prerelease-20261011/data/prerelease-acceptance-new')
        info = plistlib.loads((self.bundle / 'Contents/Info.plist').read_bytes())
        info['LimenTestCacheRoot'] = str(self.results / 'prerelease-20261011/cache')
        (self.bundle / 'Contents/Info.plist').write_bytes(plistlib.dumps(info))
        with self.assertRaises(ValueError):
            gate.checked_paths(self.bundle, self.output)
        self.assertFalse(self.output.exists())

    def test_protected_user_root_and_personal_root_are_rejected(self):
        for path in [self.results / 'prerelease-20261011/data',
                     self.results / 'prerelease-20261013-rc24/data',
                     self.results / 'prerelease-20261014-rc26/data',
                     self.root / 'Library/Application Support/Limen']:
            self.info(path)
            with self.assertRaises(ValueError):
                gate.checked_paths(self.bundle, self.output)
            self.assertFalse(self.output.exists())
            self.assertFalse(path.exists())

    def test_new_user_rc_cache_is_rejected(self):
        self.info(self.results / 'owned/data')
        info = plistlib.loads((self.bundle / 'Contents/Info.plist').read_bytes())
        info['LimenTestCacheRoot'] = str(self.results / 'prerelease-20261013-rc25/cache')
        (self.bundle / 'Contents/Info.plist').write_bytes(plistlib.dumps(info))
        with self.assertRaises(ValueError):
            gate.checked_paths(self.bundle, self.output)

    def test_fresh_candidate_is_accepted_without_creating_storage(self):
        signed = self.results / 'prerelease-acceptance-fixture/data'
        self.info(signed)
        self.assertEqual(gate.checked_paths(self.bundle, self.output), (self.bundle, self.output, signed))
        self.assertFalse(self.output.exists())

    def test_existing_results_are_not_overwritten(self):
        self.info(self.results / 'owned/data')
        self.output.mkdir()
        with self.assertRaises(ValueError):
            gate.checked_paths(self.bundle, self.output)

    def test_workflow_preferences_keep_required_fields_and_do_not_mutate_inventory(self):
        prefs = {'graphics': {'desktop': 'virgl-angle', 'api_stacks': {'d3d11': 'dxvk-kosmickrisp'}},
                 'vm': {'cpus': 4, 'memory_mib': 8192, 'input': True}, 'display': {'width': 1280}}
        inventory = {'profiles': [{'primary_offered': True, 'save_error': None,
                                  'settings': {'preferences': prefs}}]}
        selected = gate.profile_preferences(inventory, 'virgl-angle', 'dxvk-kosmickrisp')
        self.assertEqual(selected, prefs)
        selected['vm']['shared_folders'] = []
        self.assertNotIn('shared_folders', prefs['vm'])
        with self.assertRaises(ValueError):
            gate.profile_preferences(inventory, 'virgl-cgl', 'virgl-cgl')


if __name__ == '__main__':
    unittest.main()
