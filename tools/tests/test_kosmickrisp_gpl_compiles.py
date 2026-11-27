import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "gpl_counts", Path(__file__).resolve().parents[1] / "check_kosmickrisp_gpl_compiles.py")
gpl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gpl)


def trace(*, direct=False, binary=True, fallback=False):
    lines = []
    for lto in (0, 1):
        for _ in range(3):
            phases = [("library", i) for i in range(4)]
            if not direct:
                phases += [("combined-library", 4)]
            phases += [("executable-link", 5)]
            for phase, part in phases:
                lines += [f"GPL_COMPILE_PHASE begin phase={phase} part={part} lto={lto}"]
                if phase == "library" and part in (1, 2):
                    lines += ["LIMEN_METAL_CACHE:source-library-request=1:success=1"]
                    if binary:
                        lines += ["LIMEN_GPL:body-source-request=1:stage=0",
                                  "LIMEN_GPL:body-binary-request=1:success=1:ok"]
                if phase == "executable-link":
                    if direct:
                        lines += ["LIMEN_GPL:wrapper-source-request=1",
                                  "LIMEN_METAL_CACHE:source-library-request=1:success=1"]
                    if binary:
                        lines += ["LIMEN_GPL:executable=1:body-source-requests=0"]
                    if fallback:
                        lines += ["LIMEN_GPL:fallback=1:reason=unsupported-link"]
                lines += [f"GPL_COMPILE_PHASE end phase={phase} part={part} lto={lto} result=0"]
        lines += [f"GPL_GUEST_OK:lto={lto} library-inputs-destroyed-before-draw pixels=48"]
    return "\n".join(lines)


class GplCompileGateTests(unittest.TestCase):
    def test_retained_nir_or_zero_source_alone_does_not_prove_binary_integration(self):
        result = gpl.summarize(trace(binary=False))
        self.assertTrue(result["no_link_source_requests"])
        self.assertFalse(result["integrated_binary_bodies"])

    def test_logged_fallback_cannot_pass_binary_gate(self):
        result = gpl.summarize(trace(fallback=True))
        self.assertTrue(result["no_link_source_requests"])
        self.assertFalse(result["integrated_binary_bodies"])

    def test_direct_wrappers_are_distinguished_from_body_compilation(self):
        result = gpl.summarize(trace(direct=True), direct=True)
        self.assertTrue(result["integrated_binary_bodies"])
        self.assertTrue(result["wrappers_only"])
        self.assertFalse(result["no_link_source_requests"])
        text = trace(direct=True).replace("LIMEN_GPL:wrapper-source-request=1", "unlabelled-source")
        self.assertFalse(gpl.summarize(text, direct=True)["wrappers_only"])

    def test_incomplete_pixel_or_phase_evidence_is_rejected(self):
        with self.assertRaises(ValueError):
            gpl.summarize(trace().replace("GPL_GUEST_OK:lto=1", "missing"))
        with self.assertRaises(ValueError):
            gpl.summarize(trace().replace("end phase=library part=0 lto=0", "end phase=library part=9 lto=0", 1))


if __name__ == "__main__":
    unittest.main()
