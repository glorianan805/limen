"""Exercise exit propagation and owned-process cleanup without starting a VM."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

RUNNER = Path(__file__).resolve().parents[1] / "run_bounded.py"


class BoundedRunTests(unittest.TestCase):
    def run_python(self, code, timeout="3"):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "run.log"
            result = subprocess.run(
                [
                    sys.executable,
                    str(RUNNER),
                    "--timeout",
                    timeout,
                    "--log",
                    str(log),
                    "--",
                    sys.executable,
                    "-c",
                    code,
                ],
                capture_output=True,
                text=True,
                timeout=10,
                check=False,
            )
            output = log.read_text() if log.exists() else ""
            return result, output

    def test_success_output(self):
        result, output = self.run_python("print('bounded-ok')")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, "bounded-ok\n")

    def test_nonzero_is_not_hidden(self):
        result, output = self.run_python("import sys; print('failed'); sys.exit(23)")
        self.assertEqual(result.returncode, 23)
        self.assertEqual(output, "failed\n")

    def test_separate_stderr_log(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            log = directory / "stdout.log"
            stderr_log = directory / "stderr.log"
            result = subprocess.run(
                [
                    sys.executable,
                    str(RUNNER),
                    "--timeout",
                    "3",
                    "--log",
                    str(log),
                    "--stderr-log",
                    str(stderr_log),
                    "--",
                    sys.executable,
                    "-c",
                    "import sys; print('guest'); print('host', file=sys.stderr)",
                ],
                capture_output=True,
                text=True,
                timeout=10,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(log.read_text(), "guest\n")
            self.assertEqual(stderr_log.read_text(), "host\n")

    def test_timeout(self):
        result, _ = self.run_python("import time; time.sleep(20)", "0.15")
        self.assertEqual(result.returncode, 124, result.stderr)

    def test_invalid_timeout(self):
        for timeout in ("0", "-1", "nan", "inf"):
            with self.subTest(timeout=timeout):
                result, _ = self.run_python(
                    "raise RuntimeError('must not execute')", timeout
                )
                self.assertEqual(result.returncode, 2)

    @unittest.skipUnless(os.name == "posix", "process groups are POSIX")
    def test_child_cannot_write_after_parent_exits(self):
        with tempfile.TemporaryDirectory() as directory:
            delayed = Path(directory) / "must-not-exist"
            code = (
                "import subprocess,sys; "
                f"subprocess.Popen([sys.executable,'-c',"
                f"{('import time,pathlib; time.sleep(1); pathlib.Path(' + repr(str(delayed)) + ').write_text("orphan")')!r}])"
            )
            result, _ = self.run_python(code)
            self.assertEqual(result.returncode, 0, result.stderr)
            import time

            time.sleep(1.2)
            self.assertFalse(delayed.exists(), "runner left a child executing")


if __name__ == "__main__":
    unittest.main()
