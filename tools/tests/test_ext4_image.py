"""Safety-policy tests for ext4 mutation and post-VM quarantine handling."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


TOOLS = Path(__file__).resolve().parents[1]
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

import ext4_image  # noqa: E402
from disk_lease import DiskLease, dirty_marker_path  # noqa: E402


def check_result(status: int, text: str = "") -> subprocess.CompletedProcess[str]:
    result = subprocess.CompletedProcess(["e2fsck"], status, text, "")
    result.verdict = {"clean": status == 0, "raw_exit_status": status}
    return result


class Ext4ImageTests(unittest.TestCase):
    def test_read_only_check_disables_optional_compaction_without_relaxing_verdict(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / 'runtime.ext4'
            disk.write_bytes(b'not a valid filesystem')
            with mock.patch.object(ext4_image.subprocess, 'run', return_value=check_result(0)) as run:
                ext4_image.read_only_check(disk, e2fsck=Path('/owned/e2fsck'))
                self.assertEqual(run.call_args.args[0],
                    ['/owned/e2fsck', '-fn', '-E', 'no_optimize_extents', str(disk)])
            # A declined correction still fails even with process exit zero.
            self.assertIn('diagnostic: ? no', ext4_image.diagnostic_reasons('Fix? no'))

    def test_clean_vm_and_clean_fsck_clear_quarantine(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = root / "runtime.ext4"
            disk.write_bytes(b"disposable")
            with DiskLease(disk) as lease:
                lease.mark_unclean("active")
                with mock.patch.object(
                    ext4_image, "read_only_check", return_value=check_result(0, "clean")
                ):
                    status = ext4_image.finish_vm_session(
                        lease, disk, 0, root / "fsck.log"
                    )
                self.assertEqual(status, 0)
                self.assertFalse(dirty_marker_path(disk).exists())
                self.assertEqual((root / "fsck.log").read_text(), "clean")

    def test_forced_or_failed_vm_exit_remains_quarantined_even_if_fsck_is_clean(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = root / "runtime.ext4"
            disk.write_bytes(b"disposable")
            with DiskLease(disk) as lease:
                lease.mark_unclean("active")
                with mock.patch.object(
                    ext4_image, "read_only_check", return_value=check_result(0, "clean")
                ):
                    status = ext4_image.finish_vm_session(
                        lease, disk, 124, root / "fsck.log"
                    )
                self.assertEqual(status, 124)
                self.assertTrue(dirty_marker_path(disk).is_file())

    def test_unclean_fsck_never_triggers_automatic_post_vm_repair(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = root / "runtime.ext4"
            disk.write_bytes(b"disposable")
            with DiskLease(disk) as lease:
                lease.mark_unclean("active")
                with (
                    mock.patch.object(
                        ext4_image, "read_only_check", return_value=check_result(8, "bad")
                    ),
                    mock.patch.object(ext4_image.subprocess, "run") as run,
                ):
                    status = ext4_image.finish_vm_session(
                        lease, disk, 0, root / "fsck.log"
                    )
                self.assertEqual(status, 8)
                self.assertTrue(dirty_marker_path(disk).is_file())
                run.assert_not_called()

    def test_known_offline_mutation_preserves_copy_before_repair_and_verifies(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = root / "runtime.ext4"
            disk.write_bytes(b"disposable")
            backup = root / "recovery" / "before.ext4"
            backup.parent.mkdir()
            backup.write_bytes(disk.read_bytes())
            with DiskLease(disk) as lease:
                with (
                    mock.patch.object(
                        ext4_image,
                        "read_only_check",
                        side_effect=[check_result(4, "needs repair"), check_result(0, "clean")],
                    ),
                    mock.patch.object(
                        ext4_image, "preserve_recovery_copy", return_value=backup
                    ) as preserve,
                    mock.patch.object(
                        ext4_image,
                        "repair_preserved_image",
                        return_value=check_result(1, "repaired"),
                    ) as repair,
                ):
                    result = ext4_image.repair_after_known_offline_mutation(
                        disk,
                        root / "recovery",
                        "known-mutation",
                        lease=lease,
                    )
                self.assertEqual(result, backup)
                preserve.assert_called_once_with(
                    disk,
                    root / "recovery",
                    "known-mutation",
                    lease=lease,
                )
                repair.assert_called_once_with(
                    disk,
                    backup,
                    lease=lease,
                    e2fsck=None,
                    timeout=30,
                )
                self.assertTrue(
                    (root / "recovery" / "known-mutation-post-repair-fsck.log").is_file()
                )

    def test_clean_offline_mutation_never_runs_write_capable_fsck(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = root / "runtime.ext4"
            disk.write_bytes(b"disposable")
            with DiskLease(disk) as lease:
                with (
                    mock.patch.object(
                        ext4_image, "read_only_check", return_value=check_result(0, "clean")
                    ),
                    mock.patch.object(ext4_image.subprocess, "run") as run,
                ):
                    result = ext4_image.repair_after_known_offline_mutation(
                        disk,
                        root / "recovery",
                        "known-mutation",
                        lease=lease,
                    )
                self.assertIsNone(result)
                run.assert_not_called()

    def test_repair_preserved_image_rejects_wrong_lease(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            first = root / "first.ext4"
            second = root / "second.ext4"
            first.write_bytes(b"one")
            second.write_bytes(b"two")
            backup = root / "backup.ext4"
            backup.write_bytes(b"copy")
            with DiskLease(first) as lease:
                with self.assertRaisesRegex(Exception, "cannot authorize mutation"):
                    ext4_image.repair_preserved_image(second, backup, lease=lease)

    def test_repair_preserved_image_requires_existing_backup(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = root / "runtime.ext4"
            disk.write_bytes(b"disk")
            with DiskLease(disk) as lease:
                with self.assertRaisesRegex(ext4_image.Ext4ImageError, "without preserved copy"):
                    ext4_image.repair_preserved_image(
                        disk,
                        root / "missing-backup.ext4",
                        lease=lease,
                    )

    def test_repair_status_one_and_two_are_verified_not_rejected(self):
        self.assertTrue(ext4_image.repair_status_allows_verification(0))
        self.assertTrue(ext4_image.repair_status_allows_verification(1))
        self.assertTrue(ext4_image.repair_status_allows_verification(2))
        self.assertFalse(ext4_image.repair_status_allows_verification(4))
        self.assertFalse(ext4_image.repair_status_allows_verification(8))

    def test_fresh_state_deletion_requires_the_matching_disk_lease(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            state = root / "state"
            state.mkdir()
            disk = state / "runtime.ext4"
            disk.write_bytes(b"disposable")
            with DiskLease(disk) as lease:
                ext4_image.discard_fresh_state(lease, state)
                self.assertFalse(state.exists())

            other_state = root / "other"
            other_state.mkdir()
            other_disk = other_state / "runtime.ext4"
            with DiskLease(other_disk) as lease:
                with self.assertRaises(ext4_image.Ext4ImageError):
                    ext4_image.discard_fresh_state(lease, state)


if __name__ == "__main__":
    unittest.main()
