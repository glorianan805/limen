from __future__ import annotations

from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[2]
PATCH = ROOT / "patches/kosmickrisp/0003-triangle-line-rasterization.patch"
BUILDER = ROOT / "scripts/build-kosmickrisp-host"
RUNNER = ROOT / "scripts/check-kosmickrisp-polygon-modes"
TEST = ROOT / "tools/tests/kosmickrisp_polygon_modes.c"


class KosmicKrispPolygonModeContractTests(unittest.TestCase):
    def test_line_patch_is_metal_raster_state_not_feature_spoofing(self) -> None:
        text = PATCH.read_text(encoding="utf-8")
        self.assertIn("MTL_TRIANGLE_FILL_MODE_LINES", text)
        self.assertIn("setTriangleFillMode", text)
        self.assertIn("RS_POLYGON_MODE", text)
        self.assertIn("VK_POLYGON_MODE_LINE", text)
        self.assertIn("VK_POLYGON_MODE_POINT", text)
        self.assertIn("VK_POLYGON_MODE_POINT is not supported", text)
        self.assertNotIn("kk_physical_device.c", text)
        self.assertNotIn("fillModeNonSolid = true", text)

    def test_builder_pins_and_records_line_patch(self) -> None:
        text = BUILDER.read_text(encoding="utf-8")
        self.assertIn("0003-triangle-line-rasterization.patch", text)
        self.assertIn(
            "2b1e8af2f6a4ddd646915567e6a5bd49ab3c9df62805fda2a29b709617c21546",
            text,
        )
        self.assertIn("kosmickrisp_triangle_line_patch_sha256", text)

    def test_regression_requires_exact_fill_and_non_solid_semantics(self) -> None:
        text = TEST.read_text(encoding="utf-8")
        self.assertIn("EXPECTED_FILL_HASH = UINT64_C(0x9490578bc0ad797d)", text)
        self.assertIn("VK_POLYGON_MODE_FILL", text)
        self.assertIn("VK_POLYGON_MODE_LINE", text)
        self.assertIn("VK_POLYGON_MODE_POINT", text)
        self.assertIn("lineWidth = 1.0f", text)
        self.assertIn("verify_culling_and_front_face", text)
        self.assertIn("verify_depth", text)
        self.assertIn("verify_viewport_scissor", text)
        self.assertIn("verify_msaa", text)
        self.assertIn("verify_clip_generated_points", text)
        self.assertIn("expected four final 1px polygon", text)

    def test_runner_enables_metal_validation_and_rejects_fallback(self) -> None:
        text = RUNNER.read_text(encoding="utf-8")
        self.assertIn("MTL_DEBUG_LAYER=1", text)
        self.assertIn("MTL_SHADER_VALIDATION=1", text)
        self.assertIn("MoltenVK", text)
        self.assertIn("DYLD_PRINT_LIBRARIES=1", text)
        self.assertIn("KOSMICKRISP_POLYGON_MODES_OK", text)


if __name__ == "__main__":
    unittest.main()
