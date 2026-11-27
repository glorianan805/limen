import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from contextlib import redirect_stderr
from io import StringIO

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_guest_profile import (ORIGIN, PROOF_PREFIX, capture_header, load_json,
    registry, replay_header, sha256, transform_fossilize, validate_capture,
    verify_replay_profile)


def fixture():
    reg = dict(sha256="a" * 64, core=["robustBufferAccess"],
               features={"VkPhysicalDeviceImageViewMinLodFeaturesEXT": dict(
                   stype="VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT",
                   fields=["minLod"], providers=["VK_EXT_image_view_min_lod"])},
               limits={"maxPushConstantsSize": dict(type="uint32_t", count=1)})
    value = dict(schema=1, origin=ORIGIN, complete=True, synthetic=False,
        registry_sha256=reg["sha256"], session="synthetic-unit-fixture",
        process=dict(platform="Linux", machine="aarch64", pid=42),
        application=dict(name="Warframe.x64.exe", engine="DXVK", version=1,
                         engine_version=1, api_version=4206592),
        physical_device=dict(name="synthetic", api_version=4206592,
                             driver_version=1, vendor_id=1, device_id=1,
                             limits=dict(maxPushConstantsSize=256)),
        device=dict(flags=0, unknown_pnext=[], extensions=["VK_EXT_image_view_min_lod"],
                    core_features=dict(robustBufferAccess=1), core_source="pEnabledFeatures",
                    feature_chain=[dict(name="VkPhysicalDeviceImageViewMinLodFeaturesEXT",
                                        fields=dict(minLod=1))],
                    queues=[dict(flags=0, family=0, priorities=[1.0], pnext=[])]),
        vkCreateDevice_result=0)
    return reg, value


class GuestProfileValidation(unittest.TestCase):
    def setUp(self):
        self.reg, self.value = fixture()

    def reject(self):
        with self.assertRaises(ValueError):
            validate_capture(self.value, self.reg, "warframe")

    def test_complete_success_is_eligible(self):
        self.assertIs(validate_capture(self.value, self.reg, "warframe"), self.value)

    def test_v2_named_game_capture_remains_eligible(self):
        self.value.update(schema=2, origin='limen-vkCreateDevice-capture-v2')
        self.value['application']['present'] = True
        self.assertIs(validate_capture(self.value, self.reg, 'warframe'), self.value)
        self.value['application']['present'] = False
        self.reject()

    def test_probe_and_launcher_are_not_games(self):
        for name in ("d3ddriverquery64.exe", "Launcher.exe", "vulkaninfo", "re4.exe"):
            self.value["application"]["name"] = name
            self.reject()

    def test_wrong_engine_is_not_game_profile(self):
        self.value["application"]["engine"] = "vkd3d"
        self.reject()

    def test_host_advertisement_is_not_guest_enablement(self):
        self.value["origin"] = "vulkaninfo"
        self.reject()
        self.value["origin"] = ORIGIN
        self.value["process"]["platform"] = "Darwin"
        self.reject()

    def test_synthetic_linux_capture_never_qualifies_as_game_proof(self):
        self.value["synthetic"] = True
        self.reject()
        del self.value["synthetic"]
        self.reject()

    def test_failed_or_incomplete_create_never_passes(self):
        self.value["vkCreateDevice_result"] = -8
        self.reject()
        self.value["vkCreateDevice_result"] = 0
        self.value["complete"] = False
        self.reject()

    def test_missing_feature_is_not_defaulted(self):
        self.value["device"]["core_features"] = {}
        self.reject()

    def test_missing_extension_feature_is_not_defaulted(self):
        self.value["device"]["feature_chain"][0]["fields"] = {}
        self.reject()

    def test_boolean_types_and_values_are_strict(self):
        for value in (True, False, 2, -1, "1"):
            self.value["device"]["core_features"]["robustBufferAccess"] = value
            self.reject()

    def test_duplicate_and_unknown_structures_are_rejected(self):
        self.value["device"]["feature_chain"] *= 2
        self.reject()
        self.value["device"]["feature_chain"] = [dict(name="VkFutureFeature", fields={})]
        self.reject()

    def test_unknown_pnext_is_incomplete(self):
        self.value["device"]["unknown_pnext"] = [123]
        self.reject()

    def test_limits_and_queue_state_cannot_be_omitted(self):
        self.value["physical_device"]["limits"] = {}
        self.reject()
        self.reg, self.value = fixture()
        self.value["device"]["queues"][0]["pnext"] = [123]
        self.reject()

    def test_registry_change_requires_new_capture(self):
        self.value["registry_sha256"] = "b" * 64
        self.reject()

    def test_duplicate_json_key_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)/"duplicate.json"
            path.write_text('{"complete":false,"complete":true}')
            with self.assertRaisesRegex(ValueError, "duplicate JSON key"):
                load_json(path)

    def test_nonfinite_json_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)/"nan.json"
            path.write_text('{"limit":NaN}')
            with self.assertRaisesRegex(ValueError, "non-finite"):
                load_json(path)

    def test_profile_requires_one_success_bound_replay_record(self):
        record = dict(schema=1, capture_sha256="a"*64, game="warframe",
                      vkCreateDevice_result=0, exact_features=True, exact_extensions=True)
        line = PROOF_PREFIX + json.dumps(record) + "\n"
        self.assertTrue(verify_replay_profile(line, "a"*64, "warframe")["verified"])
        for text, digest, game in (
                ("", "a"*64, "warframe"), (line*2, "a"*64, "warframe"),
                (line, "b"*64, "warframe"), (line, "a"*64, "re4"),
                (line + PROOF_PREFIX + "malformed\n", "a"*64, "warframe")):
            self.assertFalse(verify_replay_profile(text, digest, game)["verified"])
        record["vkCreateDevice_result"] = -8
        self.assertFalse(verify_replay_profile(PROOF_PREFIX + json.dumps(record),
                                              "a"*64, "warframe")["verified"])

    def test_unreviewed_fossilize_source_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "differs from reviewed"):
            transform_fossilize("arbitrary source", self.value)

    def test_harness_rejects_incomplete_profile_options_before_compiling(self):
        import msc_fossilize_host as harness
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp)/"uncreated"
            base = ["msc_fossilize_host.py", "--driver", tmp, "--converter", tmp,
                    "--replay", tmp, "--corpus", tmp, "--output", str(output)]
            for options in ([], ["--guest-profile", "missing"],
                            ["--guest-profile", "missing", "--guest-registry", "missing"],
                            ["--guest-profile", "missing", "--guest-registry", "missing",
                             "--game", "warframe", "--minimum-native-coverage", "0.94"],
                            ["--guest-profile", "missing", "--guest-registry", "missing",
                             "--game", "warframe", "--allow-fallback"]):
                with mock.patch.object(sys, "argv", base+options), redirect_stderr(StringIO()):
                    with mock.patch.object(harness.subprocess, "run") as process:
                        with self.assertRaises(SystemExit) as error:
                            harness.main()
                        self.assertEqual(error.exception.code, 2)
                        process.assert_not_called()
                self.assertFalse(output.exists())

    def test_generated_capture_uses_actual_fields(self):
        header = capture_header(self.reg)
        self.assertIn("f->minLod", header)
        self.assertIn("f->robustBufferAccess", header)
        self.assertIn("p->maxPushConstantsSize", header)

    def test_replay_header_keeps_minlod_and_false_features(self):
        self.value["device"]["core_features"]["robustBufferAccess"] = 0
        header = replay_header(self.value, self.reg, "warframe", "a"*64)
        self.assertIn("features2.features.robustBufferAccess = 0;", header)
        self.assertIn("f0.minLod = 1;", header)
        self.assertIn("missing_extension=%s", header)
        self.assertIn("missing_feature=f0.minLod", header)
        self.assertNotIn("omitted_platform_extensions", header)

    def test_host_platform_proof_is_never_exact(self):
        record = dict(schema=1, capture_sha256="a"*64, game="warframe", vkCreateDevice_result=0,
                      exact_features=True, exact_extensions=False,
                      variant="host-platform-extensions-omitted",
                      omitted_platform_extensions=["VK_KHR_external_memory_fd"])
        line = PROOF_PREFIX + json.dumps(record) + "\n"
        self.assertFalse(verify_replay_profile(line, "a"*64, "warframe")["verified"])
        self.assertTrue(verify_replay_profile(line, "a"*64, "warframe",
                                              allow_host_platform=True)["verified"])
        for change in (dict(omitted_platform_extensions=["VK_EXT_custom_border_color"]),
                       dict(omitted_platform_extensions=[]),
                       dict(omitted_platform_extensions=["VK_KHR_swapchain"]*2),
                       dict(exact_features=False), dict(variant="other")):
            text = PROOF_PREFIX + json.dumps(dict(record, **change)) + "\n"
            self.assertFalse(verify_replay_profile(text, "a"*64, "warframe",
                                                   allow_host_platform=True)["verified"], change)

    def test_host_platform_header_omits_only_platform_extensions(self):
        header = replay_header(self.value, self.reg, "warframe", "a"*64, host_platform=True)
        # The proof is JSON inside a C string literal.
        self.assertIn('\\"exact_extensions\\":false', header)
        self.assertIn('\\"variant\\":\\"host-platform-extensions-omitted\\"', header)
        self.assertNotIn('\\"exact_extensions\\":true', header)
        # Captured non-platform extensions and every feature stay mandatory.
        self.assertIn("missing_extension=%s", header)
        self.assertIn("missing_feature=f0.minLod", header)
        allowed = header.split("platform |= ")[0].rsplit("std::vector<const char *>{", 1)[1]
        self.assertNotIn("VK_EXT_image_view_min_lod", allowed)
        self.assertIn('"VK_KHR_external_memory_fd"', allowed)

    def test_replay_queries_properties_for_all_advertised_extensions(self):
        root = os.environ.get("LIMEN_MSC_FOSSILIZE_SOURCE")
        if not root:
            self.skipTest("reviewed Fossilize source not supplied")
        source = Path(root) / "cli/device.cpp"
        text = transform_fossilize(source.read_text(), self.value)
        self.assertIn("queried_property_extensions.push_back(ext.extensionName)", text)
        self.assertNotIn("build_pnext_chain(props, api_version, active_device_extensions.data()", text)


@unittest.skipUnless(os.environ.get("LIMEN_MSC_GUEST_PROFILE_NATIVE") and
                     os.environ.get("LIMEN_MSC_GUEST_PROFILE_REGISTRY"),
                     "native CPU mock and pinned registry not supplied")
class NativeCaptureControls(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.executable = os.environ["LIMEN_MSC_GUEST_PROFILE_NATIVE"]
        cls.reg = registry(os.environ["LIMEN_MSC_GUEST_PROFILE_REGISTRY"])

    def capture(self, mode):
        with tempfile.TemporaryDirectory(dir=os.environ.get("LIMEN_MSC_GUEST_PROFILE_TMP")) as tmp:
            env = dict(os.environ, LIMEN_MSC_DEVICE_CAPTURE_DIR=tmp,
                       LIMEN_MSC_CAPTURE_SESSION="synthetic-native-cpu-control")
            result = subprocess.run([self.executable, mode], env=env, check=True,
                                    capture_output=True, text=True)
            self.assertIn("no Vulkan loader or GPU device", result.stdout)
            files = list(Path(tmp).glob("device-*.json"))
            self.assertEqual(len(files), 1)
            value = load_json(files[0])
        self.assertEqual(value["physical_device"]["name"], "CPU mock; no GPU")
        return value

    def test_full_public_layer_dispatch_and_exact_capture(self):
        value = self.capture("success")
        self.assertTrue(value["complete"])
        self.assertEqual(value["vkCreateDevice_result"], 0)
        self.assertEqual(len(value["device"]["core_features"]), 55)
        self.assertEqual(len(value["physical_device"]["limits"]), 106)
        self.assertEqual(value["physical_device"]["limits"]["minTexelOffset"], -8)
        self.assertEqual(value["physical_device"]["limits"]["maxComputeWorkGroupCount"], [65535, 0, 0])
        chain = {x["name"]: x["fields"] for x in value["device"]["feature_chain"]}
        self.assertEqual(chain["VkPhysicalDeviceImageViewMinLodFeaturesEXT"], dict(minLod=1))
        self.assertEqual(chain["VkPhysicalDeviceVulkan12Features"]["bufferDeviceAddress"], 1)
        self.assertIs(value["synthetic"], True)
        with self.assertRaisesRegex(ValueError, "synthetic capture"):
            validate_capture(value, self.reg, "warframe")
        # Explicit synthetic copy tests the schema; never saved as guest evidence.
        value["synthetic"] = False
        value["process"] = dict(platform="Linux", machine="aarch64", pid=42)
        validate_capture(value, self.reg, "warframe")

    def test_downstream_mutation_cannot_change_observed_input(self):
        value = self.capture("mutate")
        self.assertEqual(value["device"]["feature_chain"][1]["fields"]["minLod"], 1)

    def test_optional_instance_metadata_and_raw_api_are_preserved(self):
        for mode in ('null-names', 'empty-names', 'api-zero', 'api-10', 'no-app'):
            with self.subTest(mode=mode):
                value = self.capture(mode)
                self.assertEqual((value['schema'], value['origin']),
                                 (2, 'limen-vkCreateDevice-capture-v2'))
                app = value['application']
                if mode == 'null-names':
                    self.assertIsNone(app['name']); self.assertIsNone(app['engine'])
                    self.assertTrue(app['present'])
                elif mode == 'empty-names':
                    self.assertEqual((app['name'], app['engine']), ('', ''))
                    self.assertTrue(app['present'])
                elif mode == 'api-zero':
                    self.assertEqual(app['api_version'], 0)
                elif mode == 'api-10':
                    self.assertEqual(app['api_version'], 1 << 22)
                else:
                    self.assertEqual(app, dict(present=False, name=None, engine=None,
                                              version=0, engine_version=0, api_version=0))

    def test_actual_driver_error_is_preserved(self):
        value = self.capture("failure")
        self.assertEqual(value["vkCreateDevice_result"], -8)

    def test_unknown_structure_is_retained_and_incomplete(self):
        value = self.capture("unknown")
        self.assertFalse(value["complete"])
        self.assertEqual(value["device"]["unknown_pnext"], [0x7fffff00])

    def test_legacy_features_are_recorded(self):
        value = self.capture("legacy")
        self.assertEqual(value["device"]["core_source"], "pEnabledFeatures")
        self.assertEqual(value["device"]["core_features"]["robustBufferAccess"], 1)
        self.assertEqual(value["device"]["feature_chain"], [])

    def test_absent_core_features_are_explicitly_disabled(self):
        value = self.capture("none")
        self.assertEqual(value["device"]["core_source"], "none")
        self.assertFalse(any(value["device"]["core_features"].values()))

    def test_probe_identity_remains_distinguishable(self):
        value = self.capture("probe")
        value["synthetic"] = False
        value["process"] = dict(platform="Linux", machine="aarch64", pid=42)
        with self.assertRaisesRegex(ValueError, "wrong application"):
            validate_capture(value, self.reg, "warframe")


if __name__ == "__main__":
    unittest.main()
