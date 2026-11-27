
try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import contextlib
import importlib.machinery
import importlib.util
import io
from pathlib import Path
from unittest.mock import patch
import struct
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[2] / 'guest/runtime/limen-pe-apis'
loader = importlib.machinery.SourceFileLoader('pe_apis', str(SCRIPT))
TOOL = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
loader.exec_module(TOOL)


def pe_fixture(import_dll=None, delay=False):
    payload = bytearray(1024)
    payload[:2] = b'MZ'
    struct.pack_into('<I', payload, 0x3c, 0x80)
    payload[0x80:0x84] = b'PE\0\0'
    struct.pack_into('<H', payload, 0x86, 1)
    struct.pack_into('<H', payload, 0x94, 240)
    optional = 0x98
    struct.pack_into('<H', payload, optional, 0x20b)
    struct.pack_into('<I', payload, optional + 60, 512)
    struct.pack_into('<I', payload, optional + 108, 16)
    struct.pack_into('<IIII', payload, optional + 240 + 8, 512, 0x1000, 512, 512)
    if import_dll:
        index, stride = (13, 32) if delay else (1, 20)
        struct.pack_into('<II', payload, optional + 112 + index * 8, 0x1000, stride * 2)
        if delay:
            struct.pack_into('<II', payload, 512, 1, 0x1080)
        else:
            struct.pack_into('<I', payload, 512 + 12, 0x1080)
        name = import_dll.encode() + b'\0'
        payload[640:640 + len(name)] = name
    return payload




class BoundedPeDetectionTests(unittest.TestCase):
    def test_explicit_flags_and_values_do_not_open_the_image(self):
        cases = [(['-force-d3d11'], 'd3d11'), (['--force-d3d12'], 'd3d12'),
                 (['-DX12'], 'd3d12'), (['-vulkan'], 'vulkan'),
                 (['--renderer=dx11'], 'd3d11'), (['--graphics-api', 'vulkan'], 'vulkan'),
                 (['-force-glcore'], 'opengl')]
        with patch.object(Path, 'open', side_effect=AssertionError('PE must not be opened')):
            for arguments, expected in cases:
                with self.subTest(arguments=arguments):
                    self.assertEqual(TOOL.detect('/does/not/exist.exe', arguments), {expected})

    def test_filenames_negative_flags_and_unrecognized_values_do_not_override(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'vulkan-game.exe'
            path.write_bytes(pe_fixture('d3d8.dll'))
            for arguments in (['--no-vulkan'], ['--save-file=/tmp/vulkan-save.json'],
                              ['/tmp/force-d3d12.json'], ['mydx12'],
                              ['--renderer=d3d12-debug'], ['--', '-vulkan']):
                with self.subTest(arguments=arguments):
                    self.assertEqual(TOOL.detect(path, arguments), {'d3d8'})

    def test_conflicting_arguments_are_visible_and_do_not_scan(self):
        errors = io.StringIO()
        with patch.object(Path, 'open', side_effect=AssertionError('PE must not be opened')), \
             contextlib.redirect_stderr(errors):
            self.assertEqual(TOOL.detect('unused.exe', ['-dx11', '-dx12']), set())
        self.assertIn('conflicting-renderer-arguments', errors.getvalue())

    def test_static_and_delay_imports_at_large_offsets_are_bounded_and_opened_once(self):
        class CountedFile:
            def __init__(self, stream):
                self.stream = stream
                self.read_bytes = 0
                self.requests = []
            def __getattr__(self, name):
                return getattr(self.stream, name)
            def read(self, size=-1):
                self.requests.append(size)
                block = self.stream.read(size)
                self.read_bytes += len(block)
                return block
            def __enter__(self):
                return self
            def __exit__(self, *args):
                self.stream.close()

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'large.exe'
            for delayed in (False, True):
                with self.subTest(delay=delayed):
                    payload = pe_fixture('d3d12.dll', delay=delayed)
                    large_offset = TOOL.MAX_REFERENCE_BYTES * 2
                    struct.pack_into('<I', payload, 0x188 + 20, large_offset)
                    with path.open('wb') as stream:
                        stream.write(payload[:512])
                        stream.seek(large_offset)
                        stream.write(payload[512:])
                    counted = CountedFile(path.open('rb'))
                    with patch.object(Path, 'open', return_value=counted) as opened:
                        self.assertEqual(TOOL.detect(path, []), {'d3d12'})
                    opened.assert_called_once_with('rb')
                    self.assertLess(counted.read_bytes, 1024)
                    self.assertTrue(all(0 <= size <= TOOL.MAX_DLL_NAME for size in counted.requests))

    def test_truncated_and_oversized_headers_produce_no_hint(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'bad.exe'
            excessive_sections = pe_fixture()
            struct.pack_into('<H', excessive_sections, 0x86, 65535)
            excessive_optional = pe_fixture()
            struct.pack_into('<H', excessive_optional, 0x94, 65535)
            far_pe = bytearray(64)
            far_pe[:2] = b'MZ'
            struct.pack_into('<I', far_pe, 0x3c, 0xffffffff)
            for payload in (b'', b'MZ', pe_fixture()[:300], excessive_sections,
                            excessive_optional, far_pe):
                with self.subTest(length=len(payload)):
                    path.write_bytes(payload)
                    self.assertEqual(TOOL.detect(path, []), set())

    def test_oversized_dynamic_only_image_is_unresolved_without_full_scan(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'large-dynamic.exe'
            path.write_bytes(pe_fixture() + b'd3d8.dll\0')
            with path.open('r+b') as stream:
                stream.truncate(TOOL.MAX_REFERENCE_BYTES + 1)
            errors = io.StringIO()
            with contextlib.redirect_stderr(errors):
                self.assertEqual(TOOL.detect(path, []), set())
            self.assertIn('dynamic-reference-scan-limit', errors.getvalue())

    def test_dynamic_name_crossing_chunk_boundary_is_preserved(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'boundary.exe'
            payload = pe_fixture()
            payload.extend(b'\0' * (TOOL.REFERENCE_CHUNK - len(payload) - 5))
            payload += b'VULKAN-1.DLL\0'
            path.write_bytes(payload)
            self.assertEqual(TOOL.detect(path, []), {'vulkan'})


class PeApiHintTests(unittest.TestCase):
    def test_dynamic_dll_references_are_hints_and_explicit_renderer_wins(self):
        payload = pe_fixture()
        payload += b'd3d8.dll\0myd3d12.dll\0'
        with tempfile.TemporaryDirectory() as temporary:
            exe = Path(temporary) / 'dynamic.exe'
            exe.write_bytes(payload)
            result = subprocess.check_output(['python3', str(SCRIPT), str(exe)], text=True)
            self.assertEqual(result.splitlines(), ['d3d8'])
            result = subprocess.check_output(['python3', str(SCRIPT), str(exe), '-force-d3d11'], text=True)
            self.assertEqual(result.splitlines(), ['d3d11'])
            exe.write_bytes(payload + b'\0' + 'd3d9.dll\0'.encode('utf-16le'))
            result = subprocess.run(['python3', str(SCRIPT), str(exe)], capture_output=True, text=True)
            self.assertEqual(result.stdout.strip(), '')
            self.assertIn('LIMEN_GRAPHICS_ROUTE_UNRESOLVED:', result.stderr)

    def test_non_pe_dll_text_does_not_select_a_windows_route(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / 'readme'
            path.write_bytes(b'd3d12.dll\0')
            self.assertEqual(subprocess.check_output(['python3', str(SCRIPT), str(path)], text=True).strip(), '')
