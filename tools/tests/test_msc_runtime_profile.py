#!/usr/bin/env python3
"""CPU malformed-input and enablement tests for the compiled runtime parser.

No Vulkan loader or GPU is used. All temporary files stay under build/results.
"""
import copy
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
import msc_guest_profile as capture
import msc_runtime_profile as runtime


@unittest.skipUnless(os.environ.get("LIMEN_RUNTIME_PROFILE_NATIVE_TESTS") == "1",
                     "native parser tests need the pinned headers/Fossilize checkout and a compiler")
class RuntimeProfileTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.source = ROOT / "build/upstream/fossilize"
        cls.headers = ROOT / "build/upstream/vulkan-headers"
        cls.reg = runtime.registry(cls.headers / "registry/vk.xml")
        base = ROOT / "build/results/prerelease-prewarm-capture-20261023"
        base.mkdir(parents=True, exist_ok=True)
        cls.temporary = tempfile.TemporaryDirectory(prefix="parser-tests-", dir=base)
        cls.out = Path(cls.temporary.name)
        (cls.out / "limen_runtime_profile.hpp").write_text(runtime.generate(cls.reg))
        rows = [f"    out->features.{name} = VK_TRUE;" for name in cls.reg["core"]]
        rows += ["    for (auto *p = static_cast<VkBaseOutStructure *>(out->pNext); p; p = p->pNext) {",
                 "        switch (p->sType) {"]
        for name, spec in cls.reg["features"].items():
            if not spec["providers"]:
                continue
            rows += ["#if " + " || ".join(f"defined({p})" for p in spec["providers"]),
                     f"        case {spec['stype']}: {{",
                     f"            auto *f = reinterpret_cast<{name} *>(p);",
                     *[f"            f->{field} = VK_TRUE;" for field in spec["fields"]],
                     "            break; }", "#endif"]
        rows += ["        default: abort();", "        }", "    }"]
        (cls.out / "runtime_mock_features.inc").write_text("\n".join(rows) + "\n")
        cls.binary = cls.out / "parser"
        compiler = ["xcrun", "clang++"] if platform.system() == "Darwin" else ["c++"]
        cmd = compiler + ["-std=c++14", "-O0", "-g", "-fsanitize=address,undefined",
                          "-fno-omit-frame-pointer", "-Wno-deprecated-declarations",
                          "-I" + str(cls.headers / "include"),
                          "-I" + str(cls.source / "rapidjson/include"),
                          "-I" + str(cls.out),
                          str(ROOT / "tools/tests/msc_runtime_profile_cpu.cpp"), "-o", str(cls.binary)]
        result = subprocess.run(cmd, capture_output=True, text=True)
        (base / "parser-build.log").write_text(result.stdout + result.stderr)
        if result.returncode:
            raise RuntimeError(result.stderr)
        core = dict.fromkeys(cls.reg["core"], 0)
        core["robustBufferAccess"] = 1
        limits = {name: ([0] * spec["count"] if spec["count"] > 1 else 0)
                  for name, spec in cls.reg["limits"].items()}
        cls.example = dict(
            schema=1, origin=capture.ORIGIN, registry_sha256=runtime.REGISTRY,
            synthetic=False, complete=True, vkCreateDevice_result=0,
            session="cpu-parser-fixture",
            process=dict(pid=42, platform="Linux", machine="aarch64"),
            application=dict(name="cpu-fixture.exe", engine="DXVK", version=1,
                             engine_version=2, api_version=(1 << 22) | (3 << 12)),
            physical_device=dict(name="CPU parser fixture, not GPU output", api_version=(1 << 22) | (3 << 12),
                                 driver_version=1, vendor_id=0, device_id=0, limits=limits),
            device=dict(flags=0, extensions=["VK_EXT_robustness2"], core_source="VkPhysicalDeviceFeatures2",
                        core_features=core,
                        feature_chain=[dict(name="VkPhysicalDeviceRobustness2FeaturesKHR",
                                            fields=dict(robustBufferAccess2=0, robustImageAccess2=0, nullDescriptor=1))],
                        unknown_pnext=[], queues=[
                            dict(flags=0, family=0, priorities=[1.0], pnext=[]),
                            dict(flags=0, family=1, priorities=[0.75, 0.25], pnext=[])])
        )

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def run_profile(self, value=None, *, raw=None, mode="parse", accepted=True, path=None):
        value = self.example if value is None else value
        path = path or self.out / (self.id().rsplit(".", 1)[-1] + ".json")
        if raw is not None:
            path.write_bytes(raw if isinstance(raw, bytes) else raw.encode())
        elif not path.exists():
            path.write_text(json.dumps(value))
        run = subprocess.run([str(self.binary), str(path), mode],
                             capture_output=True, text=True, timeout=15)
        self.assertNotIn("AddressSanitizer", run.stderr)
        self.assertNotIn("runtime error:", run.stderr)
        self.assertEqual(run.returncode, 0 if accepted else 1, run.stderr + run.stdout)
        result = json.loads(run.stdout)
        self.assertEqual(result["accepted"], accepted)
        return result, run.stderr

    def bad(self, update):
        value = copy.deepcopy(self.example)
        update(value)
        result, _ = self.run_profile(value, accepted=False)
        self.assertEqual(result["feature_queries"], 0)

    def test_exact_false_features_survive_supported_true_query(self):
        result, _ = self.run_profile(mode="check")
        self.assertEqual(result["feature_queries"], 1)
        self.assertEqual(result["robust"], 1)
        self.assertEqual(result["geometry"], 0)
        self.assertTrue(result["null_descriptor"])
        self.assertEqual(result["extensions"], 1)
        self.assertEqual(result["queues"], 2)
        self.assertEqual(result["second_priority"], 0.25)

    def test_multiple_runtime_profiles_share_the_one_compiled_binary(self):
        a, _ = self.run_profile(mode="check")
        value = copy.deepcopy(self.example)
        value["device"]["core_features"]["robustBufferAccess"] = 0
        value["device"]["core_features"]["geometryShader"] = 1
        value["device"]["feature_chain"][0]["fields"]["nullDescriptor"] = 0
        path = self.out / "second-profile.json"
        b, _ = self.run_profile(value, mode="check", path=path)
        self.assertEqual((a["robust"], a["geometry"], a["null_descriptor"]), (1, 0, True))
        self.assertEqual((b["robust"], b["geometry"], b["null_descriptor"]), (0, 1, False))

    def test_actual_capture_is_admitted_without_vulkan_queries(self):
        path = os.environ.get("LIMEN_RUNTIME_PROFILE_CAPTURE")
        if not path:
            self.skipTest("no explicit actual game capture supplied")
        result, _ = self.run_profile(raw=Path(path).read_bytes())
        self.assertTrue(result["loaded"])
        self.assertEqual(result["feature_queries"], 0)

    def test_missing_capture_feature_is_not_enabled_from_host(self):
        self.bad(lambda v: v["device"]["core_features"].pop("geometryShader"))

    def test_unknown_feature_structure(self):
        self.bad(lambda v: v["device"]["feature_chain"][0].update(name="VkUnknownFeaturesLIMEN"))

    def test_missing_extension_feature_field(self):
        self.bad(lambda v: v["device"]["feature_chain"][0]["fields"].pop("nullDescriptor"))

    def test_unknown_extension_feature_field(self):
        self.bad(lambda v: v["device"]["feature_chain"][0]["fields"].update(extra=1))

    def test_boolean_feature_is_not_vulkan_uint(self):
        self.bad(lambda v: v["device"]["core_features"].update(geometryShader=True))

    def test_nonboolean_feature_integer(self):
        self.bad(lambda v: v["device"]["core_features"].update(geometryShader=2))

    def test_duplicate_json_key(self):
        raw = json.dumps(self.example).replace('"schema": 1', '"schema": 1, "schema": 1')
        result, _ = self.run_profile(raw=raw, accepted=False)
        self.assertEqual(result["feature_queries"], 0)

    def test_duplicate_nested_json_key(self):
        raw = json.dumps(self.example).replace('"nullDescriptor": 1', '"nullDescriptor": 1, "nullDescriptor": 0')
        self.run_profile(raw=raw, accepted=False)

    def test_duplicate_structure(self):
        self.bad(lambda v: v["device"]["feature_chain"].append(copy.deepcopy(v["device"]["feature_chain"][0])))

    def test_duplicate_extension(self):
        self.bad(lambda v: v["device"]["extensions"].append(v["device"]["extensions"][0]))

    def test_registry_mismatch(self):
        self.bad(lambda v: v.update(registry_sha256="0" * 64))

    def test_synthetic_capture(self):
        self.bad(lambda v: v.update(synthetic=True))

    def test_unsuccessful_device_creation(self):
        self.bad(lambda v: v.update(vkCreateDevice_result=-3))

    def test_incomplete_capture(self):
        self.bad(lambda v: v.update(complete=False))

    def test_unknown_top_level_record(self):
        self.bad(lambda v: v.update(capability_probe={}))

    def test_wrong_guest_architecture(self):
        self.bad(lambda v: v["process"].update(machine="x86_64"))

    def test_device_flags(self):
        self.bad(lambda v: v["device"].update(flags=1))

    def test_unknown_pnext(self):
        self.bad(lambda v: v["device"].update(unknown_pnext=[100]))

    def test_missing_observed_limit(self):
        self.bad(lambda v: v["physical_device"]["limits"].pop("maxImageDimension1D"))

    def test_negative_unsigned_observed_limit(self):
        self.bad(lambda v: v["physical_device"]["limits"].update(maxImageDimension1D=-1))

    def test_duplicate_queue_family(self):
        self.bad(lambda v: v["device"]["queues"][1].update(family=0))

    def test_queue_priority_bounds(self):
        self.bad(lambda v: v["device"]["queues"][0].update(priorities=[1.25]))

    def test_queue_pnext(self):
        self.bad(lambda v: v["device"]["queues"][0].update(pnext=[7]))

    def test_enabled_core_requires_a_source(self):
        self.bad(lambda v: v["device"].update(core_source="none"))

    def test_nonfinite_number(self):
        raw = json.dumps(self.example).replace('"priorities": [1.0]', '"priorities": [NaN]')
        self.run_profile(raw=raw, accepted=False)

    def test_deep_input_rejected_without_parser_recursion(self):
        self.run_profile(raw="[" * 4096 + "0" + "]" * 4096, accepted=False)

    def test_malformed_utf8(self):
        self.run_profile(raw=b'{"name":"\xff"}', accepted=False)

    def test_embedded_nul(self):
        self.bad(lambda v: v["application"].update(name="game\0other"))

    def test_oversized_file(self):
        self.run_profile(raw=b" " * (1024 * 1024 + 1), accepted=False)

    def test_symlink_profile_rejected(self):
        source = self.out / "symlink-target.json"
        source.write_text(json.dumps(self.example))
        path = self.out / "symlink-profile.json"
        path.symlink_to(source)
        self.run_profile(path=path, accepted=False)

    def test_runtime_application_names_are_data(self):
        value = copy.deepcopy(self.example)
        value["application"]["name"] = '"; system("touch /tmp/should-never-execute"); //'
        self.run_profile(value, mode="check")

    def test_unsupported_captured_extension(self):
        self.run_profile(mode="missing-extension", accepted=False)

    def test_unsupported_captured_core(self):
        self.run_profile(mode="missing-core", accepted=False)

    def test_unsupported_captured_chain(self):
        self.run_profile(mode="missing-chain", accepted=False)

    def test_unsupported_captured_queue(self):
        self.run_profile(mode="missing-queue", accepted=False)

    def test_mismatched_application_record(self):
        self.run_profile(mode="application", accepted=False)

    def test_missing_application_record(self):
        self.run_profile(mode="missing-application", accepted=False)

    def test_native_vulkan_10_and_zero_api_keep_the_raw_requested_version(self):
        for requested in (0, 1 << 22):
            with self.subTest(requested=requested):
                value = copy.deepcopy(self.example)
                value['application']['api_version'] = requested
                value['device'].update(extensions=[], feature_chain=[], core_source='pEnabledFeatures')
                result, _ = self.run_profile(value, mode='application-identity',
                    path=self.out / ('native-api-' + str(requested) + '.json'))
                self.assertEqual(result['application_api'], requested)

    def test_v2_metadata_preserves_null_and_explicit_empty_names(self):
        for name, engine in ((None, None), ('', ''), ('native-app', None)):
            with self.subTest(name=name, engine=engine):
                value = copy.deepcopy(self.example)
                value.update(schema=2, origin='limen-vkCreateDevice-capture-v2')
                value['application'].update(present=True, name=name, engine=engine)
                result, _ = self.run_profile(value, mode='application-identity',
                    path=self.out / ('native-names-' + str(name) + '-' + str(engine) + '.json'))
                self.assertEqual(result['name_null'], name is None)
                self.assertEqual(result['engine_null'], engine is None)

    def test_v2_absent_application_info_matches_only_absent_record(self):
        value = copy.deepcopy(self.example)
        value.update(schema=2, origin='limen-vkCreateDevice-capture-v2')
        value['application'] = dict(present=False, name=None, engine=None,
                                    version=0, engine_version=0, api_version=0)
        value['device'].update(extensions=[], feature_chain=[], core_source='pEnabledFeatures')
        self.run_profile(value, mode='missing-application')

    def test_legacy_empty_names_resolve_from_archive_without_changing_features(self):
        value = copy.deepcopy(self.example)
        value['application'].update(name='', engine='')
        result, _ = self.run_profile(value, mode='legacy-null-presence')
        self.assertEqual(result['robust'], 1)
        self.assertTrue(result['null_descriptor'])
        self.assertTrue(result['name_null'])
        self.assertTrue(result['engine_null'])

    def test_v2_invalid_presence_names_and_versions_are_rejected(self):
        changes = [dict(present='true'), dict(name=True), dict(engine=12),
                   dict(present=False), dict(api_version=1), dict(api_version=(1 << 29) | (1 << 22))]
        for index, change in enumerate(changes):
            with self.subTest(change=change):
                value = copy.deepcopy(self.example)
                value.update(schema=2, origin='limen-vkCreateDevice-capture-v2')
                value['application']['present'] = True
                value['application'].update(change)
                self.run_profile(value, accepted=False, path=self.out / ('invalid-v2-' + str(index) + '.json'))


if __name__ == "__main__":
    unittest.main()
