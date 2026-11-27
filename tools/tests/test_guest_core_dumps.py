"""Native fixtures for the core collector, with no guest or real crash."""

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
import json
import os
from pathlib import Path
import tempfile
import unittest
import struct

ROOT = Path(__file__).resolve().parents[2]
loader = importlib.machinery.SourceFileLoader('core_dump', str(ROOT / 'guest/runtime/limen-core-dump'))
spec = importlib.util.spec_from_loader(loader.name, loader)
core_dump = importlib.util.module_from_spec(spec)
loader.exec_module(core_dump)


class CoreDumpTests(unittest.TestCase):
    def elf_fixture(self):
        status = bytearray(392)
        struct.pack_into('<h', status, 12, 5)
        struct.pack_into('<i', status, 32, 12)
        registers = [0] * 34
        registers[29:33] = [0x1080, 0x2000, 0x1010, 0x2000]
        struct.pack_into('<34Q', status, 112, *registers)
        notes = struct.pack('<III', 5, len(status), 1) + b'CORE\0\0\0\0' + status
        ident = b'\x7fELF\x02\x01\x01' + b'\0' * 9
        header = struct.pack('<16sHHIQQQIHHHHHH', ident, 4, 183, 1, 0, 64, 0, 0, 64, 56, 1, 0, 0, 0)
        return header + struct.pack('<IIQQQQQQ', 4, 0, 120, 0, 0, len(notes), 0, 4) + notes

    def test_notes_and_stacks_form_a_compact_readable_core(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / 'native.core').write_bytes(self.elf_fixture())
            (root / 'maps.txt').write_text('1000-3000 rw-p 0000 00:00 0\n')
            process = root / 'proc'
            process.mkdir()
            (process / 'mem').write_bytes(b'\0' * 4096 + b'stack' + b'\0' * 8187)
            notes, threads = core_dump.core_notes(root / 'native.core')
            self.assertEqual(threads[0]['tid'], 12)
            self.assertEqual(threads[0]['pc'], 0x2000)
            self.assertEqual(threads[0]['sp'], 0x1010)
            result = core_dump.diagnostic_core(root, process)
            self.assertGreater(result['segments'], 0)
            self.assertLessEqual((root / 'diagnostic.core').stat().st_size, core_dump.MAX_DIAGNOSTIC_BYTES)
            saved_notes, saved_threads = core_dump.core_notes(root / 'diagnostic.core')
            self.assertEqual(notes, saved_notes)
            self.assertEqual(threads, saved_threads)
            self.assertIn(b'stack', (root / 'diagnostic.core').read_bytes())

    def test_malformed_notes_fail_and_thread_registers_survive_missing_memory(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            path = root / 'native.core'
            path.write_bytes(self.elf_fixture()[:-1])
            with self.assertRaisesRegex(ValueError, 'truncated ELF notes'):
                core_dump.core_notes(path)
            path.write_bytes(self.elf_fixture())
            (root / 'maps.txt').write_text('1000-3000 rw-p 0000 00:00 0\n')
            with self.assertRaises(OSError):
                core_dump.diagnostic_core(root, root / 'missing-process')
            self.assertEqual(json.loads((root / 'threads.json').read_text())[0]['signal'], 5)
    def capture(self, root, data=b'ELF core fixture', epoch=1, limit=32):
        read_fd, write_fd = os.pipe()
        os.write(write_fd, data)
        os.close(write_fd)
        try:
            return core_dump.collect(root, read_fd, ['12', '1000', '1000', '11', str(epoch)],
                                     proc_root=root.parent / 'proc', limit=limit, timeout=0.2)
        finally:
            os.close(read_fd)

    def test_capped_core_and_count_with_metadata(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'cores'
            for epoch in range(7):
                record, metadata = self.capture(root, b'x' * 64, epoch=epoch)
                self.assertEqual((record / 'native.core').stat().st_size, 32)
                self.assertEqual(metadata['status'], 'size-limit')
                self.assertEqual(json.loads((record / 'metadata.json').read_text())['signal'], 11)
            records = core_dump.owned_records(root)
            self.assertEqual(len(records), core_dump.MAX_RECORDS)
            self.assertEqual(sum((p / 'native.core').stat().st_size for p in records), 128)

    def test_eof_and_proc_maps_are_retained_without_environment(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'cores'
            process = Path(temporary) / 'proc' / '12'
            process.mkdir(parents=True)
            (process / 'maps').write_text('native wineserver mapping')
            (process / 'environ').write_text('secret')
            record, metadata = self.capture(root)
            self.assertEqual(metadata['status'], 'complete')
            self.assertEqual((record / 'maps.txt').read_text(), 'native wineserver mapping')
            self.assertFalse((record / 'environ.txt').exists())

    def test_stalled_pipe_finishes_with_a_timeout(self):
        with tempfile.TemporaryDirectory() as temporary:
            read_fd, write_fd = os.pipe()
            try:
                record, metadata = core_dump.collect(Path(temporary) / 'cores', read_fd,
                    ['12', '1000', '1000', '11', '1'], timeout=0.01)
                self.assertEqual(metadata['status'], 'pipe-timeout')
                self.assertEqual((record / 'native.core').stat().st_size, 0)
            finally:
                os.close(read_fd)
                os.close(write_fd)

    def test_symlink_destination_and_bad_kernel_fields_are_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / 'target').mkdir()
            (root / 'cores').symlink_to(root / 'target')
            with self.assertRaises(ValueError):
                self.capture(root / 'cores')
            with self.assertRaises(ValueError):
                core_dump.collect(root / 'cores', 0, ['not-a-pid'])

    def test_crash_cannot_wait_on_an_existing_collector(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with (root / '.collector.lock').open('w') as lock:
                core_dump.fcntl.flock(lock, core_dump.fcntl.LOCK_EX | core_dump.fcntl.LOCK_NB)
                with self.assertRaises(BlockingIOError):
                    self.capture(root)


if __name__ == '__main__':
    unittest.main()
