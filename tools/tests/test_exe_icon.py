"""Bounded PE resource extraction and exact WM_CLASS icon installation."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import importlib.machinery
import importlib.util
import io
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest
import zlib
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
LOADER = importlib.machinery.SourceFileLoader(
    'exe_icon', str(ROOT / 'guest/runtime/limen-exe-icon'))
TOOL = importlib.util.module_from_spec(importlib.util.spec_from_loader(LOADER.name, LOADER))
LOADER.exec_module(TOOL)


def png():
    def chunk(kind, data):
        return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 32, 32, 8, 6, 0, 0, 0)) +
            chunk(b'IDAT', zlib.compress((b'\0' + b'\xff\x00\x00\xff' * 32) * 32)) + chunk(b'IEND', b''))


def executable(pe32=False):
    data = bytearray(2048)
    data[:2] = b'MZ'
    struct.pack_into('<I', data, 60, 128)
    data[128:132] = b'PE\0\0'
    struct.pack_into('<H', data, 134, 1)
    optional_size = 224 if pe32 else 240
    struct.pack_into('<H', data, 148, optional_size)
    struct.pack_into('<H', data, 152, 0x10b if pe32 else 0x20b)
    directories = 96 if pe32 else 112
    struct.pack_into('<I', data, 152 + directories - 4, 16)
    struct.pack_into('<II', data, 152 + directories + 16, 0x1000, 1024)
    struct.pack_into('<IIII', data, 152 + optional_size + 8, 1024, 0x1000, 1024, 512)
    # Resource tree: type -> ID -> language -> IMAGE_RESOURCE_DATA_ENTRY.
    def directory(offset, entries):
        struct.pack_into('<HH', data, 512 + offset + 12, 0, len(entries))
        for i, entry in enumerate(entries):
            struct.pack_into('<II', data, 512 + offset + 16 + i * 8, *entry)
    directory(0, [(3, 0x80000020), (14, 0x80000038)])
    directory(32, [(7, 0x80000050)])
    directory(56, [(1, 0x80000068)])
    directory(80, [(1033, 128)])
    directory(104, [(1033, 144)])
    image = png()
    group = struct.pack('<HHHBBBBHHIH', 0, 1, 1, 32, 32, 0, 0, 1, 32, len(image), 7)
    struct.pack_into('<IIII', data, 512 + 128, 0x1100, len(image), 0, 0)
    struct.pack_into('<IIII', data, 512 + 144, 0x1200, len(group), 0, 0)
    data[768:768 + len(image)] = image
    data[1024:1024 + len(group)] = group
    return data


class ExeIconTests(unittest.TestCase):
    def test_pe32_and_pe64_extract_a_valid_ico_with_the_exact_image(self):
        for pe32 in (False, True):
            icon = TOOL.pe_icon(io.BytesIO(executable(pe32)))
            self.assertEqual(struct.unpack_from('<HHH', icon), (0, 1, 1))
            size, offset = struct.unpack_from('<II', icon, 14)
            self.assertEqual(icon[offset:offset + size], png())

    def test_truncated_invalid_and_cyclic_resources_fail_without_scanning_image(self):
        for data in (b'', b'not PE', executable()[:200], executable()[:800]):
            with self.assertRaises((ValueError, struct.error)):
                TOOL.pe_icon(io.BytesIO(data))
        data = executable()
        struct.pack_into('<I', data, 512 + 104 + 20, 0x80000000)
        with self.assertRaisesRegex(ValueError, 'depth'):
            TOOL.pe_icon(io.BytesIO(data))

    def test_oversized_resources_are_rejected_before_reading_them(self):
        data = executable()
        struct.pack_into('<I', data, 152 + 112 + 20, TOOL.MAX_RESOURCE + 1)
        with self.assertRaisesRegex(ValueError, 'oversized'):
            TOOL.pe_icon(io.BytesIO(data))

    def test_installs_and_refreshes_exact_class_at_both_sizes_then_restores_fallback(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            program = root / 'My Game.exe'
            program.write_bytes(executable())
            calls = []
            class Image:
                def savev(self, path, *_):
                    Path(path).write_bytes(png())
            def decode(data, size):
                calls.append((data, size))
                return Image()
            TOOL.install(program, 'steam_app_480', root, decode)
            self.assertEqual([size for _, size in calls], [32, 64])
            targets = [root / f'icons/hicolor/{size}x{size}/apps/steam_app_480.png' for size in (32, 64)]
            for target in targets:
                self.assertEqual(target.read_bytes(), png())
            program.write_bytes(b'no icon')
            with self.assertRaises(ValueError):
                TOOL.install(program, 'steam_app_480', root, decode)
            self.assertTrue(all(not target.exists() for target in targets))
            self.assertFalse(list(root.rglob('*.part')))

    def test_bad_image_and_user_supplied_icons_keep_the_fallback_or_user_choice(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            program = root / 'broken.exe'
            program.write_bytes(executable())
            target = root / 'icons/hicolor/32x32/apps/steam_app_480.png'
            target.parent.mkdir(parents=True)
            target.write_bytes(b'user icon')
            with self.assertRaises(ValueError):
                TOOL.install(program, 'steam_app_480', root,
                             lambda *_: (_ for _ in ()).throw(ValueError('bad ICO')))
            self.assertEqual(target.read_bytes(), b'user icon')
            with self.assertRaises(ValueError):
                TOOL.install(program, '../escape', root)

    def test_cli_failure_is_best_effort(self):
        result = subprocess.run([os.sys.executable, '-I', str(ROOT / 'guest/runtime/limen-exe-icon'),
                                 '/missing.exe', 'steam_app_480'], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0)
        self.assertIn('LIMEN_EXE_ICON_UNAVAILABLE:', result.stderr)


if __name__ == '__main__':
    unittest.main()
