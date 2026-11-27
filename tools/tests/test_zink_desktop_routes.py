"""CPU regression for GL routing across a Zink/Venus desktop boundary."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from tools.tests import test_desktop_game_profiles as desktop_fixtures


ROOT = Path(__file__).resolve().parents[2]
PROFILE = ROOT / "guest/runtime/graphics-profile-env"


class ZinkDesktopRouteTests(unittest.TestCase):
    def test_helper_inheritance_respects_explicit_policy_state(self):
        self.assert_zink(self.run_profile(LIMEN_API_OPENGL_STATE="inherited"))
        for state in ("unsupported", "unavailable", "selected"):
            with self.subTest(state=state):
                result = self.run_profile(LIMEN_API_OPENGL_STATE=state)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn("reason=no-policy-for-helper-opengl", result.stderr)
                self.assertNotIn("LIMEN_ZINK_COMPONENT", result.stderr)

    def test_launcher_recovers_desktop_before_classifying_game(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            fixtures = desktop_fixtures.DesktopGameProfileTests()
            proton = root / "proton"
            proton.mkdir()
            (proton / "proton").write_text(
                'import os,sys\n'
                'if sys.argv[1] == "runinprefix": print(os.environ["LIMEN_GRAPHICS_PROFILE"])\n'
            )
            profile = root / "profile"
            profile.write_text(
                "limen_install_dxmt_prefix() { :; }\n"
                "limen_install_d3d_routes() { :; }\n"
            )
            watch = root / "watch"
            watch.write_text("import os,sys\nos.execvp(sys.argv[1], sys.argv[1:])\n")
            cmdline = root / "cmdline"
            cmdline.write_text(
                "limen.vulkan_lane=kosmickrisp "
                "limen.desktop_profile=opengl-zink-kosmickrisp "
                "limen.api_profile_d3d11=dxvk-kosmickrisp\n"
            )
            helper = root / "proton-run"
            helper.write_text(
                fixtures.launcher_source(root)
                .replace("/opt/limen/proton", str(proton))
                .replace("/usr/local/bin/proton-loader-watch", str(watch))
                .replace("/usr/local/lib/limen/graphics-profile-env", str(profile))
                .replace("/proc/cmdline", str(cmdline))
                .replace("/mnt/mac/Shared/LimenSettings/graphics-routes.env", str(root / "routes"))
                .replace("/mnt/mac/Shared/LimenSettings/graphics-title-routes.json", str(root / "titles"))
            )
            program = root / "game.exe"
            program.touch()
            for api in ("auto", "d3d11"):
                with self.subTest(api=api):
                    result = subprocess.run(
                        ["sh", str(helper), str(program)],
                        env={
                            "PATH": fixtures.fixture_path(root),
                            "HOME": temporary,
                            "LIMEN_GAME_API": api,
                            "STEAM_COMPAT_DATA_PATH": str(root / "prefix"),
                            "STEAM_COMPAT_CLIENT_INSTALL_PATH": str(root / "steam"),
                        },
                        text=True, capture_output=True, check=False,
                    )
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip(), "composed")

    def run_profile(self, profile="composed", desktop="opengl-zink-kosmickrisp",
                    boot="", artifacts=True, **overrides):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            zink = root / "zink"
            zink.mkdir()
            if artifacts:
                (zink / "artifacts.sha256").write_text("fixture integrity checked elsewhere\n")
            cmdline = root / "cmdline"
            cmdline.write_text(boot + "\n")
            source = root / "profile"
            source.write_text(PROFILE.read_text()
                              .replace("/proc/cmdline", str(cmdline))
                              .replace("/opt/limen/zink", str(zink)))
            env = dict(PATH=os.environ["PATH"],
                       LIMEN_GRAPHICS_PROFILE=profile,
                       LIMEN_VULKAN_LANE="kosmickrisp",
                       LIMEN_API_D3D11_PROFILE="dxvk-kosmickrisp",
                       LIMEN_API_D3D12_PROFILE="vkd3d-proton",
                       LIMEN_PROCESS_APIS="d3d11",
                       LIMEN_STEAM_TOOL_ROOT=str(root / "unused-tools"))
            if desktop is not None:
                env["LIMEN_DESKTOP_PROFILE"] = desktop
            env.update(overrides)
            # These tests exercise routing, not the existing artifact-pin check.
            # No driver, Vulkan loader, Wine process or real runtime is loaded.
            script = '''set -eu
sha256sum() { return 0; }
. "$1"
printf 'GL=%s\nSOFTWARE=%s\nICD=%s\n' "${GALLIUM_DRIVER:-unset}" "${LIBGL_ALWAYS_SOFTWARE:-unset}" "${VK_DRIVER_FILES:-unset}"
'''
            return subprocess.run(["sh", "-c", script, "zink-route", str(source)],
                                  env=env, text=True, capture_output=True, check=False)

    def assert_zink(self, result):
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("GL=zink\n", result.stdout)
        self.assertIn("SOFTWARE=unset\n", result.stdout)
        self.assertIn("ICD=/usr/share/vulkan/icd.d/virtio_icd.json\n", result.stdout)

    def test_absent_helper_gl_inherits_explicit_zink_desktop(self):
        self.assert_zink(self.run_profile())

    def test_explicit_zink_route_uses_venus_and_clears_inherited_software(self):
        self.assert_zink(self.run_profile(
            LIMEN_API_OPENGL_PROFILE="wined3d-zink-kosmickrisp",
            LIBGL_ALWAYS_SOFTWARE="true", GALLIUM_DRIVER="llvmpipe",
            VK_DRIVER_FILES="/usr/share/vulkan/icd.d/lvp_icd.json"))

    def test_explicit_empty_gl_route_is_not_resurrected_from_desktop(self):
        result = self.run_profile(LIMEN_API_OPENGL_PROFILE="")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertNotIn("LIMEN_ZINK_COMPONENT:", result.stdout)

    def test_single_legacy_gl_routes_are_rejected_on_both_zink_desktops(self):
        for desktop in ("opengl-zink-kosmickrisp", "opengl-zink-moltenvk"):
            for profile in ("wined3d-gl", "opengl-virgl", "virgl-cgl"):
                with self.subTest(desktop=desktop, profile=profile):
                    result = self.run_profile(profile=profile, desktop=desktop)
                    self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                    self.assertIn("classic-virgl-export-unavailable-on-zink-desktop", result.stderr)
                    self.assertNotIn("LIMEN_ZINK_COMPONENT:", result.stdout)

    def test_composed_legacy_gl_is_rejected_before_wine_starts(self):
        for profile in ("wined3d-gl", "opengl-virgl", "virgl-cgl"):
            with self.subTest(profile=profile):
                result = self.run_profile(LIMEN_API_OPENGL_PROFILE=profile)
                self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                self.assertIn("classic-virgl-export-unavailable-on-zink-desktop", result.stderr)

    def test_wined3d_api_cannot_override_zink_with_legacy_gl(self):
        result = self.run_profile(LIMEN_API_D3D9_PROFILE="wined3d-gl",
                                  LIMEN_PROCESS_APIS="d3d9",
                                  LIMEN_API_OPENGL_PROFILE="wined3d-zink-kosmickrisp")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("classic-virgl-export-unavailable-on-zink-desktop", result.stderr)

    def test_steam_sanitized_environment_recovers_boot_desktop(self):
        boot = "limen.desktop_profile=opengl-zink-kosmickrisp"
        self.assert_zink(self.run_profile(desktop=None, boot=boot))
        result = self.run_profile(profile="wined3d-gl", desktop=None, boot=boot)
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("classic-virgl-export-unavailable-on-zink-desktop", result.stderr)

    def test_explicit_legacy_desktop_keeps_manual_virgl_choice(self):
        for profile in ("wined3d-gl", "opengl-virgl"):
            with self.subTest(profile=profile):
                result = self.run_profile(profile=profile, desktop="opengl-virgl")
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("GL=virgl\n", result.stdout)
                self.assertNotIn("LIMEN_ZINK_COMPONENT:", result.stdout)

    def test_explicit_software_diagnostic_is_not_automatic_fallback(self):
        result = self.run_profile(LIMEN_API_OPENGL_PROFILE="opengl-software")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("GL=llvmpipe\n", result.stdout)
        self.assertIn("SOFTWARE=true\n", result.stdout)

    def test_missing_zink_artifacts_fail_without_legacy_or_cpu_fallback(self):
        result = self.run_profile(artifacts=False)
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("zink-artifact-provenance", result.stderr)
        self.assertNotIn("GL=virgl", result.stdout)
        self.assertNotIn("GL=llvmpipe", result.stdout)


if __name__ == "__main__":
    unittest.main()
