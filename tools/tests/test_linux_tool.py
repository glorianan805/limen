"""Limen's in-container tool for Linux versions applies per-app choices."""
from pathlib import Path
import os
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / 'guest/runtime/limen-linux-run'
SETTINGS = '/mnt/mac/Shared/LimenSettings/linux-title-compilation.txt'


class LinuxToolTests(unittest.TestCase):
    def run_tool(self, settings, appid, inherited=None, arch='aarch64'):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'settings.txt'
            script = Path(directory) / 'limen-linux-run'
            if settings is not None:
                path.write_text(settings)
            text = SCRIPT.read_text()
            self.assertIn(SETTINGS, text)
            helper_root = Path(directory) / 'limiter'
            helper_root.mkdir()
            for file in ('VkLayer_LIMEN_frame_limiter.json', 'libVkLayer_LIMEN_frame_limiter.so'):
                (helper_root / file).touch()
            helper = (ROOT / 'tools/vk-frame-limiter/frame-rate-env').read_text()
            (helper_root / 'frame-rate-env').write_text(helper.replace('/opt/limen/frame-limiter', str(helper_root)))
            self.assertIn('uname -m 2>/dev/null', text)
            text = text.replace('uname -m 2>/dev/null', 'printf ' + arch)
            script.write_text(text.replace(SETTINGS, str(path)).replace('/opt/limen/frame-limiter', str(helper_root)))
            env = {'PATH': '/usr/bin:/bin', 'SteamAppId': appid, **(inherited or {})}
            result = subprocess.run(['/bin/sh', str(script), 'waitforexitandrun', '/usr/bin/env'],
                                    env=env, capture_output=True, text=True, check=True)
            return dict(line.split('=', 1) for line in result.stdout.splitlines()), result.stderr

    def test_app_lines_replace_defaults_and_the_desktop_choice(self):
        env, log = self.run_tool(
            'default LIMEN_COLD_DRAW_MODE=skip-until-ready\n'
            'default LIMEN_COLD_DRAW_WAIT_MS=10\n'
            '440 LIMEN_COLD_DRAW_MODE=off\n'
            '570 LIMEN_COLD_DRAW_MODE=bounded\n', '440', {'LIMEN_COLD_DRAW_MODE': 'off-from-desktop'})
        self.assertEqual(env['LIMEN_COLD_DRAW_MODE'], 'off')
        self.assertEqual(env['LIMEN_COLD_DRAW_WAIT_MS'], '10')
        self.assertIn('app_id=440:cold_draws=off', log)
        env, _ = self.run_tool('default LIMEN_COLD_DRAW_MODE=skip-until-ready\n', '730',
                               {'LIMEN_COLD_DRAW_MODE': 'off'})
        self.assertEqual(env['LIMEN_COLD_DRAW_MODE'], 'skip-until-ready')

    def test_unknown_keys_and_unsafe_values_are_ignored(self):
        env, _ = self.run_tool(
            'default LD_PRELOAD=evil\n'
            'default LIMEN_COLD_DRAW_MODE=$(touch_x)\n'
            'default LIMEN_COLD_DRAW_WAIT_MS=10\n', '440')
        self.assertNotIn('LD_PRELOAD', env)
        self.assertNotIn('LIMEN_COLD_DRAW_MODE', env)
        self.assertEqual(env['LIMEN_COLD_DRAW_WAIT_MS'], '10')

    def test_missing_settings_still_start_the_game(self):
        env, log = self.run_tool(None, '440', {'LIMEN_COLD_DRAW_MODE': 'off'})
        self.assertEqual(env['LIMEN_COLD_DRAW_MODE'], 'off')
        self.assertIn('source=none', log)

    def test_native_frame_rate_and_optional_x86_provider_are_distinct(self):
        settings = 'default LIMEN_FRAME_RATE_LIMIT=60\n'
        env, log = self.run_tool(settings, '440', {'LIMEN_VK_FRAME_RATE': '30'})
        self.assertEqual(env['LIMEN_VK_FRAME_RATE'], '30')
        self.assertEqual(env['LIMEN_FRAME_LIMITER_ENABLE'], '1')
        self.assertNotIn('LIMEN_FRAME_RATE_LIMIT', env)
        self.assertIn('value=60:vulkan=30', log)
        env, _ = self.run_tool('default LIMEN_FRAME_RATE_LIMIT=0\n', '440')
        self.assertNotIn('VK_ADD_IMPLICIT_LAYER_PATH', env)
        for arch in ('x86_64', 'i686'):
            env, log = self.run_tool(settings, '440', arch=arch)
            self.assertNotIn('VK_ADD_IMPLICIT_LAYER_PATH', env)
            self.assertNotIn('LIMEN_FRAME_LIMITER_ENABLE', env)
            self.assertIn('vulkan=unsupported-guest-abi', log)

    def test_each_tool_requires_the_container_steam_chose(self):
        required = {'scout': '1070560', 'soldier': '1391110', 'sniper': '1628350'}
        for runtime, appid in required.items():
            folder = ROOT / 'guest/runtime/steam-linux' / ('limen-linux-' + runtime)
            manifest = (folder / 'toolmanifest.vdf').read_text()
            self.assertIn('"require_tool_appid" "' + appid + '"', manifest)
            self.assertIn('"/limen-linux-run %verb%"', manifest)
            self.assertIn('"limen-linux-' + runtime + '"', (folder / 'compatibilitytool.vdf').read_text())
        builder = (ROOT / 'scripts/build-runtime-guest').read_text()
        self.assertIn('for runtime in scout soldier sniper; do', builder)


if __name__ == '__main__':
    unittest.main()
