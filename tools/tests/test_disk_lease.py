"""Disposable tests for Python disk ownership and quarantine policy."""

from pathlib import Path
import sys
import tempfile
import unittest


TOOLS = Path(__file__).resolve().parents[1]
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from disk_lease import (  # noqa: E402
    LEASE_FD_ENV,
    DiskLease,
    DiskLeaseError,
    absolute_disk_path,
    dirty_marker_path,
    inherited_lease_fds,
)


class DiskLeaseTests(unittest.TestCase):
    def test_absolute_path_semantics_match_the_rust_contract(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            missing = root / "state" / "runtime.ext4"
            self.assertEqual(absolute_disk_path(missing), missing)

    def test_symlinked_parent_resolves_to_the_real_disk_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            real = root / "real"
            alias = root / "alias"
            real.mkdir()
            alias.symlink_to(real, target_is_directory=True)
            self.assertEqual(
                absolute_disk_path(alias / "runtime.ext4"),
                real.resolve() / "runtime.ext4",
            )

    def test_case_alias_under_existing_parent_uses_stored_path_spelling(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            stored = root / "stored-case"
            stored.mkdir()
            alias = root / "STORED-CASE"
            if not alias.exists():
                self.skipTest("filesystem is case-sensitive")
            self.assertTrue(alias.samefile(stored))
            self.assertEqual(
                absolute_disk_path(alias / "child" / "runtime.ext4"),
                stored.resolve() / "child" / "runtime.ext4",
            )

    def test_existing_hard_link_alias_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            disk = root / "runtime.ext4"
            alias = root / "runtime-hardlink.ext4"
            disk.write_bytes(b"disk")
            alias.hardlink_to(disk)
            with self.assertRaisesRegex(DiskLeaseError, "hard-link aliases"):
                absolute_disk_path(disk)

    def test_second_writer_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "runtime.ext4"
            with DiskLease(disk):
                with self.assertRaisesRegex(DiskLeaseError, "already owned"):
                    DiskLease(disk)
            with DiskLease(disk):
                pass

    def test_quarantine_survives_lease_release_until_explicitly_cleaned(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "runtime.ext4"
            with DiskLease(disk) as lease:
                lease.mark_unclean("test\nforced exit")
                marker = dirty_marker_path(disk)
                text = marker.read_text()
                self.assertIn("limen-session-state=unclean", text)
                self.assertIn("reason=test forced exit", text)

            with DiskLease(disk) as lease:
                with self.assertRaisesRegex(DiskLeaseError, "quarantined"):
                    lease.ensure_reusable()
                lease.mark_clean()
                lease.ensure_reusable()

    def test_child_inheritance_helpers_have_one_environment_contract(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "runtime.ext4"
            with DiskLease(disk) as lease:
                env = lease.child_environment({"BASE": "1"})
                self.assertEqual(env[LEASE_FD_ENV], str(lease.fd))
                self.assertEqual(inherited_lease_fds(env), lease.child_fds())

        self.assertEqual(inherited_lease_fds({}), ())
        for value in ("nope", "-1"):
            with self.subTest(value=value):
                with self.assertRaises(DiskLeaseError):
                    inherited_lease_fds({LEASE_FD_ENV: value})

    def test_lease_cannot_authorize_a_different_disk(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with DiskLease(root / "one.ext4") as lease:
                with self.assertRaisesRegex(DiskLeaseError, "cannot authorize mutation"):
                    lease.assert_owns(root / "two.ext4")


if __name__ == "__main__":
    unittest.main()
