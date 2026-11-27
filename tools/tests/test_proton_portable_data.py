"""A fresh Proton redist deliberately makes Wine modules read-only."""
from pathlib import Path
import stat
import tempfile
import unittest
from unittest import mock

from proton_portable_data import replace_payload


class PortableRedist(unittest.TestCase):
    def test_read_only_dll_is_replaced_without_changing_mode(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / 'rebuilt.dll'
            target = Path(directory) / 'staged.dll'
            source.write_bytes(b'new packaged data directory')
            target.write_bytes(b'old build directory')
            target.chmod(0o444)
            original_inode = target.stat().st_ino
            replace_payload(source, target)
            self.assertEqual(target.read_bytes(), source.read_bytes())
            self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o444)
            self.assertNotEqual(target.stat().st_ino, original_inode)
            self.assertEqual(sorted(p.name for p in Path(directory).iterdir()),
                             ['rebuilt.dll', 'staged.dll'])

    def test_copy_failure_keeps_the_original_staged_file(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / 'rebuilt.dll'
            target = Path(directory) / 'staged.dll'
            source.write_bytes(b'new')
            target.write_bytes(b'original')
            target.chmod(0o444)
            with mock.patch('proton_portable_data.shutil.copyfile', side_effect=OSError('copy failed')):
                with self.assertRaises(OSError):
                    replace_payload(source, target)
            self.assertEqual(target.read_bytes(), b'original')
            self.assertEqual(sorted(p.name for p in Path(directory).iterdir()),
                             ['rebuilt.dll', 'staged.dll'])
