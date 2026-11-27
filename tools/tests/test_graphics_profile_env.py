import os
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from tools.guest_test_env import protect_guest_tests

protect_guest_tests()


ROOT = Path(__file__).resolve().parents[2]
PROFILE_ENV = ROOT / "guest/runtime/graphics-profile-env"


def run_profile(
    lane: str, qualified: str, profile: str = "vkd3d-moltenvk-candidate"
) -> subprocess.CompletedProcess[str]:
    script = f"""
set -eu
LIMEN_GRAPHICS_PROFILE={profile}
LIMEN_VULKAN_LANE={lane}
LIMEN_VULKAN_LANE_QUALIFIED={qualified}
export LIMEN_GRAPHICS_PROFILE LIMEN_VULKAN_LANE LIMEN_VULKAN_LANE_QUALIFIED
. {PROFILE_ENV}
printf 'VK_DRIVER_FILES=%s\n' "$VK_DRIVER_FILES"
printf 'WINEDLLOVERRIDES=%s\n' "${{WINEDLLOVERRIDES-}}"
printf 'VN_LIMEN_HOST_LANE=%s\n' "${{VN_LIMEN_HOST_LANE-}}"
"""
    return subprocess.run(
        ("/bin/sh", "-c", script),
        text=True,
        capture_output=True,
        check=False,
        env={"PATH": os.environ.get("PATH", "/usr/bin:/bin")},
    )


class GraphicsProfileEnvironmentTests(unittest.TestCase):
    def test_composed_launch_without_any_configured_lane_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / 'cmdline').write_text('console=ttyAMA0\n')
            source = root / 'profile'
            source.write_text(PROFILE_ENV.read_text().replace('/proc/cmdline', str(root / 'cmdline')))
            result = subprocess.run(['sh', '-c', '. "$1"', 'profile-test', str(source)],
                env=dict(PATH=os.environ['PATH'], LIMEN_GRAPHICS_PROFILE='composed'),
                capture_output=True, text=True)
            self.assertEqual(result.returncode, 2)
            self.assertIn('actual=none:reason=configured-vulkan-lane-missing-or-invalid', result.stderr)
            self.assertNotIn('LIMEN_GRAPHICS_ROUTES:', result.stderr)

    def test_managed_configs_reach_descendants_of_every_profile_family(self):
        profiles = ('dxvk-kosmickrisp', 'dxvk-moltenvk', 'composed', 'dxmt',
                    'venus-kosmickrisp', 'vkd3d-proton-kosmickrisp',
                    'wine-vkd3d-kosmickrisp', 'vulkan-software', 'wined3d-llvmpipe')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            config = root / '.config/limen/titles/230410'
            config.mkdir(parents=True)
            dxvk = config / "dxvk config's.conf"
            dxvk.touch()
            (config / 'graphics.json').write_text(json.dumps(dict(
                schema_version=1, dxvk_config_file=dxvk.name, vkd3d_config='dxr')))
            for profile in profiles:
                for explicit in (False, True):
                    with self.subTest(profile=profile, explicit=explicit):
                        env = dict(PATH=os.environ['PATH'], HOME=str(root), SteamAppId='230410',
                                   LIMEN_STEAM_TOOL_ROOT=str(ROOT / 'guest/runtime'),
                                   LIMEN_GRAPHICS_PROFILE=profile, LIMEN_VULKAN_LANE='kosmickrisp')
                        if explicit:
                            env.update(DXVK_CONFIG_FILE='/chosen/user.conf', VKD3D_CONFIG='')
                        result = subprocess.run(
                            ['sh', '-c', '. "$1" || exit $?; /bin/sh -c /usr/bin/env',
                             'config-test', str(PROFILE_ENV)], env=env, cwd=root,
                            text=True, capture_output=True)
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertIn('DXVK_CONFIG_FILE=' + ('/chosen/user.conf' if explicit else str(dxvk.resolve())), result.stdout)
                        self.assertIn('VKD3D_CONFIG=' + ('' if explicit else 'dxr') + '\n', result.stdout)

    def test_title_config_replay_identity_and_anonymous_appid_fallback(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for appid, value in (('230410', 'dxr'), ('480', 'do-not-inherit')):
                config = root / '.config/limen/titles' / appid
                config.mkdir(parents=True)
                (config / 'graphics.json').write_text(json.dumps(dict(schema_version=1, vkd3d_config=value)))
            env = dict(PATH=os.environ['PATH'], HOME=str(root),
                       LIMEN_STEAM_TOOL_ROOT=str(ROOT / 'guest/runtime'),
                       LIMEN_GRAPHICS_PROFILE='dxvk-kosmickrisp', LIMEN_VULKAN_LANE='kosmickrisp')
            for setup, extra, expected in (
                    ('shader_replay=1; steam_title_id=230410;', dict(SteamAppId='7', STEAM_COMPAT_APP_ID='230410'), 'dxr'),
                    ("steam_title_id='';", dict(SteamAppId='480'), 'unset')):
                result = subprocess.run(
                    ['sh', '-c', setup + ' . "$1" || exit $?; printf "CONFIG=%s\\n" "${VKD3D_CONFIG-unset}"',
                     'config-test', str(PROFILE_ENV)], env=dict(env, **extra), text=True, capture_output=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('CONFIG=' + expected, result.stdout)

    def test_bad_managed_config_fails_before_graphics_selection(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            config = root / '.config/limen/titles/230410'
            config.mkdir(parents=True)
            (config / 'graphics.json').write_text(json.dumps(dict(schema_version=1, dxvk_config_file='missing')))
            result = subprocess.run(
                ['sh', '-c', '. "$1"', 'config-test', str(PROFILE_ENV)],
                env=dict(PATH=os.environ['PATH'], HOME=str(root), SteamAppId='230410',
                         LIMEN_STEAM_TOOL_ROOT=str(ROOT / 'guest/runtime'),
                         LIMEN_GRAPHICS_PROFILE='dxvk-kosmickrisp', LIMEN_VULKAN_LANE='kosmickrisp'),
                text=True, capture_output=True)
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn('managed DXVK config is not a readable regular file:', result.stderr)
            self.assertNotIn('LIMEN_GRAPHICS_PROFILE:dxvk', result.stdout)

    def test_zink_desktop_rejects_saved_classic_gl_on_every_process_route(self):
        for profile in ('composed', 'dxmt', 'dxvk-kosmickrisp', 'dxvk-moltenvk',
                        'vkd3d-proton-kosmickrisp', 'wine-vkd3d-kosmickrisp',
                        'venus-kosmickrisp', 'vulkan-software', 'wined3d-llvmpipe'):
            for apis in ('', 'd3d11', 'd3d12'):
                for gl in ('wined3d-gl', 'opengl-virgl', 'virgl-cgl'):
                    with self.subTest(profile=profile, apis=apis, gl=gl):
                        result = subprocess.run(
                            ['sh', '-c', '. "$1"; status=$?; echo "status=$status"; exit "$status"',
                             'profile-test', str(PROFILE_ENV)],
                            env=dict(PATH=os.environ['PATH'], LIMEN_GRAPHICS_PROFILE=profile,
                                     LIMEN_DESKTOP_PROFILE='opengl-zink-kosmickrisp',
                                     LIMEN_VULKAN_LANE='kosmickrisp', LIMEN_PROCESS_APIS=apis,
                                     LIMEN_API_OPENGL_PROFILE=gl),
                            text=True, capture_output=True)
                        self.assertEqual(result.returncode, 2, result.stderr)
                        self.assertIn('classic-virgl-export-unavailable-on-zink-desktop', result.stderr)
                        self.assertNotIn('LIMEN_GRAPHICS_ROUTES:', result.stderr)

    def test_direct_profiles_on_zink_desktop_install_helpers_and_keep_their_vulkan_device(self):
        profiles = {
            'dxvk-moltenvk': ('moltenvk', 'virtio'),
            'dxvk-kosmickrisp': ('kosmickrisp', 'virtio'),
            'venus-moltenvk': ('moltenvk', 'virtio'),
            'venus-kosmickrisp': ('kosmickrisp', 'virtio'),
            'vkd3d-proton-moltenvk': ('moltenvk', 'virtio'),
            'vkd3d-proton-kosmickrisp': ('kosmickrisp', 'virtio'),
            'wine-vkd3d-moltenvk': ('moltenvk', 'virtio'),
            'wine-vkd3d-kosmickrisp': ('kosmickrisp', 'virtio'),
            'vulkan-software': (None, 'lvp'),
            'vkd3d-proton-lavapipe': (None, 'lvp'),
            'wine-vkd3d-lavapipe': (None, 'lvp'),
        }
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / 'profile'
            # Adapt only the absent guest artifact check. Keep the real loader
            # selections so a no-op guard cannot satisfy the descendant check.
            source.write_text(PROFILE_ENV.read_text().replace(
                'test -r "$zink_root/artifacts.sha256" &&',
                'true &&').replace(
                '(cd / && sha256sum -c "$zink_root/artifacts.sha256")',
                'true'))
            for desktop in ('opengl-zink-moltenvk', 'opengl-zink-kosmickrisp'):
                for profile, (lane, icd) in profiles.items():
                    for saved in (None, 'opengl-zink-moltenvk',
                                  'opengl-zink-kosmickrisp', 'opengl-software'):
                        with self.subTest(desktop=desktop, profile=profile, saved=saved):
                            env = dict(PATH=os.environ['PATH'], HOME=directory,
                                       LIMEN_GRAPHICS_PROFILE=profile,
                                       LIMEN_DESKTOP_PROFILE=desktop,
                                       LIMEN_VULKAN_LANE='kosmickrisp',
                                       MESA_LOADER_DRIVER_OVERRIDE='virtio_gpu',
                                       GALLIUM_DRIVER='virgl',
                                       LD_LIBRARY_PATH='/opt/limen/zink/lib/aarch64-linux-gnu:/fixture/lib')
                            if saved is not None:
                                env['LIMEN_API_OPENGL_PROFILE'] = saved
                            result = subprocess.run(
                                ['sh', '-c', '. "$1" || exit $?; /bin/sh -c /usr/bin/env',
                                 'helper-route', str(source)],
                                env=env, capture_output=True, text=True)
                            self.assertEqual(result.returncode, 0, result.stderr)
                            software_gl = saved == 'opengl-software' or profile == 'wine-vkd3d-lavapipe'
                            expected_gl = 'llvmpipe' if software_gl else 'zink'
                            self.assertIn('GALLIUM_DRIVER=' + expected_gl + '\n', result.stdout)
                            self.assertIn('MESA_LOADER_DRIVER_OVERRIDE=' + expected_gl + '\n', result.stdout)
                            self.assertIn('VK_DRIVER_FILES=/usr/share/vulkan/icd.d/' + icd + '_icd.json\n',
                                          result.stdout)
                            if lane is not None:
                                self.assertIn('VN_LIMEN_HOST_LANE=' + lane + '\n', result.stdout)
                            requested = saved or desktop
                            device = 'none' if software_gl else (lane or 'lavapipe')
                            self.assertIn('LIMEN_GRAPHICS_HELPER_OPENGL:requested=' + requested
                                          + ':actual=' + expected_gl + ':vulkan-device=' + device + ':',
                                          result.stderr)
                            if software_gl:
                                self.assertIn('LD_LIBRARY_PATH=/fixture/lib\n', result.stdout)
                                self.assertNotIn('LIBGL_DRIVERS_PATH=', result.stdout)
                                if requested != 'opengl-software':
                                    self.assertIn('opengl=' + requested + '->llvmpipe:reason='
                                                  'wine-d3d12-cpu-adapter-needs-software-gl', result.stderr)
                            else:
                                requested_device = requested.rsplit('-', 1)[-1]
                                if requested_device != device:
                                    self.assertIn('opengl:vulkan-device=' + requested_device + '->' + device
                                                  + ':reason=direct-profile-one-vulkan-device-per-process',
                                                  result.stderr)
                                else:
                                    self.assertNotIn('direct-profile-one-vulkan-device-per-process', result.stderr)

    def test_direct_profile_cannot_fall_back_to_classic_gl_when_helpers_are_disabled(self):
        for saved, reason in (('', 'no-policy-for-helper-opengl'),
                              ('unknown-gl', 'unsupported-helper-opengl')):
            with self.subTest(saved=saved):
                result = subprocess.run(
                    ['sh', '-c', '. "$1"', 'helper-route', str(PROFILE_ENV)],
                    env=dict(PATH=os.environ['PATH'], LIMEN_GRAPHICS_PROFILE='dxvk-kosmickrisp',
                             LIMEN_DESKTOP_PROFILE='opengl-zink-kosmickrisp',
                             LIMEN_VULKAN_LANE='kosmickrisp', LIMEN_API_OPENGL_PROFILE=saved),
                    capture_output=True, text=True)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(reason, result.stderr)

    def test_zink_desktop_can_start_to_repair_an_incompatible_saved_game_route(self):
        with tempfile.TemporaryDirectory() as directory:
            profile = Path(directory) / 'profile'
            profile.write_text(PROFILE_ENV.read_text().replace(
                'limen_select_zink() {', 'limen_select_zink() {\n    return 0'))
            result = subprocess.run(
                ['sh', '-c', '. "$1"', 'profile-test', str(profile)],
                env=dict(PATH=os.environ['PATH'], LIMEN_GRAPHICS_PROFILE='opengl-zink-kosmickrisp',
                         LIMEN_DESKTOP_PROFILE='opengl-zink-kosmickrisp',
                         LIMEN_VULKAN_LANE='kosmickrisp', LIMEN_API_OPENGL_PROFILE='wined3d-gl'),
                text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_normal_profile_drops_dump_directory_but_explicit_diagnostics_survive(self):
        for extra, expected in (({}, 'unset'), ({'LIMEN_CRASH_DIAGNOSTICS': '1'}, '/dumps'),
                                ({'LIMEN_MSC_CAPTURE_SESSION': 'private'}, '/dumps')):
            with self.subTest(extra=extra):
                result = subprocess.run(
                    ['sh', '-c', '. "$1" || exit $?; printf "%s" "${LIMEN_KK_MSC_DUMP_DIR-unset}"',
                     'profile-test', str(PROFILE_ENV)],
                    env=dict(PATH=os.environ['PATH'], LIMEN_GRAPHICS_PROFILE='dxvk-kosmickrisp',
                             LIMEN_VULKAN_LANE='kosmickrisp', LIMEN_KK_MSC_DUMP_DIR='/dumps', **extra),
                    text=True, capture_output=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.splitlines()[-1], expected)

    def test_bad_dxmt_marker_stops_install_even_in_an_or_list(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            neptune = root / 'neptune'
            modules = neptune / 'aarch64-windows'
            modules.mkdir(parents=True)
            dll = modules / 'nptunix.dll'
            dll.write_bytes(bytes(128))  # hash-valid, but not Wine builtin
            (neptune / 'artifacts.sha256').write_text(hashlib.sha256(dll.read_bytes()).hexdigest()+'  aarch64-windows/nptunix.dll\n')
            prefix = root / 'prefix'
            (prefix / 'pfx/drive_c/windows/system32').mkdir(parents=True)
            script = root / 'profile'
            script.write_text(PROFILE_ENV.read_text().replace('/opt/limen/neptune', str(neptune)))
            result = subprocess.run(['sh', '-c',
                '. "$1"; limen_install_dxmt_prefix || exit $?', 'profile-test', str(script)],
                env=dict(PATH=os.environ['PATH'], LIMEN_GRAPHICS_PROFILE='dxmt',
                         STEAM_COMPAT_DATA_PATH=str(prefix)), capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('actual=none:reason=nptunix-builtin-marker', result.stderr)
            self.assertNotIn('LIMEN_DXMT_PREFIX_READY:', result.stdout)

    def test_native_opengl_proof_does_not_require_direct3d_libraries(self):
        source = (ROOT / "guest/runtime/limen-runtime-init").read_text()
        start = source.index('    if test "$status" = 0 && {')
        end = source.index('    if test "$status" = 0 && test "$d3d12_candidate" = 1;', start)
        script = 'status=0; graphics_profile=wined3d-zink-kosmickrisp; workload_api=$1; proton_log=$2\n'
        script += source[start:end] + '\nexit "$status"\n'
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "proton.log"
            for api, dlls, expected in (
                ("opengl", ("opengl32",), 0),
                ("opengl", ("d3d11", "wined3d", "dxgi"), 125),
                ("d3d11", ("opengl32",), 125),
                ("d3d11", ("d3d11", "wined3d", "dxgi"), 0),
            ):
                for prefix_dir in ("system32", "syswow64"):
                    with self.subTest(api=api, dlls=dlls, prefix_dir=prefix_dir):
                        log.write_text('\n'.join(
                            f'0024:trace:loaddll:build_module Loaded L"C:\\\\windows\\\\{prefix_dir}\\\\{dll}.dll" at 12340000: builtin'
                            for dll in dlls
                        ))
                        result = subprocess.run(("/bin/sh", "-c", script, "proof", api, str(log)),
                                                capture_output=True, text=True, check=False)
                        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)

    def test_candidate_observation_accepts_wine_paths_and_requires_native_pairing(self):
        source = (ROOT / "guest/runtime/limen-runtime-init").read_text()
        start = source.index('    if test "$status" = 0 && test "$d3d12_candidate" = 1; then')
        end = source.index('    if test "$status" = 0 && test "$wine_vkd3d" = 1;', start)
        script = 'status=0; d3d12_candidate=1; proton_log=$1\n' + source[start:end]
        script += '\nexit "$status"\n'
        native = '\n'.join(
            '0024:trace:loaddll:build_module Loaded L"C:\\\\windows\\\\system32\\\\'
            + dll + '.dll" at 00006FFFFB000000: native'
            for dll in ("d3d12", "d3d12core", "dxgi")
        ) + '\n'
        cases = (
            (native, True),
            (native.replace('\\\\', '\\'), True),
            (native.replace('dxgi.dll" at 00006FFFFB000000: native',
                            'dxgi.dll" at 00006FFFFB000000: builtin'), False),
            (native.replace('d3d12core.dll', 'other.dll'), False),
            (native.replace('d3d12.dll', 'faked3d12.dll'), False),
        )
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "proton.log"
            for content, accepted in cases:
                with self.subTest(accepted=accepted, content=content):
                    log.write_text(content)
                    result = subprocess.run(
                        ("/bin/sh", "-c", script, "observation-test", str(log)),
                        capture_output=True, text=True, check=False,
                    )
                    self.assertEqual(result.returncode, 0 if accepted else 125)
                    self.assertIn("LIMEN_VKD3D_CANDIDATE_LOADED:1" if accepted
                                  else "LIMEN_VKD3D_CANDIDATE_NOT_OBSERVED", result.stdout)

    def test_vkd3d_candidate_selects_native_dxgi_and_explicit_vulkan_route(self):
        result = run_profile("moltenvk", "1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(
            "VK_DRIVER_FILES=/usr/share/vulkan/icd.d/virtio_icd.json",
            result.stdout,
        )
        self.assertIn("WINEDLLOVERRIDES=dxgi=n\n", result.stdout)

    def test_vkd3d_candidate_rejects_unqualified_host_lane(self):
        result = run_profile("moltenvk", "0")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(
            "LIMEN_GRAPHICS_PROFILE_REJECTED:requested="
            "vkd3d-moltenvk-candidate:actual=none:reason=vulkan-lane-unqualified",
            result.stderr,
        )

    def test_vkd3d_candidate_rejects_other_driver_lane(self):
        result = run_profile("kosmickrisp", "1")
        self.assertNotEqual(result.returncode, 0)

    def test_kosmickrisp_candidate_requires_its_qualified_host_lane(self):
        result = run_profile("kosmickrisp", "1", "vkd3d-kosmickrisp-candidate")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("WINEDLLOVERRIDES=dxgi=n\n", result.stdout)
        for lane, qualified in (("moltenvk", "1"), ("kosmickrisp", "0")):
            result = run_profile(lane, qualified, "vkd3d-kosmickrisp-candidate")
            self.assertNotEqual(result.returncode, 0)

    def test_wine_vkd3d_uses_builtin_dlls_on_matching_lane(self):
        result = run_profile("kosmickrisp", "1", "wine-vkd3d-kosmickrisp")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("WINEDLLOVERRIDES=d3d12,d3d12core,dxgi=b", result.stdout)
        self.assertIn(
            "VK_DRIVER_FILES=/usr/share/vulkan/icd.d/virtio_icd.json", result.stdout
        )

    def test_production_vulkan_profiles_choose_context_lane_independent_of_boot(self):
        for profile in ("dxvk", "wine-vkd3d"):
            for lane, boot in (("moltenvk", "kosmickrisp"), ("kosmickrisp", "moltenvk")):
                result = run_profile(boot, "0", f"{profile}-{lane}")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(f"VN_LIMEN_HOST_LANE={lane}\n", result.stdout)


if __name__ == "__main__":
    unittest.main()
