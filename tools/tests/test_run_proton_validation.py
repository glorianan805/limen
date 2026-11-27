
try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import importlib.util
from pathlib import Path
import sys
import tempfile
import unittest
from types import SimpleNamespace
from unittest import mock

MODULE_PATH = Path(__file__).resolve().parents[1] / "run_proton_validation.py"
SPEC = importlib.util.spec_from_file_location("run_proton_validation", MODULE_PATH)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MODULE
SPEC.loader.exec_module(MODULE)


class ValidationLogTests(unittest.TestCase):
    def test_pe32_mouse_requires_guest_motion_and_both_button_edges(self):
        lines = ["LIMEN_WINDOW_MOUSE:move x=10 y=20",
                 "LIMEN_WINDOW_MOUSE:button=down x=10 y=20",
                 "LIMEN_WINDOW_MOUSE:button=up x=10 y=20"]
        self.assertTrue(MODULE.pe32_mouse_consumed('\n'.join(lines)))
        for omitted in range(3):
            self.assertFalse(MODULE.pe32_mouse_consumed('\n'.join(
                line for index, line in enumerate(lines) if index != omitted)))
        self.assertFalse(MODULE.pe32_mouse_consumed(
            'LIMEN_INPUT_STAGE:virtio-input-queued:PointerButton pressed=true'))

    def test_all_pe32_window_backends_require_host_input(self):
        for backend in ("dxmt", "dxvk-moltenvk", "dxvk-kosmickrisp", "dxvk-lavapipe"):
            with self.subTest(backend=backend):
                self.assertTrue(MODULE.uses_host_window_fixture(SimpleNamespace(
                    backend=backend, workload_abi="i386", mode="window", legacy_api=None,
                )))

    def test_self_driven_fixtures_do_not_receive_host_window_input(self):
        for abi, mode, legacy in (("x86_64", "window", None),
                                  ("i386", "smoke", None),
                                  ("i386", "window", "d3d10")):
            with self.subTest(abi=abi, mode=mode, legacy=legacy):
                self.assertFalse(MODULE.uses_host_window_fixture(SimpleNamespace(
                    workload_abi=abi, mode=mode, legacy_api=legacy,
                )))

    def test_candidate_runtime_paths_are_isolated_from_the_baseline(self):
        baseline_disk, baseline_venus = MODULE.development_runtime_paths("baseline")
        candidate_disk, candidate_venus = MODULE.development_runtime_paths("mesa-26.2.3")
        vkd3d_disk, vkd3d_venus = MODULE.development_runtime_paths("vkd3d-3.0.1")
        self.assertNotEqual(baseline_disk, candidate_disk)
        self.assertNotEqual(baseline_disk, vkd3d_disk)
        self.assertNotEqual(baseline_venus, candidate_venus)
        self.assertIn("mesa-26.2.3", str(candidate_disk))
        self.assertIn("26.2.3", str(candidate_venus))
        self.assertIn("vkd3d-3.0.1", str(vkd3d_disk))
        self.assertEqual(vkd3d_venus, baseline_venus)

    def test_unknown_runtime_variant_is_rejected(self):
        with self.assertRaises(ValueError):
            MODULE.development_runtime_paths("not-a-runtime")

    def test_bundle_layout_requires_every_immutable_launch_artifact(self):
        with tempfile.TemporaryDirectory() as temporary:
            bundle = Path(temporary) / "Limen.app"
            with self.assertRaises(FileNotFoundError):
                MODULE.bundled_host_artifacts(bundle)

    def test_bundle_process_trace_requires_the_vmm_and_render_server(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            artifacts = MODULE.HostLaunchArtifacts(
                label="application-bundle",
                vmm=root / "Contents/MacOS/limen-vmm",
                renderer=root / "Contents/MacOS/virgl_render_server",
                kernel=root / "kernel",
                initrd=root / "initrd",
                seed_disk=root / "seed",
                frameworks=root / "Frameworks",
                bundle=root,
            )
            trace = root / "processes.tsv"
            trace.write_text(
                f"101\t{artifacts.vmm}\tMach-O 64-bit executable arm64\n"
            )
            self.assertEqual(
                MODULE.bundle_processes_seen(trace, artifacts),
                [str(artifacts.renderer)],
            )

    def test_bundle_launch_audit_uses_the_desktop_not_a_developer_workload(self):
        source = MODULE.Path(MODULE.__file__).read_text()
        self.assertIn('" limen.linux_shell=1 limen.linux_shell_test=1"', source)
        self.assertIn('if arguments.host_launch_audit', source)
        self.assertIn('"LIMEN_LINUX_XTERM_OK"', source)

    def test_host_failures_are_rejected(self):
        text = "\n".join(
            [
                "virtio-gpu renderer fence 24 timed out after five seconds",
                "npt: dispatch error ctx=6",
                "MAP_BLOB failed for resource 7",
                "fatal ring command stream error; terminating worker",
            ]
        )
        self.assertEqual(
            MODULE.host_failure_markers(text),
            [
                "host:renderer-fence-timeout",
                "host:neptune-dispatch-error",
                "host:map-blob-failure",
                "host:fatal-renderer-worker",
            ],
        )

    def test_clean_host_log_has_no_failures(self):
        self.assertEqual(
            MODULE.host_failure_markers(
                "neptune unixlib wsi: initialized for window 0x20001\n"
            ),
            [],
        )

    def test_dxmt_wsi_accepts_swapchain_recreation(self):
        self.assertEqual(
            MODULE.dxmt_wsi_pixmap_count(
                "LIMEN_DXMT_WSI_READY:pixmaps=6\n"
                "LIMEN_DXMT_WSI_PRESENTED:1\n"
            ),
            6,
        )

    def test_dxmt_wsi_requires_ready_marker(self):
        self.assertIsNone(MODULE.dxmt_wsi_pixmap_count("unrelated output\n"))

    def test_backend_mapping_keeps_driver_and_translator_identity_separate(self):
        moltenvk = MODULE.validation_backend("dxvk-moltenvk")
        kosmickrisp = MODULE.validation_backend("dxvk-kosmickrisp")
        self.assertEqual(moltenvk.translator, "dxvk")
        self.assertEqual(kosmickrisp.translator, "dxvk")
        self.assertEqual(moltenvk.host_vulkan_lane, "moltenvk")
        self.assertEqual(kosmickrisp.host_vulkan_lane, "kosmickrisp")
        self.assertNotEqual(
            moltenvk.measurement_backend,
            kosmickrisp.measurement_backend,
        )

    def test_wined3d_validation_is_window_only_and_records_virgl_angle(self):
        backend = MODULE.validation_backend("wined3d-gl")
        self.assertEqual(backend.supported_modes, ("window",))
        self.assertEqual(backend.measurement_backend, "virgl-angle")
        self.assertEqual(backend.translator, "wined3d")
        self.assertIn("LIMEN_WINED3D_LOADED", backend.extra_markers)

    def test_wined3d_zink_validation_uses_kosmickrisp(self):
        backend = MODULE.validation_backend("wined3d-zink-kosmickrisp")
        self.assertEqual(backend.supported_modes, ("window",))
        self.assertEqual(backend.measurement_backend, "zink-venus-kosmickrisp")
        self.assertEqual(backend.host_vulkan_lane, "kosmickrisp")
        self.assertEqual(backend.graphics_profile, "wined3d-zink-kosmickrisp")
        self.assertTrue(backend.wined3d)

    def test_legacy_vm_lifecycle_uses_read_only_root_marker_not_render_success(self):
        self.assertEqual(
            MODULE.validation_vm_success_marker("d3d10"),
            "LIMEN_RUNTIME_ROOT_READONLY",
        )
        self.assertEqual(
            MODULE.validation_vm_success_marker(None),
            "LIMEN_RUNTIME_COMPLETE",
        )

    def test_llvmpipe_wined3d_is_a_software_smoke_control(self):
        backend = MODULE.validation_backend("wined3d-llvmpipe")
        self.assertEqual(backend.supported_modes, ("smoke",))
        self.assertEqual(backend.measurement_backend, "llvmpipe")
        self.assertEqual(backend.graphics_profile, "wined3d-llvmpipe")
        self.assertIn("LIMEN_WINED3D_LOADED", backend.extra_markers)

    def test_legacy_api_and_bitness_fail_closed_before_launch(self):
        invalid_argv = (
            ["run_proton_validation.py", "--mode", "window", "--backend", "wined3d-gl", "--legacy-api", "d3d7"],
            ["run_proton_validation.py", "--mode", "window", "--backend", "wined3d-gl", "--legacy-api", "d3d9", "--workload-abi", "arm64"],
            ["run_proton_validation.py", "--mode", "window", "--backend", "dxvk-moltenvk", "--legacy-api", "d3d9"],
        )
        for argv in invalid_argv:
            with self.subTest(argv=argv), mock.patch.object(sys, "argv", argv):
                with self.assertRaises(SystemExit) as raised:
                    MODULE.main()
                self.assertEqual(raised.exception.code, 2)

    def test_stream_output_only_requires_d3d10_legacy_fixture(self):
        invalid_argv = (
            ["run_proton_validation.py", "--mode", "window", "--backend", "wined3d-zink-kosmickrisp", "--legacy-stream-output-only"],
            ["run_proton_validation.py", "--mode", "window", "--backend", "wined3d-zink-kosmickrisp", "--legacy-api", "d3d9", "--legacy-stream-output-only"],
        )
        for argv in invalid_argv:
            with self.subTest(argv=argv), mock.patch.object(sys, "argv", argv):
                with self.assertRaises(SystemExit) as raised:
                    MODULE.main()
                self.assertEqual(raised.exception.code, 2)

    def test_lavapipe_validation_is_smoke_only_and_cannot_be_ranked_as_hardware(self):
        backend = MODULE.validation_backend("dxvk-lavapipe")
        self.assertEqual(backend.supported_modes, ("smoke",))
        self.assertEqual(backend.measurement_backend, "lavapipe")
        self.assertEqual(backend.graphics_profile, "vulkan-software")
        self.assertIn("LIMEN_VULKAN_SOFTWARE_DEVICE:", backend.extra_markers)

    def test_hardware_backends_can_run_the_non_graphical_fex_ordering_gate(self):
        self.assertIn("ordering", MODULE.validation_backend("dxvk-moltenvk").supported_modes)
        self.assertIn("ordering", MODULE.validation_backend("dxmt").supported_modes)
        self.assertNotIn("ordering", MODULE.validation_backend("dxvk-lavapipe").supported_modes)

    def test_ordering_gate_validates_integrated_fex_semantics_without_claiming_mode(self):
        source = MODULE.Path(MODULE.__file__).read_text()
        self.assertIn('if arguments.mode == "ordering"', source)
        self.assertIn('"LIMEN_PROTON_FEX_TSO_SEMANTICS:validated"', source)
        self.assertIn('"mp_forbidden=0"', source)
        self.assertIn('"fenced_sb_forbidden=0"', source)
        self.assertIn('"LIMEN_PROTON_FEX_VERSION:"', source)
        self.assertNotIn('"LIMEN_PROTON_FEX_VERSION:FEX-2607"', source)

    def test_dxmt_keeps_neptune_specific_evidence(self):
        backend = MODULE.validation_backend("dxmt")
        self.assertTrue(backend.dxmt)
        self.assertEqual(backend.measurement_backend, "neptune-dxmt")
        self.assertIn(
            "LIMEN_DXMT_PREFIX_READY:arm64ec-neptune",
            backend.extra_markers,
        )

    def test_validation_sync_and_cache_markers_are_explicit(self):
        # The VM-level validator checks these markers in every real workload.
        # This small test catches a future refactor that would reduce the check
        # to merely finding /dev/ntsync or trusting an unbounded FEX default.
        source = MODULE.Path(MODULE.__file__).read_text()
        self.assertIn('"LIMEN_WINE_SYNC_MODE:ntsync"', source)
        self.assertIn('"LIMEN_PROTON_FEX_LOADED:1"', source)
        self.assertIn('"LIMEN_PROTON_FEX_TSO_REQUEST:enabled"', source)
        self.assertIn('"LIMEN_PROTON_FEX_GPR_TSO:"', source)
        self.assertIn('"LIMEN_STANDALONE_FEX_GPR_TSO:"', source)
        self.assertIn('"--fex-cache-mode"', source)

    def test_fex_strategy_override_is_explicitly_standalone_only(self):
        source = MODULE.Path(MODULE.__file__).read_text()
        self.assertIn('"--expect-standalone-fex-gpr-tso"', source)
        self.assertIn('"--expect-fex-gpr-tso"', source)
        self.assertIn('does not describe Proton-integrated FEX', source)

    def test_i386_validation_requires_its_own_workload_and_abi_markers(self):
        source = MODULE.Path(MODULE.__file__).read_text()
        self.assertIn('"--workload-abi"', source)
        self.assertIn('limen.proton_{boot_mode}=1', source)
        self.assertIn('LIMEN_PROTON_DXVK_I386_ABI:i386-pe', source)
        self.assertIn('LIMEN_PROTON_D3D11_I386_OK', source)

    def test_i386_nonlegacy_matrix_includes_kosmickrisp_window(self):
        self.assertTrue(MODULE.supports_i386_nonlegacy("dxvk-moltenvk", "smoke"))
        self.assertTrue(MODULE.supports_i386_nonlegacy("dxvk-moltenvk", "window"))
        self.assertTrue(MODULE.supports_i386_nonlegacy("dxvk-kosmickrisp", "smoke"))
        self.assertTrue(MODULE.supports_i386_nonlegacy("dxvk-kosmickrisp", "window"))
        self.assertTrue(MODULE.supports_i386_nonlegacy("dxmt", "smoke"))
        self.assertTrue(MODULE.supports_i386_nonlegacy("dxmt", "window"))
        self.assertFalse(MODULE.supports_i386_nonlegacy("dxvk-lavapipe", "smoke"))
        self.assertFalse(MODULE.supports_i386_nonlegacy("dxvk-kosmickrisp", "benchmark"))

    def test_i386_ordering_is_supported_on_both_venus_host_drivers(self):
        for backend in ("dxvk-moltenvk", "dxvk-kosmickrisp"):
            with self.subTest(backend=backend):
                self.assertTrue(MODULE.supports_i386_nonlegacy(backend, "ordering"))

    def test_legacy_d3d9_is_a_separate_i386_dxvk_probe(self):
        source = MODULE.Path(MODULE.__file__).read_text()
        self.assertIn('"--legacy-d3d9"', source)
        self.assertIn('"d3d9smoke"', source)
        self.assertIn('LIMEN_PROTON_DXVK_D3D9_I386_ABI:i386-pe', source)
        self.assertIn('LIMEN_PROTON_D3D9_I386_OK', source)

    def test_d3d12_candidate_is_isolated_and_not_a_product_backend(self):
        source = MODULE.Path(MODULE.__file__).read_text()
        self.assertNotIn("vkd3d-moltenvk-candidate", MODULE.VALIDATION_BACKENDS)
        self.assertIn('"--d3d12-candidate"', source)
        self.assertIn('"d3d12smoke"', source)
        self.assertIn('"vkd3d-3.0.1"', source)
        self.assertIn('"vkd3d-moltenvk-candidate"', source)
        self.assertIn('"translator": "vkd3d-proton"', source)
        self.assertIn("LIMEN_PROTON_VKD3D_ABI:arm64ec-chpe", source)
        self.assertIn(
            "LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-arm64ec-vkd3d-proton-3.0.1-venus-moltenvk",
            source,
        )
        self.assertIn(
            "LIMEN_VKD3D_CAPABILITY_GATE_OK:vkd3d-proton-3.0.1-3b10bd7a",
            source,
        )
        self.assertIn("bytes=4096 hash=406208e429e24325", source)

    def test_dxvk_311_candidate_has_an_exact_prelaunch_capability_gate(self):
        source = MODULE.Path(MODULE.__file__).read_text()
        guest_init = (
            MODULE.Path(MODULE.__file__).resolve().parents[1]
            / "guest/runtime/limen-runtime-init"
        ).read_text()
        self.assertIn(
            "LIMEN_DXVK_CAPABILITY_GATE_OK:dxvk-3.1.1-b1a1c99a",
            source,
        )
        self.assertIn('"dxvk-3.1.1-b1a1c99a"', source)
        self.assertIn(
            'candidate_contract=dxvk-3.1.1-b1a1c99a',
            guest_init,
        )
        self.assertIn(
            '--backend venus-molten-vk',
            guest_init,
        )

    def test_wine_vkd3d_runtime_proof_requires_builtin_d3d12_and_vkd3d(self):
        guest_init = (
            MODULE.Path(MODULE.__file__).resolve().parents[1]
            / "guest/runtime/limen-runtime-init"
        ).read_text()
        proof = guest_init.split(
            'if test "$status" = 0 && test "$wine_vkd3d" = 1; then',
            1,
        )[1].split("    fi\n", 1)[0]
        self.assertIn("Loaded .*d3d12\\.dll\".*: builtin$", proof)
        self.assertIn("Loaded .*dxgi\\.dll\".*: builtin$", proof)
        self.assertIn("vkd3d:[0-9a-f]+:(trace|warn|err):", proof)
        self.assertNotIn("d3d12core\\.dll\".*: builtin$' \"$proton_log\" &&", proof)


if __name__ == "__main__":
    unittest.main()
