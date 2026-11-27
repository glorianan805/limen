import hashlib
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_output_gates import classify, collect, validate_suite


class OutputClassificationTest(unittest.TestCase):
    native = "LIMEN_KK_SHADER_COMPILER path=msc stages=2\n"
    rejected = "LIMEN_KK_SHADER_COMPILER path=failed stages=2 reason=robust vertex input requires MSL\n"
    fallback = "LIMEN_KK_SHADER_COMPILER path=msl stages=2 reason=robust vertex input requires MSL\n"

    def check(self, statuses, diagnostics, *, mode="msc", fallback=False, expected=None):
        checked = {"complete": True, "cases": [
            {"case": name, "status": status} for name, status in statuses.items()]}
        failures = sum(status == "Fail" for status in statuses.values())
        row = {"exit": int(failures > 0), "success": failures == 0,
               "totals": {"Passed": len(statuses) - failures, "Failed": failures}}
        return classify(checked, row, diagnostics, list(statuses) if expected is None else expected,
                        mode=mode, fallback=fallback)

    def test_strict_mixed_row_preserves_pass_and_rejection(self):
        result = self.check({"native": "Pass", "excluded": "Fail"}, self.native + self.rejected)
        self.assertEqual(result["classification"], "strict_mixed")
        self.assertEqual(result["passed"], ["native"])
        self.assertEqual(result["rejected"], ["excluded"])

    def test_unexplained_image_failure_is_not_an_expected_exclusion(self):
        with self.assertRaisesRegex(ValueError, "rejection counts differ"):
            self.check({"image_mismatch": "Fail"}, self.native)

    def test_unexpected_compiler_failure_stops_qualification(self):
        with self.assertRaisesRegex(ValueError, "unexpected strict rejection"):
            self.check({"case": "Fail"}, self.rejected.replace(
                "robust vertex input requires MSL", "converter error"))

    def test_exact_case_identity_cannot_be_replaced(self):
        with self.assertRaisesRegex(ValueError, "identities differ"):
            self.check({"renamed": "Pass"}, self.native, expected=["original"])

    def test_normal_success_without_fallback_marker_is_unqualified(self):
        with self.assertRaisesRegex(ValueError, "explicit MSL fallback"):
            self.check({"case": "Pass"}, self.native, fallback=True)

    def test_mixed_normal_wildcard_needs_exact_case_reruns(self):
        result = self.check({"a": "Pass", "b": "Pass"},
                            self.native + self.fallback, fallback=True)
        self.assertFalse(result["attributable"])
        self.assertEqual(result["classification"], "normal_mixed_group_unqualified")

    def test_exact_case_can_have_internal_native_work_and_target_fallback(self):
        result = self.check({"a": "Pass"}, self.native + self.fallback, fallback=True)
        self.assertTrue(result["attributable"])
        self.assertEqual(result["classification"], "msc_fallback")

    def test_strict_native_cannot_hide_msl(self):
        with self.assertRaisesRegex(ValueError, "strict run selected native MSL"):
            self.check({"a": "Pass"}, self.native + self.fallback)

    def test_gpl_completion_without_monolithic_marker_is_native(self):
        result = self.check({"a": "Pass"},
            "LIMEN_KK_MSC linked-stages=2 dxil-converts=0 source-compiles=0\n")
        self.assertEqual(result["classification"], "msc_strict")

    def test_rejected_case_requires_normal_output_before_collection(self):
        rows = [
            {"classification": "msl", "passed": ["a"], "rejected": []},
            {"classification": "strict_rejection", "passed": [], "rejected": ["a"]},
        ]
        with self.assertRaisesRegex(ValueError, "case sets differ"):
            collect([{"scope": "standard", "rows": rows}], "standard")
        rows.append({"classification": "msc_fallback", "passed": ["a"], "rejected": []})
        sets = collect([{"scope": "standard", "rows": rows}], "standard")
        self.assertEqual(sets["msl"], {"a"})
        self.assertEqual(sets["msc_fallback"], {"a"})
        self.assertEqual(sets["strict_rejection"], {"a"})


class SnapshotIdentityTest(unittest.TestCase):
    def validate(self, tamper=False):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            pinned, actual = root / "pinned", root / "actual"
            names = ("lib/libvulkan_kosmickrisp.dylib", "lib/libSPIRV-Tools.dylib",
                     "loader/lib/libvulkan.dylib", "build.lock")
            for driver in (pinned, actual):
                for name in names:
                    path = driver / name
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_bytes(("pinned:" + name).encode())
            converter, cts = root / "libmetalirconverter.dylib", root / "deqp-vk"
            converter.write_bytes(b"converter")
            cts.write_bytes(b"CTS")
            sha = lambda path: hashlib.sha256(path.read_bytes()).hexdigest()
            binding = {"driver": str(pinned), "converter": str(converter), "cts": str(cts),
                       "sha256": {str(path): sha(path) for path in
                                  [*(pinned / name for name in names), converter, cts]}}
            output = root / "output"
            output.mkdir()
            inputs = {"strict_msc": True, "cases": ["case"],
                      "environment": {"VK_DRIVER_FILES": str(actual / "icd.d/test.json"),
                                      "LIMEN_KK_MSC_DYLIB": str(converter), "LIMEN_KK_GPL": "1",
                                      "MESA_SHADER_CACHE_DISABLE": "true", "LIMEN_KK_METAL_CACHE_DIR": "0"},
                      "sha256": {str(path): sha(path) for path in
                                 [actual / names[0], converter, cts]}}
            row = {"case": "case", "mode": "msc", "strict_msc": True, "exit": 0,
                   "success": True, "loader": {"verified": True},
                   "totals": {"Passed": 1, "Failed": 0}}
            (output / "inputs.json").write_text(json.dumps(inputs))
            (output / "results.json").write_text(json.dumps([row]))
            (output / "000-msc.qpa").write_text(
                '#beginTestCaseResult case\n<TestCaseResult CasePath="case">'
                '<Result StatusCode="Pass">Pass</Result></TestCaseResult>\n'
                '#endTestCaseResult\n#endSession\n')
            trace = "".join(f"dyld[42]: <TEST> {path}\n" for path in
                            [actual / name for name in names[:3]] + [converter])
            (output / "000-msc.stderr").write_text(trace + OutputClassificationTest.native)
            if tamper:
                (actual / names[1]).write_bytes(b"substituted dependency")
            return validate_suite(output, {"case": ["case"]}, binding, expected_modes=("msc",))

    def test_identical_snapshot_bytes_keep_original_loaded_paths(self):
        rows = self.validate()
        self.assertEqual(rows[0]["classification"], "msc_strict")
        self.assertIn("/actual/", rows[0]["loader"]["loaded"]["driver"][0])

    def test_different_dependency_bytes_cannot_use_snapshot_bridge(self):
        with self.assertRaisesRegex(ValueError, "artifact identity mismatch"):
            self.validate(tamper=True)


if __name__ == "__main__":
    unittest.main()
