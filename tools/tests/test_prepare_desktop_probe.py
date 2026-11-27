"""A zero checker exit must not turn an unrecovered disk into a bootable seed."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import prepare_desktop_probe
import ext4_image
import subprocess


class ProbeFilesystemTests(unittest.TestCase):
    def test_external_venus_component_is_rejected_before_installation(self):
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(prepare_desktop_probe.subprocess, 'run') as run:
                with self.assertRaises(ValueError):
                    prepare_desktop_probe.verify_venus_component(Path(directory))
                run.assert_not_called()

    def test_venus_component_hash_failure_stops_preparation(self):
        component = prepare_desktop_probe.ROOT / 'build/runtime/venus-guest'
        failure = subprocess.CalledProcessError(1, ['shasum'])
        with patch.object(prepare_desktop_probe.subprocess, 'run', side_effect=failure):
            with self.assertRaises(subprocess.CalledProcessError):
                prepare_desktop_probe.verify_venus_component(component)

    def test_zero_exit_with_unrecovered_metadata_rejects_preparation(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "disk.ext4"
            log = Path(directory) / "fsck.log"
            for diagnostic in [
                "Warning: skipping journal recovery because doing a read-only filesystem check.",
                "Free blocks count wrong (6430127, counted=6430022).\nFix? no",
                "Feature orphan_present is set but orphan file is clean.\nClear? no",
            ]:
                result = subprocess.CompletedProcess(["e2fsck"], 0, diagnostic, "")
                result.verdict = {"clean": False, "raw_exit_status": 0}
                with self.subTest(diagnostic=diagnostic), patch.object(
                    ext4_image, "read_only_check", return_value=result
                ):
                    with self.assertRaises(ext4_image.Ext4ImageError):
                        prepare_desktop_probe.require_probe_clean(disk, log)

    def test_clean_check_still_requires_shared_verification(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "disk.ext4"
            log = Path(directory) / "fsck.log"
            log.write_text("Pass 5: Checking group summary information\nclean summary\n")
            with patch.object(prepare_desktop_probe, "require_verified_clean") as check:
                prepare_desktop_probe.require_probe_clean(disk, log)
                check.assert_called_once_with(disk, log)
