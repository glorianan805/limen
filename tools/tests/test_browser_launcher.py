
try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from pathlib import Path
import json
import os
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class BrowserLauncherTests(unittest.TestCase):
    def test_desktop_transport_and_local_crash_settings_reach_the_browser(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            probe = root / 'probe'
            probe.write_text('#!/bin/sh\nprintf "%s\\n" "$CHROME_HEADLESS" "$BREAKPAD_DUMP_LOCATION" "$@"\n')
            probe.chmod(0o755)
            launcher = root / 'browser'
            launcher.write_text((ROOT/'guest/runtime/limen-browser').read_text().replace('/opt/limen/chromium/chromium', str(probe)))
            for desktop, transport in [('wayland', 'wayland'), ('x11', 'x11')]:
                result = subprocess.check_output(['sh', str(launcher), 'https://example.com'],
                    env=dict(os.environ, HOME=str(root), XDG_CACHE_HOME=str(root/'cache'), XDG_SESSION_TYPE=desktop), text=True)
                lines = result.splitlines()
                self.assertEqual(lines[:2], ['1', str(root/'cache/limen/browser-crashes')])
                self.assertIn('--ozone-platform='+transport, lines)
                self.assertIn('--disable-background-networking', lines)
                self.assertEqual(lines[-1], 'https://example.com')
                self.assertTrue(Path(lines[1]).is_dir())

    def test_links_opened_from_steam_do_not_inherit_steam_libraries(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            probe = root / 'probe'
            probe.write_text('#!/bin/sh\nprintf "%s\\n" "${LD_LIBRARY_PATH-unset}" "${LD_PRELOAD-unset}"\n')
            probe.chmod(0o755)
            launcher = root / 'browser'
            launcher.write_text((ROOT/'guest/runtime/limen-browser').read_text().replace('/opt/limen/chromium/chromium', str(probe)))
            steam = '/home/limen/.local/share/Steam'
            cases = [
                (steam + '/steamrtarm64:/opt/limen/zink/lib/aarch64-linux-gnu',
                 steam + '/ubuntu12_64/gameoverlayrenderer.so', '/opt/limen/zink/lib/aarch64-linux-gnu', 'unset'),
                (steam + '/steamrtarm64', '', 'unset', ''),
            ]
            for library_path, preload, expected_path, expected_preload in cases:
                env = dict(os.environ, HOME=str(root), XDG_CACHE_HOME=str(root/'cache'),
                           LD_LIBRARY_PATH=library_path, LD_PRELOAD=preload)
                lines = subprocess.check_output(['sh', str(launcher)], env=env, text=True).splitlines()
                self.assertEqual(lines, [expected_path, expected_preload])

    def test_metrics_policy_and_url_handlers_use_the_product_launcher(self):
        policy = json.loads((ROOT/'guest/runtime/chromium-policy.json').read_text())
        self.assertFalse(policy['MetricsReportingEnabled'])
        self.assertFalse(policy['UrlKeyedAnonymizedDataCollectionEnabled'])
        self.assertIn('x-scheme-handler/https=limen-browser.desktop', (ROOT/'guest/runtime/mimeapps.list').read_text())
