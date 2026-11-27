"""ADR 0006: one launch composes every per-API route without a fallback."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from pathlib import Path
import os
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
ENV_SCRIPT = ROOT / "guest/runtime/graphics-profile-env"


def compose(apis="", diagnostic=False, descendant=False, **selected):
    env = {
        "LIMEN_PROCESS_APIS": apis,
        "PATH": os.environ["PATH"],
        "LIMEN_GRAPHICS_PROFILE": "composed",
        "LIMEN_VULKAN_LANE": "kosmickrisp",
        "LIMEN_VULKAN_LANE_QUALIFIED": "1",
    }
    env.update({f"LIMEN_API_{key.upper()}_PROFILE": value for key, value in selected.items()})
    if diagnostic:
        env['LIMEN_DXMT_DIAGNOSTIC'] = '1'
    # Host test machines lack the guest Zink tree; its provenance check is
    # covered by test_desktop_game_profiles.
    source = ENV_SCRIPT.read_text().replace(
        "limen_select_zink() {", "limen_select_zink() {\n    return 0")
    with tempfile.NamedTemporaryFile("w", suffix=".sh", delete=False) as handle:
        handle.write(source)
    script = (f'. "{handle.name}" || exit $?; '
              'printf "lane=%s\\n%s\\n" "$VN_LIMEN_HOST_LANE" "$WINEDLLOVERRIDES"')
    if descendant:
        script = f'. "{handle.name}" || exit $?; /bin/sh -c \'/bin/sh -c "/usr/bin/env"\''
    result = subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True)
    os.unlink(handle.name)
    return result.returncode, result.stdout.strip().splitlines(), result.stderr


def dll_modes(overrides: str) -> dict:
    modes = {}
    for group in overrides.split(";"):
        names, mode = group.split("=")
        for name in names.split(","):
            modes[name] = mode
    return modes


class ComposedRouteTests(unittest.TestCase):
    def test_explicit_empty_known_api_is_rejected_before_any_default(self):
        for api in ('d3d8', 'd3d9', 'd3d10', 'd3d11', 'd3d12', 'vulkan', 'opengl'):
            with self.subTest(api=api):
                status, _, err = compose(apis=api, **{api: ''})
                self.assertEqual(status, 2, err)
                self.assertIn('reason=no-policy-for-api:' + api, err)

    def test_unknown_api_keeps_blocked_dll_routes_disabled_in_descendants(self):
        denied = dict.fromkeys(('d3d8', 'd3d9', 'd3d10', 'd3d11', 'd3d12', 'opengl'), '')
        status, out, err = compose(descendant=True, **denied)
        self.assertEqual(status, 0, err)
        for api in ('D3D10', 'D3D11', 'D3D12'):
            self.assertIn('LIMEN_' + api + '_ROUTE=C:\\windows\\limen\\disabled', out)
        overrides = next(line.split('=', 1)[1] for line in out if line.startswith('WINEDLLOVERRIDES='))
        modes = dll_modes(overrides)
        for dll in ('d3d8', 'd3d9', 'd3d10', 'd3d10_1', 'd3d10core',
                    'd3d11', 'd3d12', 'd3d12core', 'opengl32'):
            self.assertEqual(modes[dll], '', dll)

    def test_d3d8_dependency_does_not_reenable_explicitly_blocked_d3d9(self):
        status, _, err = compose(apis='d3d8', d3d8='dxvk-kosmickrisp', d3d9='')
        self.assertEqual(status, 2, err)
        self.assertIn('d3d8-needs-disabled-d3d9', err)

    def test_both_software_d3d12_translators_own_their_dxgi(self):
        for profile, mode in (("wine-vkd3d-lavapipe", "b"), ("vkd3d-proton-lavapipe", "n")):
            status, out, err = compose(apis="d3d12", d3d11="dxmt", d3d12=profile)
            self.assertEqual(status, 0, err)
            self.assertTrue(any(":vulkan=lavapipe:" in line for line in err.splitlines()))
            modes = dll_modes(out[-1])
            self.assertEqual((modes["dxgi"], modes["d3d12"]), ("n,b", mode))
            if mode == "b":
                self.assertTrue(any("wine-d3d12-cpu-adapter-needs-software-gl" in line for line in err.splitlines()))

    def test_unshipped_gfxstream_never_runs_as_venus(self):
        for translator in ("wine-vkd3d", "vkd3d-proton"):
            status, _, err = compose(apis="d3d12", d3d12=translator+"-gfxstream-kosmickrisp")
            self.assertEqual(status, 2)
            self.assertIn("no-Venus-fallback", err)

    def test_pinned_vkd3d_route_owns_dxgi_and_host_lane(self):
        status, out, err = compose(apis="d3d12", d3d11="dxmt", d3d12="vkd3d-proton-moltenvk")
        self.assertEqual(status, 0, err)
        self.assertIn("lane=moltenvk", out)
        modes = dll_modes(out[-1])
        self.assertEqual((modes["d3d11"], modes["dxgi"], modes["d3d12"]), ("n,b", "n,b", "n"))
        self.assertIn(":d3d11=dxmt:", err)

    def test_neptune_does_not_replace_an_imported_d3d9_lane(self):
        status, out, err = compose(apis="d3d9\nd3d11", diagnostic=True, d3d9="dxvk-moltenvk", d3d11="dxmt")
        self.assertEqual(status, 0, err)
        self.assertIn("lane=moltenvk", out)
        self.assertFalse(any("d3d9:host-lane=moltenvk->" in line for line in err.splitlines()))

    def test_software_d3d_route_is_named_as_lavapipe(self):
        status, out, err = compose(apis="d3d9", d3d9="vulkan-software", d3d11="dxvk-kosmickrisp")
        self.assertEqual(status, 0, err)
        self.assertTrue(any(":vulkan=lavapipe:" in line for line in err.splitlines()))
        self.assertEqual(dll_modes(out[-1])["d3d9"], "n")

    def test_hardware_software_conflicts_are_explicit_and_neptune_is_neutral(self):
        for d3d11, expected in [('dxvk-kosmickrisp', 'venus-kosmickrisp'), ('dxmt', 'lavapipe')]:
            status, out, err = compose(apis='d3d9\nd3d11', diagnostic=True, d3d9='vulkan-software', d3d11=d3d11)
            self.assertEqual(status, 0, err)
            self.assertTrue(any(f':vulkan={expected}:' in line for line in err.splitlines()))
            if d3d11 != 'dxmt':
                self.assertTrue(any('d3d9:vulkan-device=lavapipe->kosmickrisp' in line for line in err.splitlines()))

    def test_legacy_apis_follow_their_own_lane(self):
        for api, dll in (("d3d8", "d3d8"), ("d3d9", "d3d9"), ("d3d10", "d3d10core")):
            with self.subTest(api=api):
                status, out, err = compose(apis=api, d3d11="dxmt", **{api: "dxvk-moltenvk"})
                self.assertEqual(status, 0, err)
                self.assertIn("lane=moltenvk", out)
                self.assertEqual(dll_modes(out[-1])[dll], "n,b" if api == "d3d10" else "n")
                if api == "d3d10":
                    self.assertNotIn("d3d11=dxmt->", err)

    def test_conflicting_imported_lanes_are_reported(self):
        status, out, err = compose(apis="d3d9\nd3d11", d3d9="dxvk-moltenvk", d3d11="dxvk-kosmickrisp")
        self.assertEqual(status, 0, err)
        self.assertIn("lane=kosmickrisp", out)
        self.assertTrue(any("LIMEN_GRAPHICS_ROUTE_ADJUSTED:d3d9:host-lane=moltenvk->kosmickrisp" in line for line in err.splitlines()))

    def test_dxvk_session_routes_every_d3d_version_and_d3d12(self):
        status, out, err = compose(d3d11="dxvk-kosmickrisp")
        self.assertEqual(status, 0, err)
        self.assertIn("LIMEN_GRAPHICS_ROUTES:d3d9=dxvk:d3d10=dxvk:d3d11=dxvk-kosmickrisp"
                      ":d3d12=vkd3d-proton:opengl=none:vulkan=venus-kosmickrisp:d3d8=dxvk", err)
        modes = dll_modes(out[-1])
        for dll in ("d3d9", "d3d10core", "d3d11", "dxgi", "d3d12", "d3d12core"):
            self.assertEqual(modes[dll], "n,b" if dll in ("dxgi", "d3d11", "d3d10core") else "n", dll)
        self.assertEqual(modes["d3d8"], "n")

    def test_explicit_wined3d_d3d9_keeps_dxvk_for_d3d11(self):
        status, out, err = compose(d3d11="dxvk-kosmickrisp", d3d9="wined3d-zink-kosmickrisp")
        self.assertEqual(status, 0, err)
        modes = dll_modes(out[-1])
        self.assertEqual(modes["d3d9"], "b")
        self.assertEqual(modes["d3d11"], "n,b")

    def test_dxmt_keeps_d3d10_enabled(self):
        status, out, err = compose(d3d11="dxmt")
        self.assertEqual(status, 0, err)
        modes = dll_modes(out[-1])
        for dll in ('dxgi', 'd3d11', 'd3d10core', 'd3d10', 'd3d10_1'):
            self.assertEqual(modes[dll], 'n,b')
        self.assertNotIn('LIMEN_GRAPHICS_ROUTE_DISABLED:d3d10', err)
        self.assertIn(':d3d10=dxvk:d3d11=dxmt:', err)

    def test_d3d10_selection_is_independent_of_parent_imports(self):
        for apis in ('', 'd3d9', 'd3d10', 'd3d11', 'd3d10\nd3d11', 'd3d12'):
            for route, family in (('dxvk-moltenvk', 'dxvk'), ('wined3d-gl', 'wined3d')):
                with self.subTest(apis=apis, route=route):
                    status, out, err = compose(apis=apis, descendant=True, d3d11='dxmt', d3d10=route)
                    self.assertEqual(status, 0, err)
                    self.assertIn('LIMEN_D3D10_ROUTE=C:\\windows\\limen\\'+family, out)
                    self.assertIn('LIMEN_D3D11_ROUTE=C:\\windows\\limen\\dxmt', out)
                    self.assertNotIn('d3d11=dxmt->', err)

    def test_grandchild_inherits_choices_without_a_process_decision(self):
        status, out, err = compose(apis='d3d11', descendant=True, d3d11='dxmt')
        self.assertEqual(status, 0, err)
        self.assertIn('LIMEN_D3D10_ROUTE=C:\\windows\\limen\\dxvk', out)
        self.assertIn('LIMEN_D3D11_ROUTE=C:\\windows\\limen\\dxmt', out)
        self.assertFalse(any(line.startswith('LIMEN_PROCESS_ROUTE=') for line in out))

    def test_legacy_defaults_do_not_follow_d3d11(self):
        for d3d11 in ('dxmt', 'wined3d-gl', 'dxvk-moltenvk'):
            status, out, err = compose(d3d11=d3d11)
            self.assertEqual(status, 0, err)
            self.assertIn('LIMEN_GRAPHICS_ROUTES:d3d9=dxvk:d3d10=dxvk:', err)

    def test_d3d12_does_not_rewrite_d3d11_selection(self):
        status, out, err = compose(apis='d3d12', descendant=True, d3d11='dxmt')
        self.assertEqual(status, 0, err)
        self.assertIn('LIMEN_D3D12_ROUTE=C:\\windows\\limen\\dxvk', out)
        self.assertIn('LIMEN_D3D11_ROUTE=C:\\windows\\limen\\dxmt', out)

    def test_wine_vkd3d_has_a_separate_dxgi_route(self):
        status, out, err = compose(apis='d3d12', descendant=True, d3d11='dxmt', d3d12='wine-vkd3d-kosmickrisp')
        self.assertEqual(status, 0, err)
        self.assertIn('LIMEN_D3D12_ROUTE=C:\\windows\\limen\\wined3d', out)

    def test_d3d12_is_no_longer_disabled_by_a_different_d3d11_choice(self):
        status, out, err = compose(d3d11='dxmt', d3d12='wine-vkd3d-kosmickrisp')
        self.assertEqual(status, 0, err)
        self.assertIn(':d3d12=wine-vkd3d-kosmickrisp:', err)
        self.assertNotIn('LIMEN_GRAPHICS_ROUTE_DISABLED', err)

    def test_process_gets_its_own_host_driver_lane(self):
        # Session desktop on KosmicKrisp; D3D11 on MoltenVK; OpenGL on Zink/KK.
        selected = {"d3d11": "dxvk-moltenvk", "opengl": "wined3d-zink-kosmickrisp"}
        for apis, lane in [("d3d11", "moltenvk"), ("opengl", "kosmickrisp"),
                           ("d3d12", "moltenvk"), ("", "moltenvk")]:
            with self.subTest(apis=apis):
                status, out, err = compose(apis=apis, **selected)
                self.assertEqual(status, 0, err)
                self.assertIn(f"lane={lane}", out)

    def test_vulkan_program_follows_the_vulkan_choice_only(self):
        # The desktop runs on KosmicKrisp in compose().
        cases = [
            # No Vulkan choice: the desktop's driver, not D3D11's MoltenVK.
            ({"d3d11": "dxvk-moltenvk"}, "vulkan", "kosmickrisp"),
            ({"d3d11": "dxvk-kosmickrisp", "vulkan": "venus-moltenvk"}, "vulkan", "moltenvk"),
            ({"d3d11": "dxmt", "vulkan": "venus-moltenvk"}, "vulkan", "moltenvk"),
            # A renderer argument outranks an incidental opengl32 import.
            ({"opengl": "wined3d-zink-kosmickrisp", "vulkan": "venus-moltenvk"},
             "opengl\nvulkan", "moltenvk"),
            # A D3D11 program keeps D3D11's driver whatever Vulkan says.
            ({"d3d11": "dxvk-kosmickrisp", "vulkan": "venus-moltenvk"}, "d3d11", "kosmickrisp"),
        ]
        for selected, apis, lane in cases:
            with self.subTest(selected=selected, apis=apis):
                status, out, err = compose(apis=apis, **selected)
                self.assertEqual(status, 0, err)
                self.assertIn(f"lane={lane}", out)

    def test_declared_vulkan_launch_names_its_host_driver(self):
        source = ENV_SCRIPT.read_text()
        env = {"PATH": os.environ["PATH"], "LIMEN_GRAPHICS_PROFILE": "venus-moltenvk"}
        with tempfile.NamedTemporaryFile("w", suffix=".sh", delete=False) as handle:
            handle.write(source)
        result = subprocess.run(
            ["sh", "-c", f'. "{handle.name}" || exit $?; echo "$VN_LIMEN_HOST_LANE $VK_DRIVER_FILES"'],
            env=env, capture_output=True, text=True)
        os.unlink(handle.name)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.split()[-2:],
                         ["moltenvk", "/usr/share/vulkan/icd.d/virtio_icd.json"])


if __name__ == "__main__":
    unittest.main()
