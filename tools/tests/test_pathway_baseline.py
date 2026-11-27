"""Ordered build provenance and refusal to invent application-frame costs."""

import copy
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from pathway_baseline import baseline_audit, capture_build_provenance


def reviewed_profile():
    return {
        'run_id': 'test-cold',
        'backend': 'dxvk-kosmickrisp',
        'comparison_identity': {
            'machine': {'power_source': 'AC Power', 'power_mode': 0},
            'settings': {'require_foreground': True},
            'components': {
                'patch_order': ['first.patch', 'second.patch'],
                'guest_loaded': {'libraries': [{'sha256': 'recorded'}]},
            },
        },
        'identity_verified': True,
        'clean_shutdown': True,
        'disk_clean': True,
        'visual_review': {'correct_frames': True},
        'measurements': {
            'layers': {},
            'spans': {'host_driver': {'amortized_ms_per_present_callback': 3}},
        },
    }


class BuildProvenanceTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.metadata = self.root / 'build/driver/build.lock'
        self.metadata.parent.mkdir(parents=True)

    def components(self, text):
        self.metadata.write_text(text)
        return {
            'host_driver': {
                'build/driver/build.lock': hashlib.sha256(text.encode()).hexdigest(),
            },
        }

    def test_keeps_exact_patch_order_and_source_text(self):
        text = 'source=revision\npatches=second.patch,first.patch\n'

        result = capture_build_provenance(self.components(text), self.root)

        self.assertEqual(result['errors'], [])
        document = result['documents']['host_driver.build/driver/build.lock']
        self.assertEqual(document['text'], text)

    def test_changed_metadata_is_rejected_instead_of_substituted(self):
        components = self.components('source=old\n')
        self.metadata.write_text('source=new\n')

        result = capture_build_provenance(components, self.root)

        self.assertEqual(result['documents'], {})
        self.assertIn('changed after launch', result['errors'][0])

    def test_missing_metadata_is_reported(self):
        components = self.components('source=revision\n')
        self.metadata.unlink()

        result = capture_build_provenance(components, self.root)

        self.assertEqual(result['documents'], {})
        self.assertEqual(len(result['errors']), 1)

    def test_symlink_cannot_read_outside_checkout_cache(self):
        self.metadata.symlink_to(self.root / 'private.lock')

        result = capture_build_provenance(
            {'host_driver': {'build/driver/build.lock': 'hash'}}, self.root,
        )

        self.assertIn('outside checkout cache', result['errors'][0])

    def test_embedded_launch_lock_does_not_read_current_files(self):
        text = 'source=old\npatches=b.patch,a.patch\n'

        result = capture_build_provenance({'venus_build_lock': text}, self.root)

        self.assertEqual(result['documents']['venus_build_lock']['text'], text)


class BaselineAuditTests(unittest.TestCase):
    def test_inclusive_spans_do_not_supply_exclusive_layer_costs(self):
        result = baseline_audit(reviewed_profile())

        self.assertFalse(result['baseline_ready'])
        self.assertIn('host_driver_cpu', result['missing_exclusive_layers'])
        row = result['exclusive_layer_coverage']['host_driver_cpu']
        self.assertIsNone(row['exclusive_ms_per_frame'])

    def test_patch_order_changes_comparison_identity(self):
        original = reviewed_profile()
        reversed_order = copy.deepcopy(original)
        reversed_order['comparison_identity']['components']['patch_order'].reverse()

        self.assertNotEqual(
            baseline_audit(original)['identity_sha256'],
            baseline_audit(reversed_order)['identity_sha256'],
        )

    def test_audit_does_not_change_the_original_profile(self):
        profile = reviewed_profile()
        original = copy.deepcopy(profile)

        baseline_audit(profile)

        self.assertEqual(profile, original)

    def test_battery_power_is_a_baseline_error(self):
        profile = reviewed_profile()
        profile['comparison_identity']['machine']['power_source'] = 'Battery Power'

        result = baseline_audit(profile)

        self.assertIn('AC Power and powermode 0 not verified', result['qualification_errors'])

    def test_reviewed_frames_do_not_hide_harness_failure(self):
        profile = reviewed_profile()
        profile['failure'] = 'window capture denied'

        result = baseline_audit(profile)

        self.assertTrue(any('harness failure' in error for error in result['qualification_errors']))

    def test_empty_guest_mappings_are_not_library_proof(self):
        profile = reviewed_profile()
        profile['comparison_identity']['components']['guest_loaded']['libraries'] = []

        result = baseline_audit(profile)

        self.assertIn('guest loaded-library identities missing', result['qualification_errors'])

    def test_arbitrary_layer_totals_cannot_register_a_baseline(self):
        from pathway_measurement import LAYERS

        profile = reviewed_profile()
        profile['measurements']['layers'] = {
            layer: {'exclusive_ms_per_frame': 0} for layer in LAYERS
        }

        result = baseline_audit(profile)

        self.assertFalse(result['baseline_ready'])
        self.assertTrue(result['required_collectors'])

    def test_cli_writes_audit_and_exits_two_without_changing_profile(self):
        script = Path(__file__).resolve().parents[1] / 'profile_pathway.py'
        with tempfile.TemporaryDirectory() as directory:
            profile = Path(directory) / 'run.json'
            output = Path(directory) / 'audit.json'
            original = json.dumps(reviewed_profile())
            profile.write_text(original)

            process = subprocess.run(
                [sys.executable, str(script), 'baseline-audit', str(profile),
                 '--output', str(output)],
                capture_output=True,
                text=True,
            )

            self.assertEqual(process.returncode, 2, process.stderr)
            self.assertEqual(profile.read_text(), original)
            result = json.loads(output.read_text())
            self.assertEqual(result['baselines_registered'], 0)


if __name__ == '__main__':
    unittest.main()
