import tempfile
from pathlib import Path
import unittest

from tools.verify_runtime_kernel import REQUIRED, verify


class RuntimeKernelTests(unittest.TestCase):
    def test_old_and_module_only_zram_configs_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'config'
            for value in ('# CONFIG_ZRAM is not set', 'CONFIG_ZRAM=m'):
                path.write_text('\n'.join('CONFIG_' + name + '=y' for name in REQUIRED if name != 'ZRAM') + '\n' + value)
                with self.assertRaisesRegex(ValueError, 'built-in ZRAM'):
                    verify(path)

    def test_matching_builtin_config_is_accepted(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'config'
            path.write_text('\n'.join('CONFIG_' + name + '=y' for name in REQUIRED))
            verify(path)
