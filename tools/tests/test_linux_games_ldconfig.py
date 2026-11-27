"""Exercise the shipped provider adapter against a mixed-ABI regenerated cache.

The fake stock ldconfig writes precisely the wrong tags from ARM64 glibc;
the adapter must inspect ELF, not guess an ABI from a directory name.
"""
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import unittest

from build_linux_games import provider_icd


class LinuxGamesIcdTests(unittest.TestCase):
    def test_shared_manifest_does_not_restrict_capture_to_one_abi(self):
        for arch in ('32', '64'):
            original = {'file_format_version': '1.0.0', 'ICD': {
                'library_path': f'/usr/lib/{arch}/libvulkan_virtio.so',
                'library_arch': arch, 'api_version': '1.4.305'}}
            shared = provider_icd(original)
            self.assertEqual(shared['ICD']['library_path'], 'libvulkan_virtio.so')
            self.assertNotIn('library_arch', shared['ICD'])
            self.assertEqual(shared['ICD']['api_version'], '1.4.305')
            self.assertEqual(original['ICD']['library_arch'], arch)


class LinuxGamesLdconfigTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory(prefix='limen-ldconfig-')
        cls.directory = Path(cls.temporary.name)
        cls.adapter = cls.directory / 'ldconfig'
        compiler = shutil.which('cc')
        if not compiler:
            raise unittest.SkipTest('native C compiler unavailable')
        subprocess.run([compiler, '-Wall', '-Wextra', '-Werror',
                        str(Path(__file__).resolve().parents[1] / 'linux_games_ldconfig.c'),
                        '-o', str(cls.adapter)], check=True)
        real = cls.directory / 'ldconfig.real'
        real.write_text('#!/usr/bin/python3\nimport os,shutil,sys\n'
                        'if os.environ.get("LIMEN_LDCONFIG_FAILURE"):\n sys.exit(7)\n'
                        'if "-p" not in sys.argv and "-N" not in sys.argv:\n'
                        ' shutil.copyfile(os.environ["LIMEN_LDCONFIG_INPUT"], sys.argv[sys.argv.index("-C")+1])\n')
        real.chmod(0o755)

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def make_cache(self, directory):
        # Deliberately misleading names: use e_machine, never the path label.
        entries = []
        for name, elf_class, machine, flags in (
            ('arm-name/x86.so', 2, 62, 0xa03),
            ('x86-name/arm.so', 2, 183, 0xa03),
            ('i386.so', 1, 3, 3),
        ):
            library = directory / name
            library.parent.mkdir(exist_ok=True)
            header = bytearray(20)
            header[:6] = b'\x7fELF' + bytes([elf_class, 1])
            struct.pack_into('<H', header, 18, machine)
            library.write_bytes(header)
            entries.append((str(library).encode() + b'\0', flags))
        cache = bytearray(48 + len(entries) * 24)
        cache[:20] = b'glibc-ld.so.cache1.1'
        struct.pack_into('<I', cache, 20, len(entries))
        for index, (name, flags) in enumerate(entries):
            struct.pack_into('<III', cache, 48 + index * 24, flags, len(cache), len(cache))
            cache.extend(name)
        return cache

    def invoke(self, directory, data, *args, failure=False):
        source, target = directory / 'source', directory / 'cache'
        source.write_bytes(data)
        target.write_bytes(b'unchanged')
        environment = dict(os.environ, LIMEN_LDCONFIG_INPUT=str(source))
        if failure:
            environment['LIMEN_LDCONFIG_FAILURE'] = '1'
        result = subprocess.run([str(self.adapter), '-C', str(target), *args],
                                env=environment, capture_output=True, text=True)
        return result, target.read_bytes()

    def test_regenerated_cache_distinguishes_native_x86_64_and_i386(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            original = self.make_cache(directory)
            result, corrected = self.invoke(directory, original)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual([struct.unpack_from('<I', corrected, 48 + i * 24)[0]
                              for i in range(3)], [0x303, 0xa03, 3])
            expected = bytearray(original)
            struct.pack_into('<I', expected, 48, 0x303)
            self.assertEqual(corrected, expected)

    def test_rejects_malformed_cache_without_partial_correction(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            malformed = self.make_cache(directory)
            struct.pack_into('<I', malformed, 48 + 24 + 8, 0xffffffff)
            result, after = self.invoke(directory, malformed)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(after, malformed)

    def test_print_no_cache_and_stock_failure_do_not_edit(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            data = self.make_cache(directory)
            for arguments, failure, status in ((('-p',), False, 0), (('-N',), False, 0), ((), True, 7)):
                result, after = self.invoke(directory, data, *arguments, failure=failure)
                self.assertEqual(result.returncode, status, result.stderr)
                self.assertEqual(after, b'unchanged')


if __name__ == '__main__':
    unittest.main()
