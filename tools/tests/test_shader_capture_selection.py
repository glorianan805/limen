"""Native selection/reservation controls; no Wine, Vulkan loader or VM."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class CaptureImageSelectionTests(unittest.TestCase):
    def test_helpers_cannot_fill_slots_before_game_and_render_children(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary).resolve()
            install = base / 'Grand Theft Auto IV'
            install.mkdir()
            devices = base / 'devices'
            devices.mkdir(mode=0o700)
            source = base / 'select.c'
            source.write_text('''#include "msc_capture_launch.h"
int main(int argc, char **argv) {
    if (argc != 3) return 2;
    FILE *maps = fopen(argv[1], "r");
    if (!maps) return 3;
    int selected = limen_capture_mapped_image(maps, argv[2]);
    fclose(maps);
    printf("%u\\n", selected ? limen_capture_reserve() : 0);
    return 0;
}
''')
            compiler = shutil.which('cc')
            self.assertIsNotNone(compiler)
            binary = base / 'select'
            built = subprocess.run([compiler, '-D_XOPEN_SOURCE=700', '-D_DARWIN_C_SOURCE', '-std=c11', '-Wall', '-Wextra',
                            '-Werror', '-I', str(ROOT / 'tools'), str(source), '-o', str(binary)],
                           capture_output=True, text=True)
            self.assertEqual(built.returncode, 0, built.stderr)
            env = dict(os.environ, LIMEN_FOSSILIZE_CAPTURE_MODE='application',
                       LIMEN_MSC_CAPTURE_SESSION='capture-' + 'a' * 32,
                       LIMEN_FOSSILIZE_CAPTURE_APPID='12210',
                       LIMEN_FOSSILIZE_CAPTURE_LANE='kosmickrisp',
                       LIMEN_FOSSILIZE_CAPTURE_DIR=str(devices))
            (devices / 'launch.control').write_text(
                'limen-capture-v1\ncapture-' + 'a' * 32 + '\n12210\nkosmickrisp\n8\n536870912\n')
            (devices / 'launch.control').chmod(0o600)
            maps = base / 'maps'

            def selected(path, *, raw=None):
                if raw is None:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.touch()
                    escaped = str(path).replace(' ', r'\040')
                    # Real Wine maps include anonymous and bracketed entries
                    # before the PE main image; these must not end selection.
                    raw = ('00010000-00012000 r--p 00000000 00:01 123 /opt/wine/l_intl.nls\n'
                           '00020000-00022000 ---p 00000000 00:00 0 \n'
                           '00022000-00420000 rw-p 00000000 00:00 0\n'
                           '00420000-00450000 rw-p 00000000 00:00 0 [heap]\n'
                           f'140000000-140001000 r--p 00000000 00:01 123 {escaped}\n')
                maps.write_text(raw)
                run = subprocess.run([str(binary), str(maps), str(install)],
                                     env=env, capture_output=True, text=True, check=True)
                return int(run.stdout)

            helpers = ('explorer.exe', 'services.exe', 'winedevice.exe', 'plugplay.exe',
                       'rpcss.exe', 'tabtip.exe', 'xalia.exe', 'Launcher.exe',
                       'PlayGTAIV.exe', 'SocialClubHelper.exe', 'Rockstar Launcher.exe',
                       'CrashReportClient.exe', 'UnrealCEFSubProcess.exe', 'wineboot.exe')
            for _ in range(2):
                for name in helpers:
                    self.assertEqual(selected(install / name), 0, name)
            self.assertEqual(list(devices.glob('.reserve-*')), [])
            self.assertEqual(selected(base / 'Rockstar/Launcher.exe'), 0)
            self.assertEqual(selected(base / 'Grand Theft Auto IV-other/Game.exe'), 0)
            self.assertEqual(selected(install / 'GTAIV.exe'), 1)
            self.assertEqual(selected(install / 'bin/Renderer.exe'), 2)
            self.assertEqual(selected(install / 'not-an-image.dll'), 0)
            self.assertEqual(selected(install / 'missing.exe', raw='bad maps\n'), 0)
            outside = base / 'OtherGame.exe'
            outside.touch()
            (install / 'LinkedGame.exe').symlink_to(outside)
            self.assertEqual(selected(install / 'LinkedGame.exe'), 0)
            # Eight completed devices remain the total launch reservation bound.
            for slot in range(3, 9):
                self.assertEqual(selected(install / 'GTAIV.exe'), slot)
            self.assertEqual(selected(install / 'GTAIV.exe'), 0)


if __name__ == '__main__':
    unittest.main()
