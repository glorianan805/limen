"""A kernel accepting a modular/disabled memory feature must never be packaged."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class KernelMemoryTests(unittest.TestCase):
    def test_rejects_modules_zswap_and_disabled_psi(self):
        source = (ROOT / 'tools/linux-kernel-builder/build.sh').read_text()
        features = source.split("memory_features='", 1)[1].split("'", 1)[0].split()
        guard = source.split(' olddefconfig\n', 1)[1].split('\nmake -C ', 1)[0]
        with tempfile.TemporaryDirectory() as directory:
            config = Path(directory) / '.config'
            good = ''.join(f'CONFIG_{name}=y\n' for name in features)
            controllers = ['INPUT_EVDEV', 'INPUT_JOYDEV', 'INPUT_MISC', 'INPUT_UINPUT']
            good += ''.join(f'CONFIG_{name}=y\n' for name in controllers)
            good += '# CONFIG_ZSWAP is not set\n# CONFIG_PSI_DEFAULT_DISABLED is not set\n'
            for feature in [None, *features, *controllers, 'ZSWAP', 'PSI_DEFAULT_DISABLED']:
                with self.subTest(feature=feature):
                    value = good
                    if feature in ('ZSWAP', 'PSI_DEFAULT_DISABLED'):
                        value = value.replace(f'# CONFIG_{feature} is not set', f'CONFIG_{feature}=y')
                    elif feature:
                        value = value.replace(f'CONFIG_{feature}=y', f'CONFIG_{feature}=m')
                    config.write_text(value)
                    result = subprocess.run(['sh'], input=f"set -eu\nbuild_dir='{directory}'\n"
                                            f"memory_features='{' '.join(features)}'\n{guard}",
                                            text=True, capture_output=True)
                    self.assertEqual(result.returncode == 0, feature is None, result.stderr)


if __name__ == '__main__':
    unittest.main()
