"""Harmless subprocess tests for shared launcher supervision mechanics."""

import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import unittest


TOOLS = Path(__file__).resolve().parents[1]
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from disk_lease import LEASE_FD_ENV, DiskLease  # noqa: E402
from process_control import (  # noqa: E402
    normalize_exit_status,
    request_shutdown_then_kill,
    spawn_with_disk_lease,
    spawn_with_inherited_lease,
)


class ProcessControlTests(unittest.TestCase):
    def test_spawn_with_disk_lease_forwards_an_open_descriptor(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "runtime.ext4"
            with DiskLease(disk) as lease:
                code = (
                    "import os; "
                    f"fd=int(os.environ[{LEASE_FD_ENV!r}]); "
                    "os.fstat(fd); print(fd)"
                )
                process = spawn_with_disk_lease(
                    [sys.executable, "-c", code],
                    lease,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                stdout, stderr = process.communicate(timeout=5)
                self.assertEqual(process.returncode, 0, stderr)
                self.assertEqual(int(stdout.strip()), lease.fd)

    def test_spawn_with_inherited_lease_forwards_the_same_descriptor(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "runtime.ext4"
            with DiskLease(disk) as lease:
                env = lease.child_environment()
                process = spawn_with_inherited_lease(
                    [
                        sys.executable,
                        "-c",
                        (
                            "import os; "
                            f"fd=int(os.environ[{LEASE_FD_ENV!r}]); "
                            "os.fstat(fd); print(fd)"
                        ),
                    ],
                    env=env,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                stdout, stderr = process.communicate(timeout=5)
                self.assertEqual(process.returncode, 0, stderr)
                self.assertEqual(int(stdout.strip()), lease.fd)

    @unittest.skipUnless(os.name == "posix", "signals require POSIX")
    def test_shutdown_request_allows_a_cooperative_child_to_exit(self):
        code = (
            "import signal,time; "
            "signal.signal(signal.SIGTERM, lambda *_: exit(0)); "
            "print('ready', flush=True); "
            "time.sleep(30)"
        )
        process = subprocess.Popen(
            [sys.executable, "-c", code],
            stdout=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        assert process.stdout is not None
        self.assertEqual(process.stdout.readline().strip(), "ready")
        process.stdout.close()
        escalated = request_shutdown_then_kill(process, grace_seconds=1)
        self.assertFalse(escalated)
        self.assertEqual(process.returncode, 0)

    @unittest.skipUnless(os.name == "posix", "signals require POSIX")
    def test_shutdown_request_escalates_only_after_grace_expires(self):
        code = (
            "import signal,time; "
            "signal.signal(signal.SIGTERM, signal.SIG_IGN); "
            "print('ready', flush=True); "
            "time.sleep(30)"
        )
        process = subprocess.Popen(
            [sys.executable, "-c", code],
            stdout=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        assert process.stdout is not None
        self.assertEqual(process.stdout.readline().strip(), "ready")
        process.stdout.close()
        escalated = request_shutdown_then_kill(process, grace_seconds=0.1)
        self.assertTrue(escalated)
        self.assertEqual(normalize_exit_status(process.returncode), 137)

    def test_negative_signal_status_normalization_matches_shell_convention(self):
        self.assertEqual(normalize_exit_status(-signal.SIGKILL), 137)
        self.assertEqual(normalize_exit_status(23), 23)


if __name__ == "__main__":
    unittest.main()
