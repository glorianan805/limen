import importlib.util
from pathlib import Path
import sys
import tempfile
import unittest


MODULE_PATH = Path(__file__).resolve().parents[1] / "graphics_catalogue.py"
SPEC = importlib.util.spec_from_file_location("graphics_catalogue_test", MODULE_PATH)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MODULE
SPEC.loader.exec_module(MODULE)

CATALOGUE = Path(__file__).resolve().parents[2] / "config/graphics-catalogue.toml"


class GraphicsCatalogueTests(unittest.TestCase):
    def test_confirmed_moltenvk_legacy_failures_stay_visible_but_blocked(self):
        catalogue = MODULE.load_graphics_catalogue(CATALOGUE)
        stack = catalogue.backends['dxvk-moltenvk']
        self.assertEqual(set(dict(stack.api_blockers)), {'d3d8', 'd3d9', 'd3d10'})
        self.assertTrue(stack.launchable)  # D3D11 retains its separate evidence.
        for name in ['dxvk-lavapipe', 'wined3d-llvmpipe']:
            self.assertFalse(dict(catalogue.backends[name].api_blockers))

    def test_gfxstream_candidates_cannot_be_selected_as_defaults(self):
        catalogue = MODULE.load_graphics_catalogue(CATALOGUE)
        self.assertEqual(catalogue.default_backend, "dxvk-moltenvk")
        for name in ("dxvk-gfxstream-moltenvk", "dxvk-gfxstream-kosmickrisp"):
            stack = catalogue.backends[name]
            self.assertEqual(stack.transport_id, "gfxstream")
            self.assertFalse(stack.launchable)
            self.assertIn("no Venus fallback", stack.unavailable_reason)
            self.assertNotIn(name, catalogue.default_api_stacks.values())

    def test_shared_catalogue_owns_host_lanes_and_requirements(self):
        catalogue = MODULE.load_graphics_catalogue(CATALOGUE)
        self.assertEqual(set(catalogue.host_vulkan_lanes), {"moltenvk", "kosmickrisp"})
        stack = catalogue.backends["dxvk-moltenvk"]
        self.assertEqual(stack.launcher_contract, "proton-graphics-v1")
        self.assertEqual(stack.requirements.api_families, ("d3d8", "d3d9", "d3d10", "d3d11"))
        self.assertEqual(stack.requirements.minimum_vulkan_api, "1.3")
        self.assertIn("VK_EXT_depth_clip_enable", stack.requirements.vulkan_extensions)
        self.assertEqual(stack.requirements.helper_bitness, ("x86", "x86-64"))
        self.assertEqual(stack.requirements.installer_bitness, ("x86", "x86-64"))
        wined3d = catalogue.backends["wined3d-gl"]
        self.assertEqual(wined3d.requirements.main_bitness, ("x86", "x86-64"))
        self.assertEqual(wined3d.requirements.helper_bitness, ("x86", "x86-64"))
        self.assertEqual(wined3d.requirements.installer_bitness, ("x86", "x86-64"))
        self.assertEqual(
            set(catalogue.qualification_contracts),
            {
                "dxvk-3.1.1-b1a1c99a",
                "vkd3d-proton-212991fc",
                "vkd3d-proton-3.0.1-3b10bd7a",
            },
        )
        dxvk_311 = catalogue.qualification_contracts["dxvk-3.1.1-b1a1c99a"]
        self.assertIn("fillModeNonSolid", dxvk_311.vulkan_features)
        vkd3d = catalogue.qualification_contracts["vkd3d-proton-212991fc"]
        vkd3d_301 = catalogue.qualification_contracts[
            "vkd3d-proton-3.0.1-3b10bd7a"
        ]
        self.assertEqual(vkd3d_301, vkd3d)
        self.assertIn("robustImageAccess2", vkd3d.vulkan_features)
        self.assertIn("robustBufferAccessUpdateAfterBind", vkd3d.vulkan_properties)
        self.assertEqual(
            dict(vkd3d.minimum_vulkan_limits)[
                "maxPerStageDescriptorUpdateAfterBindSampledImages"
            ],
            1_000_000,
        )

    def test_component_resolution_is_fail_closed(self):
        catalogue = MODULE.load_graphics_catalogue(CATALOGUE)
        resolved = MODULE.resolve_component_stack(catalogue, "dxvk", "venus", "moltenvk")
        self.assertEqual(resolved.name, "dxvk-moltenvk")
        with self.assertRaisesRegex(ValueError, "unsupported graphics component combination"):
            MODULE.resolve_component_stack(catalogue, "dxvk", "neptune", "moltenvk")

    def test_schema_one_is_rejected_instead_of_silently_reinterpreted(self):
        source = CATALOGUE.read_text().replace("schema_version = 2", "schema_version = 1", 1)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "catalogue.toml"
            path.write_text(source)
            with self.assertRaisesRegex(ValueError, "schema_version must be 2"):
                MODULE.load_graphics_catalogue(path)


if __name__ == "__main__":
    unittest.main()
