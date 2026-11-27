"""Launch-only frame limiter: explicit player choices and desktop isolation."""
from pathlib import Path
import json
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / 'tools/vk-frame-limiter'


class FrameLimiterTests(unittest.TestCase):
    def run_policy(self, limit='60', inherited=None, installed=True, through_proton=False):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in ('VkLayer_LIMEN_frame_limiter.json', 'libVkLayer_LIMEN_frame_limiter.so'):
                if installed:
                    (root / name).touch()
            helper = root / 'frame-rate-env'
            helper.write_text((SOURCE / 'frame-rate-env').read_text().replace(
                '/opt/limen/frame-limiter', directory))
            env = dict(PATH='/usr/bin:/bin', LIMEN_FRAME_RATE_LIMIT=limit,
                       steam_driver_probe='0', shader_replay='0')
            env.update(inherited or {})
            body = '. "$1"'
            if through_proton:
                source = (ROOT / 'guest/runtime/proton-run').read_text()
                body = '# Settings > Frame rate.' + source.split('# Settings > Frame rate.', 1)[1].split(
                    '\nunset LIMEN_FRAME_RATE_LIMIT\n', 1)[0]
                body = body.replace('/opt/limen/frame-limiter', directory)
                body += '\nunset LIMEN_FRAME_RATE_LIMIT'
            run = subprocess.run(['sh', '-eu', '-c',
                                  'route_notice() { printf "%s\\n" "$*" >&2; }; ' + body + '; env',
                                  'test', str(helper)], env=env, text=True, capture_output=True)
            self.assertEqual(run.returncode, 0, run.stderr)
            result = dict(line.split('=', 1) for line in run.stdout.splitlines())
            # Return only the injected directory's existence, not its temp name.
            if result.get('VK_ADD_IMPLICIT_LAYER_PATH', '').startswith(directory):
                result['VK_ADD_IMPLICIT_LAYER_PATH'] = '<limen>' + result['VK_ADD_IMPLICIT_LAYER_PATH'][len(directory):]
            return result, run.stderr

    def test_positive_setting_enables_only_game_children(self):
        for limit in ('60', '120', '480'):
            env, log = self.run_policy(limit, {'VK_ADD_IMPLICIT_LAYER_PATH': '/player/layers'})
            self.assertEqual(env['LIMEN_VK_FRAME_RATE'], limit)
            self.assertEqual(env['LIMEN_FRAME_LIMITER_ENABLE'], '1')
            self.assertEqual(env['VK_ADD_IMPLICIT_LAYER_PATH'], '<limen>:/player/layers')
            self.assertEqual(env['VKD3D_FRAME_RATE'], limit)
            self.assertNotIn('LIMEN_FRAME_RATE_LIMIT', env)
            self.assertNotIn('MESA_VK_WSI_PRESENT_MODE', env)
            self.assertIn(f'value={limit}:vulkan={limit}:vkd3d={limit}', log)

    def test_unlimited_and_invalid_do_not_inject_layer(self):
        for limit in ('0', '', '-1', '60;exit 1', 'unknown', '481', '999999999999999999999999'):
            env, log = self.run_policy(limit)
            self.assertNotIn('VK_ADD_IMPLICIT_LAYER_PATH', env)
            self.assertNotIn('LIMEN_FRAME_LIMITER_ENABLE', env)
            self.assertNotIn('VKD3D_FRAME_RATE', env)
            self.assertIn('value=0:vulkan=off', log)

    def test_player_layer_limit_and_translator_limit_win(self):
        env, log = self.run_policy(inherited={'LIMEN_VK_FRAME_RATE': '30', 'VKD3D_FRAME_RATE': '45'})
        self.assertEqual(env['LIMEN_VK_FRAME_RATE'], '30')
        self.assertEqual(env['VKD3D_FRAME_RATE'], '45')
        self.assertIn('vulkan=30:vkd3d=player', log)
        for value in ('0', '', 'invalid', '1001'):
            env, _ = self.run_policy(inherited={'LIMEN_VK_FRAME_RATE': value})
            self.assertNotIn('LIMEN_FRAME_LIMITER_ENABLE', env)
            self.assertNotIn('VK_ADD_IMPLICIT_LAYER_PATH', env)
        env, log = self.run_policy(inherited={'LIMEN_FRAME_LIMITER_DISABLE': '1'})
        self.assertNotIn('LIMEN_FRAME_LIMITER_ENABLE', env)
        self.assertIn('vulkan=player-disabled', log)

    def test_external_cross_api_limiter_suppresses_all_defaults(self):
        for override in ({'MANGOHUD_FPS_LIMIT': '30'}, {'MANGOHUD_FPS_LIMIT': '0'},
                         {'STRANGLE_FPS': '45'}, {'MANGOHUD_CONFIG': 'no_display,fps_limit=30'},
                         {'MANGOHUD_CONFIG': 'fps_limit=0,no_display'}):
            env, log = self.run_policy(inherited=override)
            self.assertNotIn('LIMEN_FRAME_LIMITER_ENABLE', env)
            self.assertNotIn('VKD3D_FRAME_RATE', env)
            self.assertIn('value=player:source=', log)

    def test_missing_refresh_payload_keeps_directx_and_reports_missing_layer(self):
        env, log = self.run_policy(installed=False)
        self.assertNotIn('LIMEN_FRAME_LIMITER_ENABLE', env)
        self.assertEqual(env['VKD3D_FRAME_RATE'], '60')
        self.assertIn('vulkan=unavailable', log)

    def test_proton_launch_block_consumes_the_same_policy(self):
        for limit in ('0', '60'):
            env, log = self.run_policy(limit, through_proton=True)
            self.assertEqual(env.get('LIMEN_FRAME_LIMITER_ENABLE'), '1' if limit == '60' else None)
            self.assertIn(f'value={limit}', log)
        env, log = self.run_policy(inherited={'LIMEN_VK_FRAME_RATE': '30', 'VKD3D_FRAME_RATE': '0'},
                                   through_proton=True)
        self.assertEqual(env['LIMEN_VK_FRAME_RATE'], '30')
        self.assertEqual(env['VKD3D_FRAME_RATE'], '0')
        self.assertIn('vulkan=30:vkd3d=player', log)

    def test_refresh_and_signed_component_carry_the_complete_payload(self):
        import audit_refresh_closure
        root = '/opt/limen/frame-limiter'
        self.assertTrue(audit_refresh_closure.carried(root, audit_refresh_closure.allowlist()))
        builder = (ROOT / 'scripts/build-runtime-guest').read_text()
        component = builder.split('write_component frame-limiter 1', 1)[1].split('write_component memory-guard', 1)[0]
        for name in ('libVkLayer_LIMEN_frame_limiter.so', 'VkLayer_LIMEN_frame_limiter.json',
                     'frame-rate-env', 'LICENSE-MIT', 'Vulkan-Headers.copyright',
                     'toolchain.lock', 'build.lock', 'artifacts.sha256'):
            self.assertIn(root + '/' + name, component)
        self.assertIn('sh "$project_dir/tools/vk-frame-limiter/build.sh"', builder)
        self.assertNotIn('/usr/share/vulkan/implicit_layer.d', builder)

    def test_proton_driver_queries_and_shader_replays_do_not_enable_layer(self):
        for key in ('steam_driver_probe', 'shader_replay'):
            env, _ = self.run_policy(inherited={key: '1'}, through_proton=True)
            self.assertNotIn('VK_ADD_IMPLICIT_LAYER_PATH', env)
            self.assertNotIn('LIMEN_FRAME_LIMITER_ENABLE', env)
            self.assertNotIn('VKD3D_FRAME_RATE', env)
            self.assertNotIn('LIMEN_FRAME_RATE_LIMIT', env)

    def test_manifest_requires_game_enable_and_has_no_global_registration(self):
        layer = json.loads((SOURCE / 'VkLayer_LIMEN_frame_limiter.json').read_text())['layer']
        self.assertEqual(layer['enable_environment'], {'LIMEN_FRAME_LIMITER_ENABLE': '1'})
        self.assertEqual(layer['library_path'], './libVkLayer_LIMEN_frame_limiter.so')
        for name in ('limen-labwc-session', 'limen-desktop-session', 'limen-steam'):
            source = (ROOT / 'guest/runtime' / name).read_text()
            self.assertNotIn('LIMEN_FRAME_LIMITER_ENABLE', source)
            self.assertNotIn('VK_ADD_IMPLICIT_LAYER_PATH', source)


if __name__ == '__main__':
    unittest.main()
