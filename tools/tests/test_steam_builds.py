import importlib.util
import io
from importlib.machinery import SourceFileLoader
from pathlib import Path
import struct
import tempfile
import unittest

loader = SourceFileLoader('steam_builds', str(Path(__file__).resolve().parents[2] / 'guest/runtime/limen-steam-builds'))
builds = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
loader.exec_module(builds)


def metadata(version, platform='windows,linux', mappings=None, appid=380840):
    record = {'appinfo': {'common': {'oslist': platform,
        'steam_deck_compatibility': {'configuration': {'recommended_runtime': 'native'}}}}}
    if mappings is not None:
        record['appinfo']['config'] = {'app_mappings': mappings}
    names = []
    def collect(obj):
        for name, value in obj.items():
            if name not in names:
                names.append(name)
            if isinstance(value, dict):
                collect(value)
    collect(record)
    def key(name):
        return struct.pack('<I', names.index(name)) if version == 41 else name.encode() + b'\0'
    def encode(obj):
        data = b''
        for name, value in obj.items():
            if isinstance(value, dict):
                data += b'\0' + key(name) + encode(value)
            elif isinstance(value, int):
                data += b'\2' + key(name) + struct.pack('<I', value)
            else:
                data += b'\1' + key(name) + value.encode() + b'\0'
        return data + b'\10'
    body = encode(record)
    header = b'\0' * (60 if version >= 40 else 40)
    entry = struct.pack('<II', appid, len(header) + len(body)) + header + body + struct.pack('<I', 0)
    start = struct.pack('<II', 0x07564400 + version, 1)
    if version == 41:
        start += struct.pack('<Q', 16 + len(entry))
        return start + entry + struct.pack('<I', len(names)) + b''.join(name.encode() + b'\0' for name in names)
    return start + entry


class SteamBuildsTests(unittest.TestCase):
    def test_linux_container_requirement_wins_over_generic_deck_recommendation(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            path = root / 'appcache/appinfo.vdf'
            path.parent.mkdir()
            for version in (39, 40, 41):
                path.write_bytes(metadata(version, mappings={
                    '1': {'platform': 'linux', 'tool': 'SteamLinuxRuntime_sniper', 'priority': 101},
                    '2': {'platform': 'windows', 'tool': 'SteamLinuxRuntime_soldier', 'priority': 200},
                    '3': {'platform': 'linux', 'tool': 'proton_experimental', 'priority': 300},
                }))
                self.assertEqual(builds.native_runtime(root, '380840'), 'SteamLinuxRuntime_sniper')
            path.write_bytes(metadata(41))
            self.assertEqual(builds.native_runtime(root, '380840'), 'native')
            path.write_bytes(b'broken')
            self.assertEqual(builds.native_runtime(root, '380840'), 'native')

    def test_ambiguous_native_runtime_does_not_pick_an_arbitrary_container(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            path = root / 'appcache/appinfo.vdf'
            path.parent.mkdir()
            path.write_bytes(metadata(41, mappings={
                '1': {'platform': 'linux', 'tool': 'SteamLinuxRuntime_sniper', 'priority': 101},
                '2': {'platform': 'linux', 'tool': 'SteamLinuxRuntime_soldier', 'priority': 101},
            }))
            with self.assertRaisesRegex(ValueError, 'ambiguous'):
                builds.native_runtime(root, '380840')

    def test_platform_metadata_in_all_three_formats(self):
        for version in (39, 40, 41):
            with self.subTest(version=version):
                self.assertEqual(builds.read_platforms(metadata(version), {'380840'}), {'380840': True})
                self.assertEqual(builds.read_platforms(metadata(version, 'windows'), {'380840'}), {'380840': False})
                self.assertEqual(builds.read_platforms(metadata(version), {'440'}), {})

    def test_truncated_or_unknown_metadata_never_claims_linux(self):
        for data in (metadata(41)[:20], b'\0' * 16, metadata(40)[:-6]):
            with self.assertRaises((ValueError, struct.error, IndexError)):
                builds.read_platforms(data, {'380840'})


if __name__ == '__main__':
    unittest.main()
