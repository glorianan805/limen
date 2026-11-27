#!/usr/bin/env python3
"""Regression checks for false-green benchmark handling; no GPU required."""
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch, Mock

spec = importlib.util.spec_from_file_location("gfxsuite_run", Path(__file__).with_name("run.py"))
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)

class RunnerFailures(unittest.TestCase):
    def invoke(self, *, rc=0, stderr=None, extra_stderr="", result=None):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            driver = root / "libvulkan_kosmickrisp.dylib"
            data = {"suite_version": 2, "case": "draws_static", "frames": 8,
                    "validation": False, "driver": "KosmicKrisp", "checksums": {"color": "abc"},
                    "frame_ms": 1.0, "cpu_ms": 1.0}
            if result is not None:
                data.update(result)
            log = f"dyld[42]: <04343BF9-E35E-31A5-A12A-DC4B1AC2E52A> {driver}\n" if stderr is None else stderr
            log += extra_stderr
            completed = Mock(pid=42, returncode=rc)
            completed.communicate.return_value = (json.dumps(data), log)
            with patch.object(runner.subprocess, "Popen", return_value=completed):
                actual = runner.execute(root / "fake", root / "spv", "draws_static", 8, {},
                                        root / "raw" / "case", driver, "KosmicKrisp", [root])
            saved = json.loads((root / "raw" / "case.json").read_text())
            self.assertEqual(actual, saved)
            return actual

    def test_valid_driver_and_output(self):
        self.assertTrue(self.invoke()["ok"])

    def test_nonzero_exit_kept_as_failure(self):
        result = self.invoke(rc=9)
        self.assertFalse(result["ok"])
        self.assertIn("exit 9", result["error"])

    def test_driver_configuration_is_not_loaded_driver_proof(self):
        self.assertFalse(self.invoke(stderr="VK_DRIVER_FILES=/correct.json\n")["ok"])

    def test_verify_mismatch_is_failure(self):
        result = self.invoke(extra_stderr="LIMEN_KK_MSC_PARTIAL_BIND mismatch\n")
        self.assertFalse(result["ok"])
        self.assertEqual(result["error"], "driver verification mismatch")

    def test_missing_driver_name_is_failure(self):
        self.assertFalse(self.invoke(result={"driver": ""})["ok"])

    def test_missing_checksum_is_failure(self):
        self.assertFalse(self.invoke(result={"checksums": {}})["ok"])

    def test_interleaved_worker_line_cannot_override_parent_proof(self):
        result = self.invoke(extra_stderr="dyld[43]: <04343BF9-E35E-31A5-A12A-DC4B1AC<broken> /bad/libvulkan.dylib\n")
        self.assertTrue(result["ok"])

    def test_complete_wrong_dependency_is_failure(self):
        result = self.invoke(extra_stderr="dyld[42]: <04343BF9-E35E-31A5-A12A-DC4B1AC2E52A> /wrong/libvulkan.dylib\n")
        self.assertFalse(result["ok"])
        self.assertIn("unexpected graphics dependencies", result["error"])

    def test_old_binary_is_failure(self):
        self.assertFalse(self.invoke(result={"suite_version": 1})["ok"])

if __name__ == "__main__":
    unittest.main()
