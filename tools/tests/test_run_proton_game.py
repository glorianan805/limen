"""Keep launcher backend selection honest without creating a VM or game disk."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()


import importlib.util
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock
from types import SimpleNamespace


MODULE_PATH = Path(__file__).resolve().parents[1] / "run_proton_game.py"
SPEC = importlib.util.spec_from_file_location("run_proton_game", MODULE_PATH)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MODULE
SPEC.loader.exec_module(MODULE)


class SessionResultTests(unittest.TestCase):
    def record(self, host, guest="LIMEN_PROTON_GAME_EXITED:0\n", vm_status=0):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "host.log").write_text(host)
            (root / "guest.log").write_text(guest)
            status = MODULE.record_session_result(root, vm_status, vm_status)
            result = json.loads((root / "session-result.json").read_text())
        return status, result

    def test_renderer_failure_fails_session_even_when_game_and_vm_exit_zero(self):
        failure = {"stage": "renderer", "message": "worker 42 died"}
        status, result = self.record(
            "LIMEN_GRAPHICS_SESSION_FAILED:" + json.dumps(failure)
        )
        self.assertEqual(status, 1)
        self.assertEqual(result["game_exit_statuses"], [0])
        self.assertEqual(result["vm_exit_status"], 0)
        self.assertEqual(result["graphics_failure"], failure)

    def test_first_failure_survives_later_cleanup_errors(self):
        first = {"stage": "renderer", "message": "original failure"}
        second = {"stage": "display", "message": "cleanup failure"}
        _, result = self.record("\n".join(
            "LIMEN_GRAPHICS_SESSION_FAILED:" + json.dumps(value)
            for value in (first, second)
        ))
        self.assertEqual(result["graphics_failure"], first)

    def test_malformed_or_unrelated_events_do_not_claim_renderer_failure(self):
        status, result = self.record(
            'LIMEN_GRAPHICS_SESSION_FAILED:broken\n'
            'LIMEN_GRAPHICS_SESSION_FAILED:{"stage":"game","message":"exit"}\n'
            'LIMEN_GRAPHICS_SESSION_FAILED:{"stage":"renderer","message":" "}'
        )
        self.assertEqual(status, 0)
        self.assertIsNone(result["graphics_failure"])


class LogDrainTests(unittest.TestCase):
    def test_disk_full_keeps_draining_and_copies_to_other_destination(self):
        source = io.BytesIO(b'first\nsecond\n')
        output = SimpleNamespace(buffer=io.BytesIO())
        failed = mock.Mock()
        failed.write.side_effect = OSError(28, 'No space left on device')
        errors = []

        MODULE.tee_stream(source, output, failed, errors)

        self.assertEqual(source.read(), b'')
        self.assertEqual(output.buffer.getvalue(), b'first\nsecond\n')
        failed.write.assert_called_once_with(b'first\n')
        self.assertEqual(len(errors), 1)
        self.assertIn('log logging failed', errors[0])

    def test_broken_output_keeps_writing_log(self):
        source = io.BytesIO(b'first\nsecond\n')
        broken = mock.Mock()
        broken.flush.side_effect = BrokenPipeError()
        log = io.BytesIO()
        errors = []

        MODULE.tee_stream(source, SimpleNamespace(buffer=broken), log, errors)

        self.assertEqual(log.getvalue(), b'first\nsecond\n')
        self.assertEqual(len(errors), 1)
        self.assertIn('output logging failed', errors[0])


class RendererSandboxTests(unittest.TestCase):
    LAUNCHER = MODULE.ROOT / "target/debug/limen-render-sandbox"

    def test_off_keeps_the_direct_server_and_drops_stale_sandbox_variables(self):
        environment = {
            "RENDER_SERVER_EXEC_PATH": "/server",
            "LIMEN_RENDERER_SANDBOX": "enforce",
            "LIMEN_RENDERER_SANDBOX_SERVER": "/elsewhere",
        }
        with tempfile.TemporaryDirectory() as directory:
            self.assertIsNone(MODULE.configure_renderer_sandbox(environment, "off", Path(directory)))
            self.assertEqual(list(Path(directory).iterdir()), [])
        self.assertEqual(environment, {"RENDER_SERVER_EXEC_PATH": "/server"})

    @unittest.skipUnless(LAUNCHER.is_file(), "run cargo build -p limen-render-sandbox first")
    def test_enabled_mode_routes_through_launcher_and_records_its_profile(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            server = root / "virgl_render_server"
            server.write_text("")
            environment = {"RENDER_SERVER_EXEC_PATH": str(server), "HOME": str(root)}
            digest = MODULE.configure_renderer_sandbox(environment, "enforce", root, self.LAUNCHER)
            profile = (root / "renderer-sandbox.sb").read_text()
        self.assertEqual(environment["RENDER_SERVER_EXEC_PATH"], str(self.LAUNCHER))
        self.assertEqual(environment["LIMEN_RENDERER_SANDBOX_SERVER"], str(server))
        self.assertEqual(environment["LIMEN_RENDERER_SANDBOX"], "enforce")
        self.assertIn("(deny default)\n", profile)
        self.assertIn(f'(literal "{server}")', profile)
        self.assertEqual(digest, MODULE.hashlib.sha256(profile.encode()).hexdigest())

    @unittest.skipUnless(LAUNCHER.is_file(), "run cargo build -p limen-render-sandbox first")
    def test_rejected_profile_stops_the_launch(self):
        with tempfile.TemporaryDirectory() as directory:
            environment = {"RENDER_SERVER_EXEC_PATH": "relative/server"}
            with self.assertRaisesRegex(RuntimeError, "must be absolute"):
                MODULE.configure_renderer_sandbox(environment, "report", Path(directory), self.LAUNCHER)


class GameBackendTests(unittest.TestCase):
    def test_cgl_loader_keeps_renderer_first_and_supplies_vmm_dependencies(self):
        environment = {"DYLD_LIBRARY_PATH": "/opt/homebrew/lib"}
        MODULE.configure_cgl_loader_environment(environment)
        directories = environment["DYLD_LIBRARY_PATH"].split(":")
        self.assertEqual(directories[:2], [str(MODULE.CGL_EPOXY_LIB), str(MODULE.CGL_RENDERER / "src")])
        self.assertIn(str(MODULE.ANGLE_LIB), directories)
        self.assertNotIn("/opt/homebrew/lib", directories)
        self.assertEqual(environment["RENDER_SERVER_EXEC_PATH"], str(MODULE.CGL_RENDERER / "server/virgl_render_server"))

    def test_d3d12_requires_an_explicit_policy_instead_of_d3d11_default(self):
        with self.assertRaisesRegex(ValueError, "No default stack for d3d12"):
            MODULE.resolve_backend(None, game_api="d3d12")

    def test_explicit_backend_must_support_the_declared_api(self):
        with self.assertRaisesRegex(ValueError, "does not support API opengl"):
            MODULE.resolve_backend("dxvk-moltenvk", game_api="opengl")

    def test_component_selection_checks_the_declared_api(self):
        with self.assertRaisesRegex(ValueError, "does not support API d3d12"):
            MODULE.resolve_backend(None, "dxvk", "venus", "moltenvk", "d3d12")

    def test_matching_api_and_session_host_resolve_without_substitution(self):
        backend = MODULE.resolve_backend(
            "wine-vkd3d-kosmickrisp", game_api="d3d12",
            session_host_target="kosmickrisp",
        )
        self.assertEqual(backend.name, "wine-vkd3d-kosmickrisp")

    def test_session_host_conflict_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "session host driver is moltenvk"):
            MODULE.resolve_backend(
                None, game_api="opengl", session_host_target="moltenvk",
            )

    def test_vulkan_does_not_reuse_a_dxvk_backend(self):
        with self.assertRaisesRegex(ValueError, "does not support API vulkan"):
            MODULE.resolve_backend("dxvk-moltenvk", game_api="vulkan")

    def test_direct_library_profile_records_one_matching_manifest(self):
        environment = {'VIRGL_VULKAN_LIBRARY': '/pinned/libMoltenVK.dylib'}
        with tempfile.TemporaryDirectory() as directory:
            MODULE.profiling_vulkan_environment(environment, Path(directory))
            manifest = json.loads(Path(environment['VK_DRIVER_FILES']).read_text())

        self.assertEqual(manifest['ICD']['library_path'], '/pinned/libMoltenVK.dylib')

    def test_profile_keeps_the_selected_driver_manifest(self):
        environment = {'VK_DRIVER_FILES': '/pinned/kosmickrisp.json'}
        with tempfile.TemporaryDirectory() as directory:
            MODULE.profiling_vulkan_environment(environment, Path(directory))

        self.assertEqual(environment['VK_DRIVER_FILES'], '/pinned/kosmickrisp.json')

    def test_profile_source_requires_diagnostic_mode(self):
        with self.assertRaises(SystemExit):
            MODULE.profiling_source(MODULE.ROOT / 'build/results/candidate.ext4', False)

    def test_profile_source_rejects_installed_user_state(self):
        with self.assertRaises(SystemExit):
            MODULE.profiling_source(Path.home() / 'Library/Application Support/Limen/runtime.ext4', True)

    def test_profile_source_accepts_an_existing_disposable_candidate(self):
        source = MODULE.ROOT / 'build/results/candidate.ext4'
        with mock.patch.object(Path, 'is_file', return_value=True):
            self.assertEqual(MODULE.profiling_source(source, True), source.resolve())

    def test_disposable_run_refuses_to_start_below_free_space_floor(self):
        usage = mock.Mock(free=50 * 2**30)
        with mock.patch("shutil.disk_usage", return_value=usage):
            with self.assertRaises(SystemExit):
                MODULE.require_disposable_free_space(MODULE.ROOT / "build/results/new-run", 100)
            MODULE.require_disposable_free_space(MODULE.ROOT / "build/results/new-run", 40)

    def test_pe_machine_selects_prefix_dll_architecture(self):
        with tempfile.TemporaryDirectory() as directory:
            exe = Path(directory) / "game.exe"
            header = bytearray(64)
            header[:2] = b"MZ"
            header[60:64] = (64).to_bytes(4, "little")
            for machine, expected in ((0x014c, "i386"), (0x8664, "x86_64")):
                exe.write_bytes(header + b"PE\0\0" + machine.to_bytes(2, "little"))
                self.assertEqual(MODULE.pe_workload_abi(exe), expected)
            exe.write_bytes(header + b"invalid")
            with self.assertRaises(SystemExit):
                MODULE.pe_workload_abi(exe)

    def test_api_change_is_part_of_game_disk_identity(self):
        backend = MODULE.resolve_backend("wined3d-zink-kosmickrisp")
        self.assertNotEqual(self.configuration(backend),
                            self.configuration(backend, game_api="opengl"))
        config = MODULE.shell_launch_config(Path("heaven.exe"), "480", ["-video_app", "opengl"],
                                            backend, game_api="opengl")
        self.assertIn("LIMEN_GAME_API=opengl\n", config)

    def configuration_args(self, **overrides):
        values = {
            "appid": "480",
            "game_args": ["--windowed"],
            "memory_mib": 8192,
            "cpus": 4,
            "drawable_count": 3,
            "display_width": 1280,
            "display_height": 720,
            "retina_scale": "retina",
            "fullscreen": False,
            "display_refresh_hz": 60,
            "display_resize_policy": "follow-window",
            "fex_cache_mode": "disabled",
            "graphics_debug": False,
            "presentation_stall_seconds": None,
            "disk_size_gb": None,
        }
        values.update(overrides)
        return SimpleNamespace(**values)

    def configuration(self, backend, **overrides):
        resolution = {
            "requested": backend.name,
            "host_artifacts": {"vmm": {"sha256": "a" * 64}},
        }
        return MODULE.resolved_launch_configuration(
            backend,
            resolution,
            self.configuration_args(**overrides),
            {"sha256": "b" * 64},
        )

    def test_omitted_backend_preserves_dxvk_moltenvk_default(self):
        backend = MODULE.resolve_backend(None)
        self.assertEqual(backend.name, "dxvk-moltenvk")
        self.assertTrue(backend.launchable)

    def test_opengl_default_is_zink_and_explicit_virgl_stays_explicit(self):
        self.assertEqual(MODULE.resolve_backend(None, game_api="opengl").name,
                         "wined3d-zink-kosmickrisp")
        self.assertEqual(MODULE.resolve_backend("wined3d-gl", game_api="opengl").name,
                         "wined3d-gl")
        self.assertEqual(MODULE.resolve_backend(None, game_api="vulkan").name,
                         "venus-kosmickrisp")
        self.assertEqual(MODULE.resolve_backend("venus-moltenvk", game_api="vulkan").name,
                         "venus-moltenvk")

    def test_backend_catalogue_labels_every_actual_choice(self):
        catalogue = MODULE.format_backend_catalogue()
        self.assertIn("dxvk-moltenvk\texperimental", catalogue)
        self.assertIn("dxvk-kosmickrisp\texperimental", catalogue)
        self.assertIn("dxmt\texperimental", catalogue)
        self.assertIn("wined3d-gl\tdiagnostic", catalogue)

    def test_dxmt_is_explicit_and_launchable_not_replaced_with_dxvk(self):
        backend = MODULE.resolve_backend("dxmt")
        self.assertTrue(backend.launchable)
        self.assertIn("Neptune/DXMT", backend.description)
        MODULE.require_launchable_backend(backend)

    def test_component_stack_resolves_to_the_same_dxvk_moltenvk_path(self):
        backend = MODULE.resolve_backend(None, "dxvk", "venus", "moltenvk")
        self.assertEqual(backend.name, "dxvk-moltenvk")
        self.assertEqual(backend.transport, "Venus")
        self.assertEqual(backend.host_driver, "patched MoltenVK")

    def test_component_stack_resolves_dxmt_without_offering_a_vulkan_target(self):
        backend = MODULE.resolve_backend(None, "dxmt", "neptune", "dxmt")
        self.assertEqual(backend.name, "dxmt")
        with self.assertRaisesRegex(ValueError, "unsupported graphics component combination"):
            MODULE.resolve_backend(None, "dxmt", "neptune", "moltenvk")

    def test_component_stack_requires_all_three_layers_and_cannot_mix_with_preset(self):
        with self.assertRaisesRegex(ValueError, "must be selected together"):
            MODULE.resolve_backend(None, "dxvk", None, None)
        with self.assertRaisesRegex(ValueError, "cannot be combined"):
            MODULE.resolve_backend("dxmt", "dxvk", "venus", "moltenvk")

    def test_explicit_preset_gets_its_own_state_but_legacy_default_does_not_move(self):
        base = Path("/tmp/limen-game")
        backend = MODULE.resolve_backend("dxvk-moltenvk")
        self.assertEqual(MODULE.state_directory(base, backend, False), base)
        configuration_id = "1234567890abcdef"
        self.assertEqual(
            MODULE.state_directory(base, backend, True, configuration_id),
            base / "dxvk-moltenvk-1234567890abcdef",
        )

    def test_dxmt_resolution_records_neptune_separately_from_dxvk(self):
        backend = MODULE.resolve_backend("dxmt")
        self.assertEqual(backend.requirements.api_families, ("d3d10", "d3d11"))
        with self.assertRaisesRegex(ValueError, "no d3d10core"):
            MODULE.resolve_backend("dxmt", game_api="d3d10")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in ("d3d11.dll", "dxgi.dll", "nptunix.dll", "nptunix.so"):
                (root / name).write_bytes(name.encode())
            (root / "build.lock").write_text("windows_abi=arm64ec-chpe\n")
            with (
                mock.patch.object(MODULE, "NEPTUNE_RUNTIME", root),
                mock.patch.object(
                    MODULE,
                    "file_identity",
                    side_effect=lambda path: {"path": str(path), "sha256": "test"},
                ),
                mock.patch.object(
                    MODULE,
                    "host_vulkan_identity",
                    return_value={"lane": "moltenvk", "driver": "patched MoltenVK"},
                ),
            ):
                resolution = MODULE.backend_resolution(backend)
        self.assertEqual(resolution["translator"], "ARM64EC Neptune D3D11")
        self.assertEqual(resolution["transport"], "Neptune")
        self.assertEqual(resolution["host_driver"], "native ARM64 DXMT")

    def test_backend_resolution_records_the_exact_validation_vmm(self):
        backend = MODULE.resolve_backend("dxmt")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            vmm = root / "limen-vmm-agent3"
            vmm.write_bytes(b"isolated validation vmm")
            for name in ("d3d11.dll", "dxgi.dll", "nptunix.dll", "nptunix.so"):
                (root / name).write_bytes(name.encode())
            (root / "build.lock").write_text("windows_abi=arm64ec-chpe\n")
            with (
                mock.patch.object(MODULE, "NEPTUNE_RUNTIME", root),
                mock.patch.object(
                    MODULE,
                    "file_identity",
                    side_effect=lambda path: {"path": str(path), "sha256": "test"},
                ),
                mock.patch.object(
                    MODULE,
                    "host_vulkan_identity",
                    return_value={"lane": "moltenvk", "driver": "patched MoltenVK"},
                ),
            ):
                resolution = MODULE.backend_resolution(backend, vmm)
        self.assertEqual(resolution["host_artifacts"]["vmm"]["path"], str(vmm))

    def test_venus_resolution_records_the_exact_guest_driver_and_icd(self):
        backend = MODULE.resolve_backend("dxvk-moltenvk")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "lib").mkdir()
            (root / "icd.d").mkdir()
            driver = root / "lib/libvulkan_virtio.so"
            icd = root / "icd.d/virtio_icd.json"
            driver.write_bytes(b"venus-driver")
            icd.write_text('{"ICD":{}}')
            (root / "build.lock").write_text("mesa_revision=test\n")
            with (
                mock.patch.object(MODULE, "VENUS_RUNTIME", root),
                mock.patch.object(
                    MODULE,
                    "file_identity",
                    side_effect=lambda path: {"path": str(path), "sha256": "test"},
                ),
                mock.patch.object(
                    MODULE,
                    "host_vulkan_identity",
                    return_value={"lane": "moltenvk", "driver": "patched MoltenVK"},
                ),
            ):
                resolution = MODULE.backend_resolution(backend)
        self.assertEqual(
            resolution["guest_artifacts"]["venus_driver"]["path"], str(driver)
        )
        self.assertEqual(resolution["guest_artifacts"]["venus_icd"]["path"], str(icd))

    def test_dxmt_explicit_state_is_separate_from_existing_dxvk_state(self):
        base = Path("/tmp/limen-game")
        backend = MODULE.resolve_backend("dxmt")
        self.assertEqual(
            MODULE.state_directory(base, backend, True, "a" * 64),
            base / "dxmt-aaaaaaaaaaaaaaaa",
        )

    def test_launch_config_declares_the_resolved_backend(self):
        content = MODULE.shell_launch_config(
            Path("Game/Game.exe"), "480", ["--windowed"], MODULE.resolve_backend("dxmt")
        )
        self.assertIn("LIMEN_GAME_BACKEND=dxmt", content)
        self.assertIn("LIMEN_GAME_EXE=Game/Game.exe", content)
        self.assertNotIn("LIMEN_GAME_ROOT", content)

    def test_games_in_the_store_run_in_place_from_one_shared_folder(self):
        with tempfile.TemporaryDirectory() as temporary:
            store = Path(temporary).resolve() / "Limen Test Games"
            exe = store / "spelunky-classic/extracted/Spelunky.exe"
            exe.parent.mkdir(parents=True)
            exe.write_bytes(b"MZ")
            share = MODULE.resolve_game_share(None, False, exe, store)
            self.assertEqual(share.path, store)
            self.assertEqual(share.name, "Limen-Test-Games")
            self.assertEqual(share.vmm_argument(), f"Limen-Test-Games={store}")
            self.assertIsNone(MODULE.resolve_game_share(None, True, exe, store))
            outside = Path(temporary).resolve() / "Other/Game.exe"
            outside.parent.mkdir()
            outside.write_bytes(b"MZ")
            self.assertIsNone(MODULE.resolve_game_share(None, False, outside, store))
            with self.assertRaises(SystemExit):
                MODULE.resolve_game_share(store, False, outside, store)
            content = MODULE.shell_launch_config(
                exe.relative_to(store), "480", [], MODULE.resolve_backend(None), share
            )
            self.assertIn("LIMEN_GAME_ROOT=/mnt/mac/Shared/Limen-Test-Games\n", content)
            self.assertIn("LIMEN_GAME_EXE=spelunky-classic/extracted/Spelunky.exe", content)

    def test_shared_game_identity_differs_while_copy_identity_is_unchanged(self):
        backend = MODULE.resolve_backend("dxvk-kosmickrisp")
        copied = self.configuration(backend)
        self.assertNotIn("game_source", copied)
        shared = dict(copied, game_source={"mode": "shared-folder", "path": "/s", "name": "s"})
        self.assertNotEqual(
            MODULE.configuration_hash(copied), MODULE.configuration_hash(shared)
        )

    def test_zink_artifact_matches_the_builder_pin(self):
        # The baseline build (runtime/zink-guest) installs its Mesa version's
        # libgallium; the stable variant builds elsewhere with its own version.
        builder = (MODULE.ROOT / "scripts/build-zink-guest").read_text()
        self.assertIn("/libgallium-$mesa_version.so", builder)
        version = MODULE.ZINK_GALLIUM.removeprefix("libgallium-").removesuffix(".so")
        self.assertIn(f"\nmesa_version={version}\n", builder)

    def test_default_graphics_cache_preserves_existing_identity(self):
        backend = MODULE.resolve_backend("dxvk-moltenvk")
        baseline = self.configuration(backend)
        explicit = self.configuration(backend, graphics_cache_mode="driver-default")
        self.assertEqual(baseline, explicit)

    def test_graphics_cache_controls_change_launch_identity(self):
        backend = MODULE.resolve_backend("dxvk-moltenvk")
        identities = {
            MODULE.configuration_hash(self.configuration(backend, graphics_cache_mode=mode))
            for mode in ("driver-default", "disabled", "ephemeral-bounded")
        }
        self.assertEqual(len(identities), 3)

    def test_default_graphics_cache_does_not_require_a_new_guest(self):
        with mock.patch.object(MODULE.subprocess, "run") as run:
            MODULE.check_graphics_cache_support("driver-default")
        run.assert_not_called()

    def test_old_guest_rejects_requested_graphics_cache_control(self):
        old_init = SimpleNamespace(returncode=0, stdout="older init")
        with mock.patch.object(MODULE.subprocess, "run", return_value=old_init):
            with self.assertRaises(SystemExit):
                MODULE.check_graphics_cache_support("ephemeral-bounded")

    def test_guest_with_cache_contract_accepts_requested_control(self):
        new_init = SimpleNamespace(
            returncode=0,
            stdout="LIMEN_GRAPHICS_CACHE:ephemeral-bounded:size_mib=256",
        )
        with mock.patch.object(MODULE.subprocess, "run", return_value=new_init):
            MODULE.check_graphics_cache_support("ephemeral-bounded")

    def test_runtime_init_runs_shared_games_from_their_mount(self):
        init = (MODULE.ROOT / "guest/runtime/limen-runtime-init").read_text()
        self.assertIn('workload="${LIMEN_GAME_ROOT:-/opt/limen/game/files}/', init)
        self.assertIn('mount -t virtiofs "$tag" "/mnt/mac/$tag"', init)

    def test_game_launch_keeps_control_available_for_renderer_failure_shutdown(self):
        source = MODULE.Path(MODULE.__file__).read_text()
        self.assertIn("limen.control=1", source)
        self.assertIn("limen.runtime_control=1", source)
        self.assertIn('"--keep-control-session"', source)

    def test_interaction_readiness_wait_is_bounded_and_marker_driven(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "guest.log"
            path.write_text("before\nLIMEN_PROTON_LAUNCH:/game.exe\nafter\n")
            self.assertTrue(MODULE.wait_for_log_marker(path, "LIMEN_PROTON_LAUNCH:", 0))
            self.assertFalse(MODULE.wait_for_log_marker(path, "missing-marker", 0))

    def test_kosmickrisp_lane_is_explicit_and_never_aliases_moltenvk(self):
        backend = MODULE.resolve_backend("dxvk-kosmickrisp")
        self.assertEqual(backend.graphics_profile, "dxvk-kosmickrisp")
        self.assertEqual(backend.host_vulkan_lane, "kosmickrisp")
        self.assertEqual(backend.transport, "Venus")
        self.assertEqual(backend.host_driver, "KosmicKrisp")

    def test_wined3d_lane_uses_virgl_angle_not_vulkan_translation(self):
        backend = MODULE.resolve_backend("wined3d-gl")
        self.assertEqual(backend.graphics_profile, "wined3d-gl")
        self.assertEqual(backend.transport, "VirGL")
        self.assertEqual(backend.host_driver, "ANGLE Metal")
        self.assertEqual(backend.translator, "WineD3D OpenGL")

    def test_wine_vkd3d_lane_is_explicit_and_not_vkd3d_proton(self):
        backend = MODULE.resolve_backend("wine-vkd3d-kosmickrisp")
        self.assertEqual(backend.graphics_profile, "wine-vkd3d-kosmickrisp")
        self.assertEqual(backend.api_path, "wine-vkd3d")
        self.assertEqual(backend.host_vulkan_lane, "kosmickrisp")
        self.assertEqual(backend.requirements.api_families, ("d3d12",))

    def test_wine_vkd3d_resolution_records_builtin_wine_artifacts(self):
        backend = MODULE.resolve_backend("wine-vkd3d-kosmickrisp")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            venus = root / "venus"
            proton = root / "proton"
            (venus / "lib").mkdir(parents=True)
            (venus / "icd.d").mkdir()
            (venus / "build.lock").write_text("mesa_revision=test\n")
            (proton / "files/lib/wine/aarch64-windows").mkdir(parents=True)
            (proton / "build.lock").write_text("wine_revision=test\n")
            with (
                mock.patch.object(MODULE, "VENUS_RUNTIME", venus),
                mock.patch.object(MODULE, "PROTON_RUNTIME", proton),
                mock.patch.object(
                    MODULE,
                    "file_identity",
                    side_effect=lambda path: {"path": str(path), "sha256": "test"},
                ),
                mock.patch.object(
                    MODULE,
                    "host_vulkan_identity",
                    return_value={"lane": "kosmickrisp", "driver": "KosmicKrisp"},
                ),
            ):
                resolution = MODULE.backend_resolution(backend)
        self.assertEqual(resolution["translator_id"], "wine-vkd3d")
        self.assertIn("wine_d3d12", resolution["guest_artifacts"])
        self.assertIn("wine_d3d12core", resolution["guest_artifacts"])
        self.assertIn("wine_dxgi", resolution["guest_artifacts"])

    def test_every_explicit_backend_has_isolated_state(self):
        base = Path("/tmp/limen-game")
        for name, backend in MODULE.GAME_BACKENDS.items():
            with self.subTest(backend=name):
                self.assertEqual(
                    MODULE.state_directory(base, backend, True, "c" * 64),
                    base / f"{name}-cccccccccccccccc",
                )

    def test_explicit_state_requires_a_resolved_configuration_identity(self):
        with self.assertRaisesRegex(ValueError, "requires an identity"):
            MODULE.state_directory(
                Path("/tmp/limen-game"), MODULE.resolve_backend("dxmt"), True
            )

    def test_only_the_unchanged_no_flag_invocation_keeps_legacy_state(self):
        default = SimpleNamespace(
            backend=None,
            api_path=None,
            transport=None,
            host_target=None,
            appid="480",
            game_args=[],
            memory_mib=8192,
            cpus=4,
            drawable_count=3,
            display_width=1280,
            display_height=720,
            retina_scale="retina",
            fullscreen=False,
            display_refresh_hz=60,
            display_resize_policy="follow-window",
            fex_cache_mode="disabled",
            graphics_debug=False,
            presentation_stall_seconds=None,
            disk_size_gb=None,
        )
        self.assertTrue(MODULE.uses_legacy_default_state(default))
        default.drawable_count = 2
        self.assertFalse(MODULE.uses_legacy_default_state(default))
        default.drawable_count = 3
        default.game_args = ["--windowed"]
        self.assertFalse(MODULE.uses_legacy_default_state(default))

    def test_configuration_hash_is_stable_for_equivalent_effective_options(self):
        backend = MODULE.resolve_backend("dxvk-moltenvk")
        first = MODULE.configuration_hash(self.configuration(backend))
        second = MODULE.configuration_hash(self.configuration(backend))
        self.assertEqual(first, second)

    def test_configuration_hash_changes_for_execution_options_and_artifact_identity(self):
        backend = MODULE.resolve_backend("dxvk-moltenvk")
        baseline = self.configuration(backend)
        changed_drawables = self.configuration(backend, drawable_count=2)
        changed_memory = self.configuration(backend, memory_mib=12288)
        changed_display = self.configuration(backend, display_width=1920)
        changed_fex_cache = self.configuration(backend, fex_cache_mode="ephemeral-bounded")
        changed_stall_timeout = self.configuration(backend, presentation_stall_seconds=45)
        changed_args = self.configuration(backend, game_args=["--borderless"])
        changed_artifact = self.configuration(backend)
        changed_artifact["backend_resolution"]["host_artifacts"]["vmm"]["sha256"] = "c" * 64

        baseline_hash = MODULE.configuration_hash(baseline)
        self.assertNotEqual(baseline_hash, MODULE.configuration_hash(changed_drawables))
        self.assertNotEqual(baseline_hash, MODULE.configuration_hash(changed_memory))
        self.assertNotEqual(baseline_hash, MODULE.configuration_hash(changed_display))
        self.assertNotEqual(baseline_hash, MODULE.configuration_hash(changed_fex_cache))
        self.assertNotEqual(baseline_hash, MODULE.configuration_hash(changed_stall_timeout))
        self.assertNotEqual(baseline_hash, MODULE.configuration_hash(changed_args))
        self.assertNotEqual(baseline_hash, MODULE.configuration_hash(changed_artifact))

    def test_existing_state_requires_the_exact_configuration_identity(self):
        backend = MODULE.resolve_backend("dxvk-moltenvk")
        executable = Path("/tmp/Game.exe")
        state = Path("/tmp/limen-game")
        configuration_id = "a" * 64
        matching = {
            "source_exe": str(executable),
            "launcher_backend": backend.name,
            "configuration_hash": configuration_id,
        }
        MODULE.verify_existing_state_identity(
            matching, executable, backend, configuration_id, state
        )
        with self.assertRaisesRegex(SystemExit, "no resolved configuration identity"):
            MODULE.verify_existing_state_identity(
                {key: value for key, value in matching.items() if key != "configuration_hash"},
                executable,
                backend,
                configuration_id,
                state,
            )
        with self.assertRaisesRegex(SystemExit, "belongs to resolved configuration"):
            MODULE.verify_existing_state_identity(
                {**matching, "configuration_hash": "b" * 64},
                executable,
                backend,
                configuration_id,
                state,
            )

    def test_backend_resolution_records_exact_graphics_profile_and_host_lane(self):
        backend = MODULE.resolve_backend("dxvk-kosmickrisp")
        with (
            mock.patch.object(
                MODULE,
                "file_identity",
                side_effect=lambda path: {"path": str(path), "sha256": "test"},
            ),
            mock.patch.object(
                MODULE,
                "host_vulkan_identity",
                return_value={"lane": "kosmickrisp", "driver": "KosmicKrisp"},
            ),
        ):
            resolution = MODULE.backend_resolution(backend)
        self.assertEqual(resolution["graphics_profile"], "dxvk-kosmickrisp")
        self.assertEqual(resolution["host_vulkan_lane"]["lane"], "kosmickrisp")


if __name__ == "__main__":
    unittest.main()
