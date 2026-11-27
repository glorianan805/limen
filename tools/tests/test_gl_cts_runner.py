"""Timeouts and incomplete logs must not qualify a CTS shard."""
import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "guest_cts_runner", Path(__file__).resolve().parents[2] /
    "guest/zink-qualification/gl-cts-moltenvk.py")
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)


class CTSRunnerTest(unittest.TestCase):
    def run_case(self, text, timeout=False):
        with tempfile.TemporaryDirectory() as directory:
            def run(command, **kwargs):
                if command == ["sync"]:
                    return subprocess.CompletedProcess(command, 0)
                Path(directory, "0.qpa").write_text(text)
                if timeout:
                    raise subprocess.TimeoutExpired(command, 1)
                return subprocess.CompletedProcess(command, 0)
            with patch.object(sys, "argv", ["runner", "--output", directory, "--case", "fixture"]), \
                    patch.object(runner.subprocess, "run", side_effect=run):
                return runner.main()

    def test_complete_pass(self):
        self.assertEqual(self.run_case('#beginTestCaseResult x\n<Result StatusCode="Pass"/>\n#endTestCaseResult\n#endSession'), 0)

    def test_missing_end_session(self):
        self.assertEqual(self.run_case('#beginTestCaseResult x\n<Result StatusCode="Pass"/>\n#endTestCaseResult'), 1)

    def test_timeout_after_pass_is_failure(self):
        self.assertEqual(self.run_case('#beginTestCaseResult x\n<Result StatusCode="Pass"/>\n#endTestCaseResult\n#endSession', timeout=True), 1)

    def test_empty_is_failure(self):
        self.assertEqual(self.run_case('#endSession'), 1)


if __name__ == "__main__":
    unittest.main()
