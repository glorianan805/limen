
try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import importlib.util
import contextlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tomllib
import unittest
from unittest import mock


MODULE_PATH = (
    Path(__file__).resolve().parents[2]
    / "guest/runtime/graphics-contract-preflight.py"
)
CATALOGUE_PATH = Path(__file__).resolve().parents[2] / "config/graphics-catalogue.toml"
VKD3D_CONTRACT = "vkd3d-proton-3.0.1-3b10bd7a"
SPEC = importlib.util.spec_from_file_location("graphics_contract_preflight_test", MODULE_PATH)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MODULE
SPEC.loader.exec_module(MODULE)


class GraphicsContractPreflightTests(unittest.TestCase):
    def candidate_contract(self):
        with CATALOGUE_PATH.open("rb") as stream:
            return tomllib.load(stream)["qualification_contracts"][VKD3D_CONTRACT]

    def complete_candidate_backend(self):
        contract = self.candidate_contract()
        return {
            "available": True,
            "features": list(contract.get("backend_features", [])),
            "vulkan": {
                "api_version": contract["minimum_vulkan_api"],
                "features": list(contract["vulkan_features"]),
                "extensions": list(contract["vulkan_extensions"]),
                "properties": list(contract["vulkan_properties"]),
                "limits": dict(contract["minimum_vulkan_limits"]),
            },
        }

    def run_live_gate(self, backend_name, backend):
        arguments = [
            str(MODULE_PATH),
            "--catalogue", str(CATALOGUE_PATH),
            "--contract", VKD3D_CONTRACT,
            "--backend", backend_name,
        ]
        response = subprocess.CompletedProcess(
            args=[], returncode=0,
            stdout=json.dumps({"backends": {backend_name: backend}}),
        )
        output = io.StringIO()
        with mock.patch.object(sys, "argv", arguments), \
                mock.patch.object(MODULE.subprocess, "run", return_value=response) as probe, \
                contextlib.redirect_stdout(output):
            status = MODULE.main()
        probe.assert_called_once_with(
            ("/usr/local/bin/limen-probe", "--format", "json"),
            check=True, text=True, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, timeout=30,
        )
        return status, output.getvalue()

    def test_each_candidate_lane_queries_the_live_guest_probe(self):
        for lane in ("venus-molten-vk", "venus-kosmickrisp"):
            with self.subTest(lane=lane):
                status, output = self.run_live_gate(lane, self.complete_candidate_backend())
                self.assertEqual(status, 0)
                self.assertIn(f"LIMEN_GRAPHICS_CONTRACT_OK:{VKD3D_CONTRACT}:{lane}", output)

    def test_host_version_string_cannot_replace_required_feature_bits(self):
        backend = self.complete_candidate_backend()
        backend["vulkan"]["api_version"] = "1.4.999"
        backend["vulkan"]["features"].remove("nullDescriptor")
        for lane in ("venus-molten-vk", "venus-kosmickrisp"):
            with self.subTest(lane=lane):
                status, output = self.run_live_gate(lane, backend)
                self.assertEqual(status, 1)
                self.assertIn("missing-feature:nullDescriptor", output)
                self.assertNotIn("LIMEN_GRAPHICS_CONTRACT_OK:", output)

    def test_each_candidate_lane_rejects_insufficient_guest_descriptor_limits(self):
        backend = self.complete_candidate_backend()
        backend["vulkan"]["limits"]["maxPerStageDescriptorUpdateAfterBindSampledImages"] = 999_999
        for lane in ("venus-molten-vk", "venus-kosmickrisp"):
            with self.subTest(lane=lane):
                status, output = self.run_live_gate(lane, backend)
                self.assertEqual(status, 1)
                self.assertIn(
                    "limit:maxPerStageDescriptorUpdateAfterBindSampledImages:999999<1000000",
                    output,
                )

    def test_accepts_complete_contract(self):
        contract = {
            "minimum_vulkan_api": "1.3.204",
            "vulkan_features": ["descriptorIndexing"],
            "vulkan_extensions": ["VK_KHR_push_descriptor"],
            "vulkan_properties": ["robustBufferAccessUpdateAfterBind"],
            "minimum_vulkan_limits": {"maxViews": 1_000_000},
            "backend_features": ["vulkan"],
        }
        backend = {
            "available": True,
            "features": ["vulkan"],
            "vulkan": {
                "api_version": "1.3.300",
                "features": ["descriptorIndexing"],
                "extensions": ["VK_KHR_push_descriptor"],
                "properties": ["robustBufferAccessUpdateAfterBind"],
                "limits": {"maxViews": 1_000_000},
            },
        }
        self.assertEqual(MODULE.rejection_reasons(contract, backend), [])

    def test_rejects_missing_property_and_limit(self):
        contract = {
            "minimum_vulkan_api": "1.3.204",
            "vulkan_properties": ["robustBufferAccessUpdateAfterBind"],
            "minimum_vulkan_limits": {"maxViews": 1_000_000},
        }
        backend = {
            "available": True,
            "vulkan": {
                "api_version": "1.3.204",
                "properties": [],
                "limits": {"maxViews": 999_999},
            },
        }
        self.assertEqual(
            MODULE.rejection_reasons(contract, backend),
            [
                "missing-property:robustBufferAccessUpdateAfterBind",
                "limit:maxViews:999999<1000000",
            ],
        )

    def test_version_comparison_is_numeric(self):
        self.assertGreater(MODULE.version("1.10"), MODULE.version("1.3.999"))

    def test_real_vkd3d_candidate_contract_is_machine_checkable(self):
        catalogue_path = Path(__file__).resolve().parents[2] / "config/graphics-catalogue.toml"
        with catalogue_path.open("rb") as stream:
            contract = tomllib.load(stream)["qualification_contracts"][
                "vkd3d-proton-3.0.1-3b10bd7a"
            ]
        backend = {
            "available": True,
            "features": list(contract.get("backend_features", [])),
            "vulkan": {
                "api_version": contract["minimum_vulkan_api"],
                "features": list(contract.get("vulkan_features", [])),
                "extensions": list(contract.get("vulkan_extensions", [])),
                "properties": list(contract.get("vulkan_properties", [])),
                "limits": dict(contract.get("minimum_vulkan_limits", {})),
            },
        }
        self.assertEqual(MODULE.rejection_reasons(contract, backend), [])


if __name__ == "__main__":
    unittest.main()
