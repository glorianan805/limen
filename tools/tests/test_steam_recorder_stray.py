"""Steam's Fossilize layer must not record into a game's install folder."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import contextlib
import io
from pathlib import Path
import runpy
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
CACHE = runpy.run_path(str(ROOT / 'guest/runtime/limen-shader-cache'))


class SteamRecorderTests(unittest.TestCase):
    def test_removing_the_dump_path_disables_steams_layer(self):
        env = {'STEAM_FOSSILIZE_DUMP_PATH': '/steam/shadercache/1/fozpipelinesv6/steamapprun',
               'ENABLE_VK_LAYER_VALVE_steam_fossilize_1': '1',
               'VK_INSTANCE_LAYERS': 'VK_LAYER_fossilize:VK_LAYER_other'}
        CACHE['clear_device_capture'](env)
        self.assertNotIn('STEAM_FOSSILIZE_DUMP_PATH', env)
        self.assertNotIn('ENABLE_VK_LAYER_VALVE_steam_fossilize_1', env)
        self.assertEqual(env['DISABLE_VK_LAYER_VALVE_steam_fossilize_1'], '1')
        self.assertEqual(env['VK_INSTANCE_LAYERS'], 'VK_LAYER_other')

    def test_only_fossilize_leftovers_in_the_install_folder_are_removed(self):
        with tempfile.TemporaryDirectory() as directory:
            install = Path(directory) / 'steamapps/common/Game'
            install.mkdir(parents=True)
            keep = ['game.exe', 'fossilize.foz', 'fossilize.e5d0a436b577430b.foz',
                    'notes.fossilize.e5d0a436b577430b.1.foz']
            for name in keep + ['fossilize.e5d0a436b577430b.1.foz', 'fossilize.a3daa50f65671207.21.foz']:
                (install / name).write_bytes(b'x')
            bucket = install / 'fossilize.eb3c3503f5dca012'
            bucket.mkdir()
            for name in ('bucket.json', 'TOUCH', 'fossilize.c1b35c48fd73d02d.19.foz'):
                (bucket / name).write_bytes(b'x')
            mixed = install / 'fossilize.0000000000000000'
            mixed.mkdir()
            (mixed / 'save.dat').write_bytes(b'x')
            with contextlib.redirect_stderr(io.StringIO()) as output:
                removed = CACHE['remove_stray_steam_recordings'](
                    {'STEAM_COMPAT_INSTALL_PATH': str(install)})
            self.assertEqual(removed, 5)
            self.assertIn('LIMEN_SHADER_STRAY_RECORDINGS_REMOVED:5', output.getvalue())
            self.assertEqual(sorted(p.name for p in install.iterdir()),
                             sorted(keep + ['fossilize.0000000000000000']))
            self.assertTrue((mixed / 'save.dat').exists())

    def test_cleanup_ignores_paths_outside_a_steam_library(self):
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory) / 'Downloads'
            folder.mkdir()
            (folder / 'fossilize.e5d0a436b577430b.1.foz').write_bytes(b'x')
            self.assertEqual(CACHE['remove_stray_steam_recordings'](
                {'STEAM_COMPAT_INSTALL_PATH': str(folder)}), 0)
            self.assertEqual(CACHE['remove_stray_steam_recordings']({}), 0)


if __name__ == '__main__':
    unittest.main()
