"""Real ext4 regressions shared with native recovery; no VM or mount needed."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

TOOLS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(TOOLS))
from disk_lease import DiskLease
from ext4_image import (VERDICT_CONTRACT, disk_verdict, diagnostic_reasons,
                        read_only_check, verified_clean, write_check_log)

RUNTIME = TOOLS.parent / "build/runtime/ext4-tools"
CASES = json.loads((TOOLS / "tests/fixtures/ext4_cases.json").read_text())
COMPLETE = "\n".join(VERDICT_CONTRACT["passes"]) + "\nfixture: 12/8192 files (0.0% non-contiguous), 6970/32768 blocks\n"


class DiskVerdictContractTests(unittest.TestCase):
    def test_complete_check_and_every_state_field_are_required(self):
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "fixture.ext4"
            block = bytearray(2048)
            block[1080:1082] = (0xef53).to_bytes(2, "little")
            block[1082:1084] = (1).to_bytes(2, "little")
            image.write_bytes(block)
            self.assertTrue(disk_verdict(image, 0, COMPLETE)["clean"])
            for offset, width, value in [(58, 2, 0), (58, 2, 3), (58, 2, 5),
                                         (58, 2, 33), (58, 2, 9), (96, 4, 4),
                                         (100, 4, 65536), (232, 4, 99), (56, 2, 0)]:
                changed = block.copy()
                changed[1024 + offset:1024 + offset + width] = value.to_bytes(width, "little")
                image.write_bytes(changed)
                self.assertFalse(disk_verdict(image, 0, COMPLETE)["clean"], (offset, value))

    def test_diagnostics_and_incomplete_passes_fail_at_status_zero(self):
        self.assertFalse(diagnostic_reasons(COMPLETE))
        for diagnostic in ["Salvage? no", "Fix? no", "Clear? no", "Optimize? no",
                           "Warning: skipping journal recovery", "won't do journal recovery while read-only",
                           "Free blocks count wrong", "Inode bitmap differences", "checksum mismatch",
                           "Filesystem still has errors", "UNEXPECTED INCONSISTENCY"]:
            self.assertTrue(diagnostic_reasons(COMPLETE + diagnostic), diagnostic)
        for heading in VERDICT_CONTRACT["passes"]:
            self.assertTrue(diagnostic_reasons(COMPLETE.replace(heading, "")))


@unittest.skipUnless((RUNTIME / "dev-bin/mke2fs").is_file(), "requires staged ext4 tools")
class RealDiskVerdictTests(unittest.TestCase):
    def test_real_cases_preserve_bytes_and_raw_status(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for case in CASES:
                with self.subTest(case=case["name"]):
                    image = root / (case["name"] + ".ext4")
                    with image.open("wb") as stream:
                        stream.truncate(32 * 1024 * 1024)
                    subprocess.run([str(RUNTIME / "dev-bin/mke2fs"), "-q", "-F", "-t", "ext4",
                                    "-O", "^metadata_csum", str(image)], capture_output=True, check=True)
                    for command in case["commands"]:
                        result = subprocess.run([str(RUNTIME / "dev-bin/debugfs"), "-w", "-R", command, str(image)],
                                                capture_output=True, text=True, check=True)
                        self.assertNotIn("not found", result.stderr)
                    before = image.read_bytes()
                    with DiskLease(image):
                        result = read_only_check(image, e2fsck=RUNTIME / "bin/e2fsck")
                        write_check_log(result, image.with_suffix(".log"))
                    self.assertEqual(result.returncode, case["status"], result.stdout + result.stderr)
                    self.assertEqual(verified_clean(result), case["clean"], result.verdict)
                    self.assertEqual(image.read_bytes(), before)
                    self.assertEqual(result.verdict["raw_exit_status"], result.returncode)


if __name__ == "__main__":
    unittest.main()
