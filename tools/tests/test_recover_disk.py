"""Recovery workflow tests using only disposable disk files and mocks."""

from contextlib import redirect_stderr
import io
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


TOOLS = Path(__file__).resolve().parents[1]
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

import recover_disk  # noqa: E402
from disk_lease import DiskLease, DiskLeaseError, dirty_marker_path  # noqa: E402
from ext4_tools import DEFAULT_RUNTIME_ROOT  # noqa: E402


def fsck_result(status: int, text: str = "") -> subprocess.CompletedProcess[str]:
    result = subprocess.CompletedProcess(["e2fsck"], status, text, "")
    result.verdict = {"clean": status == 0, "raw_exit_status": status}
    return result


def fake_preserve(image: Path, recovery_dir: Path, label: str, *, lease: DiskLease) -> Path:
    lease.assert_owns(image)
    recovery_dir.mkdir(parents=True, exist_ok=True)
    backup = recovery_dir / f"{label}-copy.ext4"
    shutil.copyfile(image, backup)
    return backup


class RecoveryWorkflowTests(unittest.TestCase):
    def quarantined_disk(self, root: Path) -> Path:
        disk = root / "runtime.ext4"
        disk.write_bytes(b"disposable-disk")
        with DiskLease(disk) as lease:
            lease.mark_unclean("test uncertain exit")
        return disk

    def only_record(self, recovery: Path) -> dict[str, object]:
        records = [path for path in recovery.glob("*.json") if not path.name.endswith(".verdict.json")]
        self.assertEqual(len(records), 1, records)
        return json.loads(records[0].read_text())

    def test_inspect_never_mutates_disk_marker_or_creates_recovery_artifacts(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = self.quarantined_disk(root)
            before_disk = disk.read_bytes()
            marker = dirty_marker_path(disk)
            before_marker = marker.read_bytes()
            with mock.patch.object(
                recover_disk, "read_only_check", return_value=fsck_result(0, "clean")
            ):
                result = recover_disk.inspect_disk(disk)
            self.assertTrue(result["quarantined"])
            self.assertEqual(result["fsck_status"], 0)
            self.assertEqual(disk.read_bytes(), before_disk)
            self.assertEqual(marker.read_bytes(), before_marker)
            self.assertFalse((root / "recovery").exists())

    def test_live_second_lease_refuses_recovery(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = root / "runtime.ext4"
            disk.write_bytes(b"disk")
            with DiskLease(disk):
                with self.assertRaisesRegex(DiskLeaseError, "already owned"):
                    recover_disk.repair_disk(disk, root / "recovery")

    def test_clean_but_quarantined_recovery_preserves_without_write_repair(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = self.quarantined_disk(root)
            recovery = root / "recovery"
            with (
                mock.patch.object(
                    recover_disk,
                    "read_only_check",
                    side_effect=[fsck_result(0, "clean-pre"), fsck_result(0, "clean-post")],
                ),
                mock.patch.object(
                    recover_disk, "preserve_recovery_copy", side_effect=fake_preserve
                ),
                mock.patch.object(recover_disk, "repair_preserved_image") as repair,
            ):
                result = recover_disk.repair_disk(disk, recovery)
            repair.assert_not_called()
            self.assertFalse(result["write_repair_ran"])
            self.assertTrue(result["quarantine_cleared"])
            self.assertFalse(dirty_marker_path(disk).exists())
            self.assertTrue(Path(result["recovery_copy_path"]).is_file())

    def test_quarantined_repair_needed_runs_repair_then_clears(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = self.quarantined_disk(root)
            recovery = root / "recovery"
            with (
                mock.patch.object(
                    recover_disk,
                    "read_only_check",
                    side_effect=[fsck_result(4, "bad"), fsck_result(0, "clean")],
                ),
                mock.patch.object(
                    recover_disk, "preserve_recovery_copy", side_effect=fake_preserve
                ),
                mock.patch.object(
                    recover_disk,
                    "repair_preserved_image",
                    return_value=fsck_result(1, "corrected"),
                ),
            ):
                result = recover_disk.repair_disk(disk, recovery)
            self.assertTrue(result["write_repair_ran"])
            self.assertEqual(result["write_repair_status"], 1)
            self.assertEqual(result["post_repair_fsck_status"], 0)
            self.assertTrue(result["quarantine_cleared"])
            self.assertFalse(dirty_marker_path(disk).exists())
            self.assertTrue(Path(result["recovery_copy_path"]).is_file())

    def test_backup_creation_failure_retains_quarantine_and_records_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = self.quarantined_disk(root)
            recovery = root / "recovery"
            with (
                mock.patch.object(
                    recover_disk, "read_only_check", return_value=fsck_result(4, "bad")
                ),
                mock.patch.object(
                    recover_disk,
                    "preserve_recovery_copy",
                    side_effect=OSError("copy failed"),
                ),
            ):
                with self.assertRaisesRegex(OSError, "copy failed"):
                    recover_disk.repair_disk(disk, recovery)
            self.assertTrue(dirty_marker_path(disk).is_file())
            record = self.only_record(recovery)
            self.assertEqual(record["outcome"], "failed")
            self.assertFalse(record["quarantine_cleared"])
            self.assertIsNone(record["recovery_copy_path"])

    def test_write_fsck_failure_retains_quarantine_and_backup(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = self.quarantined_disk(root)
            recovery = root / "recovery"
            with (
                mock.patch.object(
                    recover_disk, "read_only_check", return_value=fsck_result(4, "bad")
                ),
                mock.patch.object(
                    recover_disk, "preserve_recovery_copy", side_effect=fake_preserve
                ),
                mock.patch.object(
                    recover_disk,
                    "repair_preserved_image",
                    return_value=fsck_result(8, "repair failed"),
                ),
            ):
                with self.assertRaisesRegex(recover_disk.RecoveryError, "status 8"):
                    recover_disk.repair_disk(disk, recovery)
            self.assertTrue(dirty_marker_path(disk).is_file())
            record = self.only_record(recovery)
            self.assertEqual(record["write_repair_status"], 8)
            self.assertFalse(record["quarantine_cleared"])
            self.assertTrue(Path(record["recovery_copy_path"]).is_file())

    def test_post_repair_verification_failure_retains_quarantine(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = self.quarantined_disk(root)
            recovery = root / "recovery"
            with (
                mock.patch.object(
                    recover_disk,
                    "read_only_check",
                    side_effect=[fsck_result(4, "bad"), fsck_result(4, "still bad")],
                ),
                mock.patch.object(
                    recover_disk, "preserve_recovery_copy", side_effect=fake_preserve
                ),
                mock.patch.object(
                    recover_disk,
                    "repair_preserved_image",
                    return_value=fsck_result(1, "corrected"),
                ),
            ):
                with self.assertRaisesRegex(recover_disk.RecoveryError, "post-recovery"):
                    recover_disk.repair_disk(disk, recovery)
            self.assertTrue(dirty_marker_path(disk).is_file())
            record = self.only_record(recovery)
            self.assertEqual(record["post_repair_fsck_status"], 4)
            self.assertFalse(record["quarantine_cleared"])

    def test_success_record_contains_required_audit_fields_and_backup_remains(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = self.quarantined_disk(root)
            recovery = root / "recovery"
            with (
                mock.patch.object(
                    recover_disk,
                    "read_only_check",
                    side_effect=[fsck_result(4, "bad"), fsck_result(0, "clean")],
                ),
                mock.patch.object(
                    recover_disk, "preserve_recovery_copy", side_effect=fake_preserve
                ),
                mock.patch.object(
                    recover_disk,
                    "repair_preserved_image",
                    return_value=fsck_result(1, "corrected"),
                ),
            ):
                result = recover_disk.repair_disk(disk, recovery)
            record_path = Path(result["record_path"])
            record = json.loads(record_path.read_text())
            self.assertEqual(record["canonical_source_path"], str(disk.resolve()))
            self.assertTrue(record["quarantine_marker_initially_present"])
            self.assertEqual(record["pre_repair_fsck_status"], 4)
            self.assertTrue(record["write_repair_ran"])
            self.assertEqual(record["write_repair_status"], 1)
            self.assertEqual(record["post_repair_fsck_status"], 0)
            self.assertTrue(record["quarantine_cleared"])
            self.assertEqual(record["outcome"], "recovered")
            self.assertTrue(Path(record["recovery_copy_path"]).is_file())
            self.assertTrue(record["timestamp"].endswith("Z"))

    def test_preserve_never_clears_quarantine(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = self.quarantined_disk(root)
            recovery = root / "recovery"
            with (
                mock.patch.object(
                    recover_disk, "read_only_check", return_value=fsck_result(0, "clean")
                ),
                mock.patch.object(
                    recover_disk, "preserve_recovery_copy", side_effect=fake_preserve
                ),
            ):
                result = recover_disk.preserve_disk(disk, recovery)
            self.assertTrue(dirty_marker_path(disk).is_file())
            self.assertFalse(result["quarantine_cleared"])
            self.assertTrue(Path(result["recovery_copy_path"]).is_file())

    def test_symlink_alias_recovers_the_canonical_disk(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = self.quarantined_disk(root)
            alias = root / "alias.ext4"
            alias.symlink_to(disk)
            recovery = root / "recovery"
            with (
                mock.patch.object(
                    recover_disk,
                    "read_only_check",
                    side_effect=[fsck_result(0, "clean"), fsck_result(0, "clean")],
                ),
                mock.patch.object(
                    recover_disk, "preserve_recovery_copy", side_effect=fake_preserve
                ),
            ):
                result = recover_disk.repair_disk(alias, recovery)
            self.assertEqual(result["canonical_source_path"], str(disk.resolve()))
            self.assertFalse(dirty_marker_path(disk).exists())

    def test_hard_link_alias_is_rejected_before_recovery(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = root / "runtime.ext4"
            alias = root / "alias.ext4"
            disk.write_bytes(b"disk")
            alias.hardlink_to(disk)
            with self.assertRaisesRegex(DiskLeaseError, "hard-link aliases"):
                recover_disk.inspect_disk(alias)

    def test_disk_identity_change_after_lease_acquisition_fails_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = self.quarantined_disk(root)
            marker = dirty_marker_path(disk)
            replacement = root / "replacement.ext4"
            replacement.write_bytes(b"replacement")
            recovery = root / "recovery"

            def replace_identity(_image: Path):
                disk.unlink()
                disk.symlink_to(replacement)
                return fsck_result(4, "bad")

            with (
                mock.patch.object(recover_disk, "read_only_check", side_effect=replace_identity),
                mock.patch.object(
                    recover_disk, "preserve_recovery_copy", side_effect=fake_preserve
                ),
            ):
                with self.assertRaisesRegex(DiskLeaseError, "cannot authorize mutation"):
                    recover_disk.repair_disk(disk, recovery)
            self.assertTrue(marker.is_file())
            record = self.only_record(recovery)
            self.assertEqual(record["outcome"], "failed")
            self.assertFalse(record["quarantine_cleared"])

    def test_no_raw_clear_marker_subcommand_exists(self):
        parser = recover_disk.build_parser()
        help_text = parser.format_help()
        self.assertIn("{inspect,preserve,repair}", help_text)
        with redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit):
                parser.parse_args(["clear", "/tmp/runtime.ext4"])


BUNDLED_MKE2FS = DEFAULT_RUNTIME_ROOT / "dev-bin/mke2fs"
BUNDLED_E2FSCK = DEFAULT_RUNTIME_ROOT / "bin/e2fsck"


@unittest.skipUnless(
    sys.platform == "darwin" and BUNDLED_MKE2FS.is_file() and BUNDLED_E2FSCK.is_file(),
    "optional disposable ext4 integration requires built Limen ext4-tools runtime",
)
class RecoveryExt4IntegrationTests(unittest.TestCase):
    def test_real_clean_quarantined_ext4_is_preserved_verified_and_cleared(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = root / "runtime.ext4"
            with disk.open("wb") as stream:
                stream.truncate(32 * 1024 * 1024)
            subprocess.run(
                [str(BUNDLED_MKE2FS), "-q", "-F", "-t", "ext4", str(disk)],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=30,
            )
            with DiskLease(disk) as lease:
                lease.mark_unclean("integration test quarantine")

            result = recover_disk.repair_disk(disk, root / "recovery")
            self.assertFalse(result["write_repair_ran"])
            self.assertTrue(result["quarantine_cleared"])
            self.assertTrue(Path(result["recovery_copy_path"]).is_file())
            self.assertFalse(dirty_marker_path(disk).exists())


if __name__ == "__main__":
    unittest.main()
