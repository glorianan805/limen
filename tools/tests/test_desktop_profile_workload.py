"""The desktop adapter must keep failure and unsupported stacks visible."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from pathlib import Path
import sys
import unittest
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from desktop_profile_workload import fixture, init_for_profile, workload, startup_errors
from native_profile_workload import (
    collection_target, guest_environment_exports, uses_venus_desktop_control,
)
import subprocess


class DesktopProfileTests(unittest.TestCase):
    def test_scanout_opt_in_allows_the_hardware_cursor(self):
        source = (Path(__file__).resolve().parents[2] / 'guest/runtime/limen-labwc-session').read_text()
        # Execute the actual policy/parser block, without starting a desktop.
        policy = source[source.index('LIMEN_DESKTOP_SCALE=1'):source.index('export LIMEN_DESKTOP_SCALE')]
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            cmdline = root / 'cmdline'
            log = root / 'log'
            for argument, expected in [('', '1/1'), ('limen.labwc_direct_scanout=0', '1/1'),
                                       ('limen.labwc_direct_scanout=1', '0/unset')]:
                with self.subTest(argument=argument):
                    cmdline.write_text(argument)
                    script = policy.replace('/proc/cmdline', str(cmdline)) + (
                        '\nprintf "RESULT:%s/%s" "$WLR_SCENE_DISABLE_DIRECT_SCANOUT" '
                        '"${WLR_NO_HARDWARE_CURSORS-unset}"'
                    )
                    result = subprocess.run(
                        ['/bin/sh', '-eu', '-c', script],
                        env={'PATH': '/usr/bin:/bin', 'log': str(log), 'WLR_NO_HARDWARE_CURSORS': '1'},
                        text=True, capture_output=True, check=True,
                    )
                    self.assertIn('LIMEN_DESKTOP_DIRECT_SCANOUT:', result.stdout)
                    self.assertTrue(result.stdout.endswith('RESULT:' + expected))
            self.assertEqual(log.read_text().count('LIMEN_DESKTOP_DIRECT_SCANOUT:'), 3)

    def test_scroll_fixture_keeps_the_existing_workload(self):
        page = fixture('scroll')

        self.assertEqual(page.count('<p>Firefox scroll control'), 200)
        self.assertIn('scrollBy(0,30)', page)

    def test_damage_fixture_updates_separated_markers_in_one_animation_callback(self):
        page = fixture('damage')

        self.assertIn('upper.style.background=color;', page)
        self.assertIn('lower.style.background=color;', page)
        self.assertIn('requestAnimationFrame(advance)', page)
        self.assertNotIn('scrollBy', page)

    def test_unknown_fixture_is_rejected(self):
        with self.assertRaisesRegex(ValueError, 'unsupported desktop fixture'):
            fixture('unknown')

    def test_vulkan_image_tracing_requires_its_own_guest_switch(self):
        root = Path(__file__).resolve().parents[2]
        session = (root / 'guest/runtime/limen-labwc-session').read_text()
        probe_case = session.split('limen.desktop_probe=1)', 1)[1].split(';;', 1)[0]
        image_case = session.split('limen.desktop_image_trace=1)', 1)[1].split(';;', 1)[0]

        self.assertNotIn('VK_INSTANCE_LAYERS', probe_case)
        self.assertIn('VK_LOADER_DEBUG=driver', probe_case)
        self.assertIn('VK_LAYER_LIMEN_desktop_image', image_case)
        subprocess.run(['/bin/sh', '-n'], input=session, text=True, check=True)

    def test_guest_mode_probe_verifies_each_adopted_mode(self):
        script = workload(30, 2, mode_probe=True)

        self.assertIn('for mode in 1024x768 1280x720', script)
        self.assertIn('wlr-randr --output "$output" --custom-mode "$mode"', script)
        self.assertIn('wait "$mode_pid" || status=1', script)
        self.assertIn('px.*current', script)
        subprocess.run(['/bin/sh', '-n'], input=script, text=True, check=True)

    def test_guest_mode_probe_rejects_a_window_too_short_to_settle(self):
        with self.assertRaisesRegex(ValueError, 'at least 15 seconds'):
            workload(10, 2, mode_probe=True)

    def test_large_mode_probe_uses_the_embedded_failure_dimensions(self):
        script = workload(100, 2, mode_probe=True, large_mode_probe=True)

        self.assertIn('for mode in 2000x1126 3024x1700 2560x1440 1280x720', script)
        self.assertIn('sleep 20', script)
        subprocess.run(['/bin/sh', '-n'], input=script, text=True, check=True)

    def test_large_mode_probe_requires_explicit_modeset_diagnostics(self):
        with self.assertRaisesRegex(ValueError, 'requires the mode probe'):
            workload(100, 2, large_mode_probe=True)

    def test_desktop_collector_observes_the_compositor_by_default(self):
        self.assertEqual(collection_target('desktop', 'build'), 'labwc')

    def test_desktop_collector_can_capture_client_mappings(self):
        self.assertEqual(
            collection_target('desktop', 'build', requested='firefox-esr'),
            'firefox-esr',
        )

    def test_native_cpu_collection_keeps_the_selected_binary(self):
        self.assertEqual(collection_target('cpu', 'sevenzip-x86'), '7za-x86.exe')

    def test_native_collector_rejects_a_path_override(self):
        with self.assertRaisesRegex(ValueError, 'process basename'):
            collection_target('desktop', 'build', requested='/usr/bin/firefox-esr')

    def test_client_zink_override_can_isolate_the_virgl_compositor(self):
        self.assertTrue(uses_venus_desktop_control(
            'desktop', 'virgl-angle', 'firefox', 'venus', client_gl='zink'))

    def test_client_gl_uses_the_session_stack_by_default(self):
        self.assertIn('LIMEN_DESKTOP_CLIENT_GL=session', workload(30, 2))

    def test_client_zink_override_checks_artifacts_before_loading(self):
        script = workload(30, 2, client_gl='zink')

        self.assertIn('LIMEN_DESKTOP_CLIENT_GL=zink', script)
        self.assertIn('sha256sum -c /opt/limen/zink/artifacts.sha256', script)
        self.assertIn('MESA_LOADER_DRIVER_OVERRIDE=zink GALLIUM_DRIVER=zink', script)
        subprocess.run(['/bin/sh', '-n'], input=script, text=True, check=True)

    def test_unknown_client_gl_override_is_rejected(self):
        with self.assertRaisesRegex(ValueError, 'unsupported desktop client GL stack'):
            workload(30, 2, client_gl='unknown')

    def test_native_vulkan_control_can_compare_the_virgl_compositor(self):
        self.assertTrue(uses_venus_desktop_control(
            'desktop', 'virgl-angle', 'vkcube', 'venus'))

    def test_mixed_desktop_control_does_not_relax_other_backend_rules(self):
        controls = (
            ('desktop', 'virgl-angle', 'firefox', 'venus'),
            ('desktop', 'virgl-cgl', 'vkcube', 'venus'),
            ('desktop', 'virgl-angle', 'vkcube', 'gfxstream'),
            ('vkcube', 'virgl-angle', 'vkcube', 'venus'),
        )
        for control in controls:
            with self.subTest(control=control):
                self.assertFalse(uses_venus_desktop_control(*control))

    def test_default_desktop_client_is_firefox(self):
        self.assertIn('LIMEN_DESKTOP_CLIENT=firefox', workload(30, 2))

    def test_vulkan_control_uses_a_native_wayland_surface(self):
        script = workload(30, 2, client='vkcube')

        self.assertIn('LIMEN_DESKTOP_CLIENT=vkcube', script)
        self.assertIn('/usr/bin/vkcube --wsi wayland', script)
        subprocess.run(['/bin/sh', '-n'], input=script, text=True, check=True)

    def test_unknown_desktop_client_is_rejected(self):
        with self.assertRaisesRegex(ValueError, 'unsupported desktop profiling client'):
            workload(30, 2, client='unknown')

    def test_vulkan_control_rejects_firefox_debugger(self):
        with self.assertRaisesRegex(ValueError, 'Firefox diagnostics'):
            workload(30, 2, client='vkcube', firefox_gdb=True)

    def test_vulkan_control_rejects_software_webrender(self):
        with self.assertRaisesRegex(ValueError, 'Firefox diagnostics'):
            workload(30, 2, client='vkcube', firefox_software=True)

    def test_shutdown_wait_observes_guest_control(self):
        text = (Path(__file__).resolve().parents[2] / 'guest/runtime/limen-runtime-init').read_text()
        result = init_for_profile(text)
        self.assertIn('LimenProfileControl/desktop-finished', result)
        self.assertIn('test ! -e /run/limen/control.shutdown || break', result)
        self.assertIn('kill -0 "$desktop_session_pid"', result)
        self.assertEqual(result.count('LIMEN_LINUX_FOOT_STARTED'), 1)
        with self.assertRaises(ValueError):
            init_for_profile(result)

    def test_workload_has_two_phases_and_a_local_fixture(self):
        text = workload(30, 2)
        self.assertIn('for phase in cold warm', text)
        self.assertIn('file:///opt/limen/desktop-probe/scroll.html', text)
        self.assertNotIn('https://', text)
        self.assertIn('echo "$status" > "$control/done-$phase"', text)
        self.assertIn('wait "$app"', text)
        self.assertIn('desktop-finished', text)

    def test_console_frames_and_output_query_cannot_pass_desktop(self):
        with tempfile.TemporaryDirectory() as name:
            directory = Path(name)
            (directory / 'labwc.log').write_text('Failed to create swapchain\nEnabled: yes\n')
            errors = startup_errors(directory, 'presentation completed: path=2d, frame=1')
            self.assertIn('Failed to create swapchain', errors)
            self.assertTrue(any('no compositor presentation' in error for error in errors))
            (directory / 'labwc.log').write_text('renderer initialized\n')
            self.assertEqual(startup_errors(directory, 'presentation completed: path=venus-metal, frame=1'), [])

    def test_a_live_browser_with_a_failed_swapchain_does_not_pass(self):
        with tempfile.TemporaryDirectory() as name:
            directory = Path(name)
            (directory / 'labwc.log').write_text('renderer initialized\n')
            (directory / 'pathway-cold.log').write_text(
                'MESA: error: CreateSwapchainKHR failed with VK_ERROR_OUT_OF_HOST_MEMORY\n')
            errors = startup_errors(directory, 'presentation completed: path=venus-metal, frame=1')
            self.assertIn('cold client: CreateSwapchainKHR failed', errors)

    def test_dmabuf_import_failure_rejects_a_live_desktop(self):
        with tempfile.TemporaryDirectory() as name:
            directory = Path(name)
            (directory / 'labwc.log').write_text(
                'eglCreateImageKHR: createImageFromDmaBufs failed\n'
                '[wlr_compositor] Failed to upload buffer\n')

            errors = startup_errors(
                directory, 'presentation completed: path=venus-metal, frame=1')

            self.assertIn('createImageFromDmaBufs failed', errors)
            self.assertIn('Failed to upload buffer', errors)

    def test_xwayland_control_uses_an_outline_font(self):
        self.assertIn("xterm -fa 'DejaVu Sans Mono' -fs 12", workload(30, 2))

    def test_default_client_frontend_keeps_kopper_enabled(self):
        self.assertIn('export LIBGL_KOPPER_DISABLE=0', workload(30, 2))

    def test_explicit_dri_frontend_disables_only_kopper(self):
        self.assertIn('export LIBGL_KOPPER_DISABLE=1', workload(30, 2, client_egl='dri'))

    def test_unknown_client_frontend_is_rejected(self):
        with self.assertRaises(ValueError):
            workload(30, 2, client_egl='unknown')

    def test_software_webrender_is_explicit_in_the_browser_profile(self):
        text = workload(30, 2, firefox_software=True)
        self.assertIn('user_pref("gfx.webrender.software", true);', text)

    def test_normal_browser_profile_does_not_force_software_webrender(self):
        self.assertIn('user_pref("gfx.webrender.software", false);', workload(30, 2))

    def test_firefox_debugger_is_disabled_in_the_normal_workload(self):
        text = workload(30, 2)
        self.assertIn('LIMEN_DESKTOP_FIREFOX_GDB=0', text)

    def test_firefox_debugger_is_enabled_only_when_requested(self):
        self.assertIn('LIMEN_DESKTOP_FIREFOX_GDB=1', workload(30, 2, True))

    def test_firefox_debugger_records_the_fault_and_library_list(self):
        text = workload(30, 2)
        for command in ('thread apply all bt', 'info sharedlibrary',
                        'info registers', 'x/8i $pc'):
            with self.subTest(command=command):
                self.assertIn('"' + command + '"', text)
        self.assertIn('except gdb.error as error:', text)

    def test_debugger_continues_after_a_normal_sandbox_probe_exit(self):
        text = workload(30, 2, True)
        self.assertIn('while not fault:', text)
        self.assertIn('inferior.pid', text)
        self.assertIn('isinstance(event, gdb.SignalEvent)', text)

    def test_release_protocol_checks_the_loaded_kernel_parameter(self):
        source = (Path(__file__).resolve().parents[2] / 'guest/runtime/limen-runtime-init').read_text()
        text = init_for_profile(source, release_fence=True)
        self.assertIn('/sys/module/virtio_gpu/parameters/limen_scanout_release', text)
        self.assertIn('LIMEN_DESKTOP_RELEASE_PROTOCOL_VERIFIED', text)
        self.assertIn('> /var/log/limen/desktop-release-protocol.log', text)

    def test_normal_desktop_does_not_require_the_experimental_kernel_abi(self):
        source = (Path(__file__).resolve().parents[2] / 'guest/runtime/limen-runtime-init').read_text()
        self.assertNotIn('limen_scanout_release', init_for_profile(source))

    def test_diagnostic_environment_is_installed_before_the_desktop_starts(self):
        source = (Path(__file__).resolve().parents[2] / 'guest/runtime/limen-runtime-init').read_text()
        result = init_for_profile(source, environment=guest_environment_exports(
            ['MESA_VK_WSI_DEBUG=buffer']))
        self.assertTrue(result.startswith('#!/bin/sh\nexport MESA_VK_WSI_DEBUG=buffer\n'))

    def test_invalid_environment_names_are_rejected(self):
        for value in ('=empty', '9INVALID=value', 'BAD-NAME=value', 'not_an_assignment'):
            with self.subTest(value=value):
                with self.assertRaises(ValueError):
                    guest_environment_exports([value])

    def test_environment_values_reach_the_shell_literally(self):
        value = 'literal $PATH; exit 9\nsecond line'
        script = '\n'.join(guest_environment_exports(['DIAGNOSTIC_VALUE=' + value]))
        script += '\nprintf "%s" "$DIAGNOSTIC_VALUE"\n'
        result = subprocess.run(['/bin/sh', '-c', script], check=True,
                                capture_output=True, text=True)
        self.assertEqual(result.stdout, value)


if __name__ == '__main__':
    unittest.main()
