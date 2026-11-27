"""Execute Rust and Python lease code against the same stable protocol vectors."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[2]
TOOLS = ROOT / "tools"
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from disk_lease import (  # noqa: E402
    LEASE_FD_ENV,
    DiskLease,
    DiskLeaseError,
    absolute_disk_path,
    dirty_marker_path,
)


@unittest.skipUnless(shutil.which("cargo"), "cargo is required for Rust/Python compatibility")
class RustPythonDiskLeaseCompatibilityTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory(prefix="limen-disk-lease-compat-")
        project = Path(cls.temp.name)
        crate = ROOT / "crates/limen-disk-lease"
        (project / "src").mkdir()
        (project / "Cargo.toml").write_text(
            textwrap.dedent(
                f"""\
                [package]
                name = "limen-disk-lease-compat-probe"
                version = "0.0.0"
                edition = "2024"

                [dependencies]
                limen-disk-lease = {{ path = {str(crate)!r} }}
                """
            )
        )
        (project / "src/main.rs").write_text(
            textwrap.dedent(
                """\
                use limen_disk_lease::{
                    DiskAccess, DiskLeaseOwnership, DiskSession, LEASE_FD_ENV, dirty_marker_path,
                };
                use std::{env, io::{self, Write}, path::PathBuf};

                fn main() {
                    let mut args = env::args_os().skip(1);
                    let mode = args.next().expect("mode");
                    let disk = PathBuf::from(args.next().expect("disk"));
                    if mode == "hold" {
                        let session = DiskSession::acquire(&disk, DiskAccess::ReadOnly).unwrap();
                        println!("env={LEASE_FD_ENV}");
                        println!("disk={}", session.disk_path().display());
                        println!("marker={}", dirty_marker_path(session.disk_path()).display());
                        println!("ready");
                        io::stdout().flush().unwrap();
                        let mut line = String::new();
                        let _ = io::stdin().read_line(&mut line);
                    } else if mode == "validate" || mode == "validate-writable" {
                        let access = if mode == "validate-writable" {
                            DiskAccess::Writable
                        } else {
                            DiskAccess::ReadOnly
                        };
                        let session = DiskSession::open(&disk, access).unwrap();
                        assert_eq!(session.lease_ownership(), DiskLeaseOwnership::Inherited);
                        println!("inherited");
                    } else {
                        panic!("unknown mode");
                    }
                }
                """
            )
        )
        cls.target = project / "target"
        environment = dict(os.environ)
        environment["CARGO_TARGET_DIR"] = str(cls.target)
        build = subprocess.run(
            [
                "cargo",
                "build",
                "--offline",
                "--quiet",
                "--manifest-path",
                str(project / "Cargo.toml"),
            ],
            cwd=ROOT,
            env=environment,
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
        )
        if build.returncode != 0:
            raise RuntimeError(f"could not build disk lease compatibility probe:\n{build.stderr}")
        cls.probe = cls.target / "debug/limen-disk-lease-compat-probe"

    @classmethod
    def tearDownClass(cls):
        cls.temp.cleanup()

    def test_lock_marker_environment_and_absolute_path_vectors_match_rust(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            nested = root / "nested"
            nested.mkdir()
            vectors = (
                root / "runtime.ext4",
                nested / "runtime with space.ext4",
                root / "µ-runtime.ext4",
            )
            for disk in vectors:
                with self.subTest(disk=disk):
                    process = subprocess.Popen(
                        [str(self.probe), "hold", str(disk)],
                        stdin=subprocess.PIPE,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        text=True,
                    )
                    assert process.stdin is not None
                    assert process.stdout is not None
                    assert process.stderr is not None
                    try:
                        rust = {}
                        for _ in range(3):
                            key, value = process.stdout.readline().rstrip("\n").split("=", 1)
                            rust[key] = value
                        self.assertEqual(process.stdout.readline().strip(), "ready")
                        self.assertEqual(rust["env"], LEASE_FD_ENV)
                        self.assertEqual(rust["disk"], str(absolute_disk_path(disk)))
                        self.assertEqual(rust["marker"], str(dirty_marker_path(disk)))
                        with self.assertRaisesRegex(DiskLeaseError, "already owned"):
                            DiskLease(disk)
                    finally:
                        process.stdin.close()
                        process.stdout.close()
                        stderr = process.stderr.read()
                        process.stderr.close()
                        self.assertEqual(process.wait(timeout=5), 0, stderr)

    def test_symlinked_missing_parent_has_one_cross_language_lock_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            real = root / "real"
            alias = root / "alias"
            real.mkdir()
            alias.symlink_to(real, target_is_directory=True)
            alias_disk = alias / "runtime.ext4"
            real_disk = real / "runtime.ext4"
            process = subprocess.Popen(
                [str(self.probe), "hold", str(alias_disk)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            assert process.stdin is not None
            assert process.stdout is not None
            assert process.stderr is not None
            try:
                for _ in range(4):
                    process.stdout.readline()
                with self.assertRaisesRegex(DiskLeaseError, "already owned"):
                    DiskLease(real_disk)
            finally:
                process.stdin.close()
                process.stdout.close()
                stderr = process.stderr.read()
                process.stderr.close()
                self.assertEqual(process.wait(timeout=5), 0, stderr)

    def test_case_alias_under_existing_parent_has_one_cross_language_lock_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            stored = root / "stored-case"
            stored.mkdir()
            alias = root / "STORED-CASE"
            if not alias.exists():
                self.skipTest("filesystem is case-sensitive")
            self.assertTrue(alias.samefile(stored))
            alias_disk = alias / "child" / "runtime.ext4"
            process = subprocess.Popen(
                [str(self.probe), "hold", str(alias_disk)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            assert process.stdin is not None
            assert process.stdout is not None
            assert process.stderr is not None
            try:
                for _ in range(4):
                    process.stdout.readline()
                with self.assertRaisesRegex(DiskLeaseError, "already owned"):
                    DiskLease(alias_disk)
            finally:
                process.stdin.close()
                process.stdout.close()
                stderr = process.stderr.read()
                process.stderr.close()
                self.assertEqual(process.wait(timeout=5), 0, stderr)

    def test_python_lease_descriptor_is_accepted_by_rust_validator(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "runtime.ext4"
            with DiskLease(disk) as lease:
                result = subprocess.run(
                    [str(self.probe), "validate", str(disk)],
                    env=lease.child_environment(),
                    pass_fds=lease.child_fds(),
                    capture_output=True,
                    text=True,
                    timeout=10,
                    check=True,
                )
                self.assertEqual(result.stdout.strip(), "inherited")

    def test_python_active_marker_allows_rust_inherited_writable_session(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "runtime.ext4"
            with DiskLease(disk) as lease:
                lease.mark_unclean("compatibility writable session")
                result = subprocess.run(
                    [str(self.probe), "validate-writable", str(disk)],
                    env=lease.child_environment(),
                    pass_fds=lease.child_fds(),
                    capture_output=True,
                    text=True,
                    timeout=10,
                    check=True,
                )
                self.assertEqual(result.stdout.strip(), "inherited")
                self.assertTrue(dirty_marker_path(disk).is_file())
                lease.mark_clean()

    def test_rust_validator_rejects_a_descriptor_for_a_different_disk(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            first = root / "first.ext4"
            second = root / "second.ext4"
            with DiskLease(second):
                pass
            with DiskLease(first) as lease:
                result = subprocess.run(
                    [str(self.probe), "validate", str(second)],
                    env=lease.child_environment(),
                    pass_fds=lease.child_fds(),
                    capture_output=True,
                    text=True,
                    timeout=10,
                    check=False,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("does not match the lease", result.stderr)


if __name__ == "__main__":
    unittest.main()
