import ast
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest


MODULE_PATH = Path(__file__).resolve().parents[1] / "graphics_backends.py"
SPEC = importlib.util.spec_from_file_location("graphics_backends_test", MODULE_PATH)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MODULE
SPEC.loader.exec_module(MODULE)


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write_manifest(base: Path, names: list[str]) -> None:
    (base / "artifacts.sha256").write_text(
        "".join(f"{sha256(base / name)}  {name}\n" for name in names)
    )


class HostVulkanLaneTests(unittest.TestCase):
    def test_session_conflicts_include_launch_override(self):
        with self.assertRaisesRegex(ValueError, "conflicting host Vulkan drivers"):
            MODULE.resolve_session_host_vulkan_lane(
                {"d3d12": "wine-vkd3d-kosmickrisp"}, "dxvk-moltenvk"
            )
        self.assertEqual(MODULE.resolve_session_host_vulkan_lane(
            {"d3d12": "wine-vkd3d-kosmickrisp"}, "dxmt"
        ), "kosmickrisp")

    def test_session_rejects_wrong_api_and_unknown_path(self):
        for policies in ({"open-gl": "dxmt"}, {"d3d11": "missing"}):
            with self.assertRaises(ValueError):
                MODULE.resolve_session_host_vulkan_lane(policies, "dxmt")

    def make_moltenvk(self, root: Path) -> None:
        base = root / "build/runtime/moltenvk"
        base.mkdir(parents=True)
        (base / "libMoltenVK.dylib").write_bytes(b"moltenvk")
        (base / "build.inputs").write_text("pinned\n")
        write_manifest(base, ["libMoltenVK.dylib"])

    def make_kosmickrisp(self, root: Path) -> None:
        base = root / "build/runtime/kosmickrisp"
        loader = base / "loader"
        (loader / "lib").mkdir(parents=True)
        (base / "lib").mkdir(parents=True)
        (base / "icd.d").mkdir(parents=True)
        (loader / "lib/libvulkan.1.dylib").write_bytes(b"loader")
        (loader / "build.lock").write_text("pinned-loader\n")
        write_manifest(loader, ["lib/libvulkan.1.dylib"])
        (base / "lib/libvulkan_kosmickrisp.dylib").write_bytes(b"kosmickrisp")
        (base / "lib/libSPIRV-Tools.dylib").write_bytes(b"spirv-tools")
        (base / "build.lock").write_text("pinned-driver\n")
        manifest = base / "icd.d/kosmickrisp_mesa_icd.aarch64.json"
        manifest.write_text(
            json.dumps(
                {
                    "file_format_version": "1.0.1",
                    "ICD": {
                        "api_version": "1.4.0",
                        "library_path": "../lib/libvulkan_kosmickrisp.dylib",
                    },
                }
            )
            + "\n"
        )
        write_manifest(
            base,
            [
                "lib/libvulkan_kosmickrisp.dylib",
                "lib/libSPIRV-Tools.dylib",
                "icd.d/kosmickrisp_mesa_icd.aarch64.json",
            ],
        )

    def test_moltenvk_direct_lane_clears_inherited_icd_selection(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.make_moltenvk(root)
            environment = {
                "DYLD_LIBRARY_PATH": "/opt/homebrew/lib:/existing/lib",
                "VK_DRIVER_FILES": "/tmp/wrong.json",
                "VK_ICD_FILENAMES": "/tmp/legacy.json",
            }
            lane = MODULE.configure_host_vulkan_environment(
                environment, root, "moltenvk"
            )
            self.assertEqual(lane.name, "moltenvk")
            self.assertEqual(environment["MVK_CONFIG_SHADER_COMPRESSION_ALGORITHM"], "3")
            environment["MVK_CONFIG_SHADER_COMPRESSION_ALGORITHM"] = "1"
            MODULE.configure_host_vulkan_environment(environment, root, "moltenvk")
            self.assertEqual(environment["MVK_CONFIG_SHADER_COMPRESSION_ALGORITHM"], "1")
            self.assertNotIn("VK_DRIVER_FILES", environment)
            self.assertNotIn("VK_ICD_FILENAMES", environment)
            self.assertEqual(
                environment["VIRGL_VULKAN_LIBRARY"],
                str((root / lane.library).resolve()),
            )
            self.assertEqual(
                environment["DYLD_LIBRARY_PATH"].split(os.pathsep)[-1],
                "/existing/lib",
            )
            self.assertEqual(
                environment["DYLD_LIBRARY_PATH"].split(os.pathsep)[0],
                str((root / lane.library_directories[0]).resolve()),
            )
            self.assertNotIn("/opt/homebrew/lib", environment["DYLD_LIBRARY_PATH"])

    def test_launchers_keep_formula_dependencies_after_pinned_vulkan(self):
        root = MODULE_PATH.parents[1]
        launchers = [
            root / "tools" / name for name in
            ("run_proton_validation.py", "run_proton_game.py", "run_linux.py")
        ] + [
            root / "scripts" / name for name in
            ("run-guest-capability-probe", "run-wine-vkd3d-smoke")
        ] + sorted((root / "scripts").glob("run-direct-*"))
        for path in launchers:
            with self.subTest(launcher=path.name):
                source = path.read_text()
                self.assertNotIn("/opt/homebrew/lib", source)
                if path.name.startswith("run-direct-"):
                    for line in source.splitlines():
                        if line.startswith("DYLD_LIBRARY_PATH="):
                            entries = line.split('"')[1].split(":")
                            self.assertIn(entries[0], (
                                "$project_dir/build/runtime/moltenvk",
                                "$vulkan_runtime_path",
                            ))
                            self.assertTrue(all(
                                entry.startswith("/opt/homebrew/opt/")
                                for entry in entries if entry.startswith("/opt/homebrew/")
                            ))
                else:
                    self.assertIn("configure_host_vulkan_environment(env,", source)
                    tree = ast.parse(source)
                    for function in (node for node in ast.walk(tree)
                                     if isinstance(node, ast.FunctionDef)):
                        selections = [node.lineno for node in ast.walk(function)
                                      if isinstance(node, ast.Call)
                                      and isinstance(node.func, ast.Name)
                                      and node.func.id == "configure_host_vulkan_environment"]
                        if not selections:
                            continue
                        for node in ast.walk(function):
                            if not isinstance(node, ast.Assign) or node.lineno < min(selections):
                                continue
                            if not any(isinstance(target, ast.Subscript)
                                       and isinstance(target.value, ast.Name)
                                       and target.value.id == "env"
                                       and isinstance(target.slice, ast.Constant)
                                       and target.slice.value == "DYLD_LIBRARY_PATH"
                                       for target in node.targets):
                                continue
                            expression = ast.unparse(node.value)
                            # After lane selection only a pinned DXMT/bundle
                            # directory may be prepended, or the lane-first
                            # inherited list retained by the probe scripts.
                            # The capability probe also accepts an explicitly
                            # hashed ARM64 candidate under owned results.
                            self.assertTrue(
                                expression == "str(host.frameworks)"
                                or "[str(dxmt_library.parent), env['DYLD_LIBRARY_PATH']]" in expression
                                or "[str(CACHE / 'runtime/dxmt/lib'), env['DYLD_LIBRARY_PATH']]" in expression
                                or "dict.fromkeys([*inherited," in expression
                                or (path.name == "run-guest-capability-probe"
                                    and expression == "str(component) + os.pathsep + env.get('DYLD_LIBRARY_PATH', '')"),
                                f"unreviewed post-selection path in {path}: {expression}",
                            )

    def test_kosmickrisp_lane_uses_one_exact_app_local_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.make_kosmickrisp(root)
            environment: dict[str, str] = {}
            lane = MODULE.configure_host_vulkan_environment(
                environment, root, "kosmickrisp"
            )
            self.assertEqual(lane.driver_name, "KosmicKrisp")
            self.assertEqual(environment["MESA_KK_EXPERIMENTAL"], "custom_border")
            self.assertEqual(
                environment["VK_DRIVER_FILES"],
                str((root / lane.manifest).resolve()),
            )
            self.assertNotIn("VK_ICD_FILENAMES", environment)

    def test_kosmickrisp_rejects_manifest_that_points_to_moltenvk(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.make_kosmickrisp(root)
            base = root / "build/runtime/kosmickrisp"
            manifest = base / "icd.d/kosmickrisp_mesa_icd.aarch64.json"
            data = json.loads(manifest.read_text())
            data["ICD"]["library_path"] = "../../moltenvk/libMoltenVK.dylib"
            manifest.write_text(json.dumps(data) + "\n")
            write_manifest(
                base,
                [
                    "lib/libvulkan_kosmickrisp.dylib",
                    "lib/libSPIRV-Tools.dylib",
                    "icd.d/kosmickrisp_mesa_icd.aarch64.json",
                ],
            )
            with self.assertRaisesRegex(RuntimeError, "points at MoltenVK"):
                MODULE.verify_host_vulkan_lane(root, "kosmickrisp")

    def test_checksum_mismatch_fails_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.make_moltenvk(root)
            artifact = root / "build/runtime/moltenvk/libMoltenVK.dylib"
            artifact.write_bytes(b"changed")
            with self.assertRaisesRegex(RuntimeError, "checksum mismatch"):
                MODULE.verify_host_vulkan_lane(root, "moltenvk")


if __name__ == "__main__":
    unittest.main()
