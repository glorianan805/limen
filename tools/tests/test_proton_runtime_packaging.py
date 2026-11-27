"""Exercise paired frozen Proton admission without building or running Wine."""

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
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class FrozenProtonTests(unittest.TestCase):
    def setUp(self):
        results = ROOT / "build/results/prerelease-proton-packaging-tests"
        results.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(dir=results)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        source = (ROOT / "scripts/build-runtime-guest").read_text()
        start = source.index('if test -n "$proton_frozen"; then')
        stop = source.index('\nvenus_runtime=', start)
        self.block = """set -eu
shasum() {
    if test "${3:-}" = -c; then return 0; fi
    printf 'fixture-digest  fixture\\n'
}
""" + source[start:stop]
        self.lock = ("proton_revision=5b89db940e0ebe3a137a6009a3589232fe084c09\n"
                     "fex_revision=1cc4b93e7a71c883ec021b71359f136394dc1f3c\n"
                     "fex_description=FEX-2607\n")
        # Valid fixture for unrelated metadata; cases below independently remove
        # the targeted upstream fix, paired artifact, or stable-source identity.
        self.lock += "".join(key + "=fixture-digest\n" for key in
                             re.findall(r"(\w+_sha256):(?:proton|fex|dxvk)/", self.block))
        (self.root / "build.lock").write_text(self.lock)
        for name in ("libarm64ecfex", "libwow64fex"):
            for directory, suffix in (("files/lib/wine/aarch64-unix", ".so"),
                    ("files/lib/wine/aarch64-windows", ".dll"),
                    ("files/share/default_pfx_arm64/drive_c/windows/system32", ".dll")):
                path = self.root / directory / (name + suffix)
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes((name + suffix).encode())

    def accept(self, **variables):
        return subprocess.run(["sh", "-c", self.block],
            env=dict(os.environ, project_dir=str(ROOT), proton_frozen=str(self.root),
                     LIMEN_PROTON_PROFILE="stable", LIMEN_RUNTIME_OUTPUT_ROOT=str(self.root / "out"))
                | variables, capture_output=True, text=True, timeout=5)

    def test_current_paired_component_is_accepted(self):
        result = self.accept()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_missing_process_path_fix_is_rejected(self):
        (self.root / "build.lock").write_text(self.lock.replace(
            "fex_process_config_path_patch_sha256=fixture-digest\n", ""))
        self.assertNotEqual(self.accept().returncode, 0)

    def test_whole_other_fex_pin_is_not_mixed(self):
        (self.root / "build.lock").write_text(self.lock.replace("FEX-2607", "FEX-2610"))
        self.assertNotEqual(self.accept().returncode, 0)

    def test_missing_unix_side_of_either_pair_is_rejected(self):
        for name in ("libarm64ecfex", "libwow64fex"):
            with self.subTest(name=name):
                path = self.root / "files/lib/wine/aarch64-unix" / (name + ".so")
                original = path.read_bytes()
                path.unlink()
                self.assertNotEqual(self.accept().returncode, 0)
                path.write_bytes(original)

    def test_stale_default_prefix_copy_is_rejected(self):
        prefix = self.root / "files/share/default_pfx_arm64/drive_c/windows/system32"
        for name in ("libarm64ecfex", "libwow64fex"):
            with self.subTest(name=name):
                path = prefix / (name + ".dll")
                original = path.read_bytes()
                path.write_bytes(b"old bridge")
                self.assertNotEqual(self.accept().returncode, 0)
                path.write_bytes(original)

    def test_frozen_component_requires_isolated_stable_output(self):
        for variables in ({"LIMEN_RUNTIME_OUTPUT_ROOT": ""},
                          {"LIMEN_PROTON_PROFILE": "fex-2610-candidate"},
                          {"proton_frozen": "relative/runtime"}):
            with self.subTest(variables=variables):
                self.assertNotEqual(self.accept(**variables).returncode, 0)


if __name__ == "__main__":
    unittest.main()
