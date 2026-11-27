"""The A/B selector must remove a previously applied 0008 in either direction."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from pathlib import Path
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[2]


class FexBufferTests(unittest.TestCase):
    def test_control_changes_inputs_and_keeps_cleanup_complete(self):
        source = (ROOT / 'scripts/build-proton-guest').read_text()
        selection = 'fex_smc_patches=\n' + source.split('fex_smc_patches=\n', 1)[1].split('wine_vao_patch=', 1)[0]
        hashes = []
        for cap in ['128', '512', '', '256']:
            with self.subTest(cap=cap):
                script = f"set -eu\nproject_dir='{ROOT}'\nprofile=fex-2610-candidate\n"
                script += 'fex_cache_patch="$project_dir/patches/fex/0002-2610-drain-cache-and-account-records.patch"\n'
                script += 'fex_recovery_patch="$project_dir/patches/fex/0003-2610-damaged-cache-recovery.patch"\n'
                if cap:
                    script += f'LIMEN_PROTON_FEX_CODE_BUFFER_MIB={cap}\n'
                script += selection + '\nprintf "%s\\n" "$fex_code_buffer_mib" "$fex_smc_patches_sha256" "$fex_smc_patches" "$fex_smc_patches_reversed"\n'
                result = subprocess.run(['sh'], input=script, capture_output=True, text=True)
                if cap == '256':
                    self.assertNotEqual(result.returncode, 0)
                    continue
                self.assertEqual(result.returncode, 0, result.stderr)
                value, digest, selected, reversed_known = result.stdout.strip().splitlines()
                self.assertEqual(value, cap or '512')
                self.assertEqual('0008-2610-' in selected, cap != '128')
                self.assertIn('0008-2610-', reversed_known)
                hashes.append(digest)
        self.assertNotEqual(hashes[0], hashes[1])
        self.assertEqual(hashes[1], hashes[2])


if __name__ == '__main__':
    unittest.main()
