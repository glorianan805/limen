
try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import importlib.util
import json
from pathlib import Path
import runpy
import struct
import tempfile
import subprocess
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
deps = runpy.run_path(str(ROOT / 'guest/runtime/limen-deps'))
spec = importlib.util.spec_from_file_location('payload', ROOT / 'tools/build_dependency_payload.py')
payload = importlib.util.module_from_spec(spec)
spec.loader.exec_module(payload)


def pe(dlls, machine=0x8664, delay=False):
    data = bytearray(2048)
    data[:2] = b'MZ'
    struct.pack_into('<I', data, 60, 128)
    data[128:132] = b'PE\0\0'
    struct.pack_into('<HH', data, 132, machine, 1)
    size = 224 if machine == 0x14c else 240
    directories = 248 if machine == 0x14c else 264
    struct.pack_into('<H', data, 148, size)
    struct.pack_into('<H', data, 152, 0x10b if machine == 0x14c else 0x20b)
    struct.pack_into('<I', data, directories - 4, 16)
    struct.pack_into('<II', data, directories + (13 if delay else 1) * 8, 0x1000, 128)
    struct.pack_into('<IIII', data, 152 + size + 8, 1536, 0x1000, 1536, 512)
    for index, name in enumerate(dlls):
        name_at = 1024 + index * 100
        data[name_at:name_at + len(name) + 1] = name.encode() + b'\0'
        if delay:
            struct.pack_into('<II', data, 512 + index * 32, 1, 0x1000 + name_at - 512)
        else:
            struct.pack_into('<I', data, 512 + index * 20 + 12, 0x1000 + name_at - 512)
    return data


class DependenciesTests(unittest.TestCase):
    def test_xna_installer_uses_pe32_host_without_rerouting_other_packages(self):
        host = runpy.run_path(str(ROOT / 'guest/runtime/limen_deps_host.py'))['installer_arguments']
        command = ['msiexec', '/quiet', '/i', '/downloads/xnafx40_redist.msi']
        self.assertEqual(host(command), [r'C:\windows\syswow64\msiexec.exe', *command[1:]])
        self.assertEqual(command[0], 'msiexec')
        for other in (['msiexec', '/i', 'core.msi'], ['msiexec', '/x', 'xnafx40_redist.msi'], ['reg', '/i', 'xnafx40_redist.msi']):
            self.assertEqual(host(other), other)

    def test_native_dotnet_removes_exact_mono_core_templates_including_gac_copies(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            prefix, proton = root / 'prefix', root / 'proton'
            template = proton / 'files/share/default_pfx_arm64/drive_c/windows/Microsoft.NET/Framework/v4.0.30319/mscorlib.dll'
            template.parent.mkdir(parents=True)
            template.write_bytes(b'pinned Mono core facade')
            framework = prefix / 'pfx/drive_c/windows/Microsoft.NET'
            for name in ('Framework/v4.0.30319/mscorlib.dll', 'assembly/GAC_MSIL/mscorlib/version/mscorlib.dll'):
                path = framework / name
                path.parent.mkdir(parents=True)
                path.write_bytes(template.read_bytes())
            native = framework / 'Framework64/v4.0.30319/mscorlib.dll'
            native.parent.mkdir(parents=True)
            native.write_bytes(b'genuine native core library with the same version')
            removed = deps['detach_shared_dotnet'](prefix, proton)
            self.assertEqual(len(removed), 2)
            self.assertEqual(native.read_bytes(), b'genuine native core library with the same version')
            self.assertEqual(template.read_bytes(), b'pinned Mono core facade')

    def test_pre_vendor_registry_repair_addresses_x86_and_preserves_native_clr(self):
        with tempfile.TemporaryDirectory() as temp:
            prefix = Path(temp)
            native = prefix / 'pfx/drive_c/windows/Microsoft.NET/Framework64/v4.0.30319/clr.dll'
            native.parent.mkdir(parents=True)
            native.write_bytes(b'native x64 CLR')
            calls = []
            def run(command, **kwargs):
                calls.append(command)
                return subprocess.CompletedProcess(command, 0)
            deps['repair_framework_registration'](prefix, {}, '/wine', 'before-vendor-setup', run)
            self.assertEqual(len(calls), 2)
            self.assertEqual(calls[0][1:3], ['reg', 'query'])
            self.assertEqual(calls[1][1:3], ['reg', 'delete'])
            self.assertIn('Wow6432Node', calls[0][3])
            self.assertEqual(calls[0][3], calls[1][3])
            self.assertEqual(calls[0][-1], '/reg:64')
            events = [json.loads(line) for line in (prefix / 'limen-dependencies.jsonl').read_text().splitlines()]
            self.assertEqual(events[-1]['views'], ['32'])
            self.assertEqual(events[-1]['stage'], 'before-vendor-setup')

    def test_framework_registry_repair_preserves_each_installed_native_clr_view(self):
        with tempfile.TemporaryDirectory() as temp:
            prefix = Path(temp)
            self.assertEqual(deps['framework_registration_views'](prefix), ['32', '64'])
            native = prefix / 'pfx/drive_c/windows/Microsoft.NET/Framework/v4.0.30319/clr.dll'
            native.parent.mkdir(parents=True)
            native.write_bytes(b'native x86 CLR')
            self.assertEqual(deps['framework_registration_views'](prefix), ['64'])
            native = prefix / 'pfx/drive_c/windows/Microsoft.NET/Framework64/v4.0.30319/clr.dll'
            native.parent.mkdir(parents=True)
            native.write_bytes(b'native x64 CLR')
            self.assertEqual(deps['framework_registration_views'](prefix), [])

    def test_native_dotnet_unlinks_only_framework_links_to_shared_proton(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            prefix, proton = root / 'prefix', root / 'proton'
            mono = proton / 'files/share/wine/mono'
            mono.mkdir(parents=True)
            target = mono / 'diasymreader.dll'
            target.write_bytes(b'read-only shared Mono')
            target.chmod(0o444)
            framework = prefix / 'pfx/drive_c/windows/Microsoft.NET/Framework64/v4.0.30319'
            framework.mkdir(parents=True)
            link = framework / 'diasymreader.dll'
            link.symlink_to(target)
            native = framework / 'clr.dll'
            native.write_bytes(b'native Microsoft CLR')
            other = root / 'other.dll'
            other.write_bytes(b'other state')
            (framework / 'other.dll').symlink_to(other)
            (framework / 'mono-directory').symlink_to(mono, target_is_directory=True)
            builtin = proton / 'files/lib/wine/aarch64-windows/diasymreader.dll'
            builtin.parent.mkdir(parents=True)
            builtin.write_bytes(b'shared Wine builtin')
            (framework / 'builtin.dll').symlink_to(builtin)
            removed = deps['detach_shared_dotnet'](prefix, proton)
            self.assertEqual(len(removed), 3)
            self.assertFalse(link.is_symlink())
            self.assertEqual(target.read_bytes(), b'read-only shared Mono')
            self.assertEqual(native.read_bytes(), b'native Microsoft CLR')
            self.assertTrue((framework / 'other.dll').is_symlink())
            link.write_bytes(b'Microsoft replacement')
            self.assertEqual(builtin.read_bytes(), b'shared Wine builtin')
            self.assertEqual(deps['detach_shared_dotnet'](prefix, proton), [])

    def test_native_dotnet_detaches_only_its_linked_wpf_system_components(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            prefix, proton = root / 'prefix', root / 'proton'
            payload = proton / 'files/lib/wine'
            payload.mkdir(parents=True)
            target = payload / 'builtin.dll'
            target.write_bytes(b'read-only shared Wine builtin')
            target.chmod(0o444)
            for arch in ('system32', 'syswow64'):
                directory = prefix / 'pfx/drive_c/windows' / arch
                directory.mkdir(parents=True)
                for name in ('dxva2.dll', 'evr.dll', 'UIAutomationCore.dll', 'd3d11.dll'):
                    (directory / name).symlink_to(target)
            removed = deps['detach_shared_dotnet'](prefix, proton)
            self.assertEqual(len(removed), 6)
            self.assertTrue((prefix / 'pfx/drive_c/windows/system32/d3d11.dll').is_symlink())
            native = prefix / 'pfx/drive_c/windows/system32/dxva2.dll'
            native.write_bytes(b'native vendor DLL')
            self.assertEqual(deps['detach_shared_dotnet'](prefix, proton), [])
            self.assertEqual(native.read_bytes(), b'native vendor DLL')
            self.assertEqual(target.read_bytes(), b'read-only shared Wine builtin')

    def test_native_dotnet_refuses_an_external_framework_directory(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            windows = root / 'prefix/pfx/drive_c/windows'
            windows.mkdir(parents=True)
            external = root / 'external'
            external.mkdir()
            (windows / 'Microsoft.NET').symlink_to(external, target_is_directory=True)
            with self.assertRaisesRegex(ValueError, 'outside'):
                deps['detach_shared_dotnet'](root / 'prefix', root / 'proton')

    def test_known_native_failures_are_explained_but_never_offered_as_installable(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / 'dependency-table.json').write_text(json.dumps({'steam': {}, 'direct': {}, 'prerequisites': {}}))
            globals_ = deps['selection'].__globals__
            with patch.dict(globals_, PAYLOAD=root, scan=lambda *args: ({'dotnet48': 'CLR failure', 'physx': 'missing DLL', 'vcrun2022': 'missing CRT'}, [], []), installed=lambda *args: set()):
                plan = deps['selection'](root / 'prefix', root / 'game.exe')
            self.assertEqual(set(plan['proposals']), {'vcrun2022', 'dotnet48'})
            self.assertNotIn('dotnet48', plan['unavailable'])
            self.assertIn('exits 4', plan['unavailable']['physx'])
    def test_mac_reset_is_bound_to_observed_prefix_and_keeps_saves(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            cache = root / 'cache'
            (cache / 'requests').mkdir(parents=True)
            prefix = root / 'prefix'
            (prefix / 'pfx/drive_c/game').mkdir(parents=True)
            (prefix / 'pfx/drive_c/game/save').write_text('saved game')
            request = cache / 'requests/123.json'
            row = {'format': 1, 'appid': 123, 'prefix_id': 'a' * 64, 'action': 'reset', 'verbs': []}
            request.write_text(json.dumps(row))
            globals_ = deps['request_action'].__globals__
            with patch.dict(globals_, CACHE=cache, prefix_busy=lambda *a: False):
                deps['request_action'](prefix, '123')
                self.assertTrue(request.exists())
                self.assertTrue((prefix / 'pfx/drive_c/game/save').exists())
                row['prefix_id'] = deps['prefix_id'](prefix)
                request.write_text(json.dumps(row))
                deps['request_action'](prefix, '123')
                self.assertFalse(request.exists())
                backup = next(prefix.glob('pfx.before-reset-*'))
                self.assertEqual((backup / 'drive_c/game/save').read_text(), 'saved game')
                report = json.loads((cache / 'titles/123.json').read_text())
                self.assertNotIn('prefix', report)
                self.assertEqual(report['installed'], [])
                self.assertIn('saves kept', report['last_result'])

    def test_mac_report_records_steam_redists_without_exporting_registry(self):
        with tempfile.TemporaryDirectory() as temp:
            prefix = Path(temp)
            (prefix / 'pfx').mkdir()
            (prefix / 'pfx/system.reg').write_text('[Software\\\\Valve\\\\Steam\\\\Apps\\\\CommonRedist\\\\vcredist\\\\2012]\n"x86 Update 4"=dword:00000001\n\n[Account]\n"private"="secret"\n')
            self.assertEqual(deps['reported_components'](prefix), ['steam:vcredist/2012'])
            with (prefix / 'pfx/system.reg').open('a') as output:
                output.write('\n[Software\\\\Wow6432Node\\\\Valve\\\\Steam\\\\Apps\\\\CommonRedist\\\\.NET\\\\4.8]\n"4.8"=dword:00000001\n\n[Software\\\\Wow6432Node\\\\Valve\\\\Steam\\\\Apps\\\\CommonRedist\\\\XNA\\\\4.0]\n"4.0"=dword:00000001\n')
            self.assertEqual(deps['reported_components'](prefix), ['steam:vcredist/2012'])

    def test_selection_merges_conflicting_shared_crt_and_directx_verbs(self):
        result = deps['combine']({'vcrun2019': 'title recipe', 'vcrun2022': 'missing vcruntime140',
                                  'vcrun2012': 'older ABI', 'd3dx9': 'title recipe', 'd3dx9_43': 'missing DLL'})
        self.assertEqual(set(result), {'vcrun2022', 'vcrun2012', 'd3dx9'})
        self.assertIn('title recipe', result['vcrun2022'])
        self.assertIn('d3dx9_43', result['d3dx9'])
    def test_hardened_checksum_cannot_be_forced_or_accepted(self):
        script = payload.harden((ROOT / 'vendor/windows-dependencies/winetricks').read_text())
        function = script[script.index('w_verify_sha256sum()'):script.index('# verify any kind')]
        harness = ('w_die() { echo "$*"; exit 19; }\n'
                   'w_get_sha256sum() { _W_gotsha256sum=bad; }\n'
                   'w_askpermission() { exit 0; }\n' + function +
                   '\nWINETRICKS_FORCE=1\nw_verify_sha256sum expected cached.exe\n')
        result = subprocess.run(['/bin/sh'], input=harness, capture_output=True, text=True)
        self.assertEqual(result.returncode, 19)
        self.assertIn('LIMEN_DEPS_CHECKSUM_REJECTED', result.stdout)

    def test_classifier_requires_actual_failures_and_versions(self):
        classify = deps['classify']
        verbs, unknown = classify('err:module:import_dll Library VCRUNTIME140_1.dll (which is needed by x) not found\n'
                                  'err:mscoree:CLRRuntimeInfo_GetRuntime v4.0.30319 not installed\n'
                                  'Could not load Microsoft.Xna.Framework, Version=4.0.0.0\n'
                                  'err:module:import_dll Library PhysXLoader.dll not found\n'
                                  'codec initialization failed')
        self.assertEqual(set(verbs), {'vcrun2022', 'dotnet48', 'xna40', 'physx'})
        self.assertTrue(unknown)
        self.assertFalse(classify('trace:mscoree:loaded version v4.0\nXNA 4.0\nPhysX initialized')[0])
        verbs, unknown = classify('err:mscoree:v2.0 not installed\nCould not load Microsoft.Xna.Framework, Version=3.1.0.0')
        self.assertFalse(verbs)
        self.assertEqual(len(unknown), 2)
        self.assertIsNone(deps['dll_verb']('myphysx.dll'))

    def test_scan_local_builtin_namespace_delay_import_and_bad_pe(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            game = root / 'game'
            game.mkdir()
            prefix, proton = root / 'prefix', root / 'proton'
            builtins = proton / 'files/lib/wine/aarch64-windows'
            builtins.mkdir(parents=True)
            (builtins / 'msvcp140.dll').touch()
            (game / 'LOCAL.DLL').touch()
            (game / 'game.exe').write_bytes(pe(['local.dll', 'msvcp140.dll', 'd3dx9_43.dll']))
            (game / 'plugin.dll').write_bytes(pe(['PhysXLoader.dll'], delay=True))
            (game / 'wow.exe').write_bytes(pe(['msvcp140.dll'], machine=0x14c))
            (game / 'broken.dll').write_bytes(b'MZ')
            (game / 'outside.dll').symlink_to('/does/not/exist')
            proposals, missing, errors = deps['scan'](game / 'game.exe', prefix, proton)
            self.assertEqual(set(proposals), {'d3dx9_43', 'physx', 'vcrun2022'})
            self.assertFalse(any('game.exe imports msvcp' in row for row in missing))
            self.assertTrue(any('broken.dll' in row for row in errors))

    def test_umu_lookup_never_executes_or_flattens_conditions(self):
        recipe = payload.recipe("""
from protonfixes import util
raise Exception('must never execute')
def main():
    util.protontricks('physx')
    util.protontricks('renderer=gdi')
""")
        self.assertEqual(recipe['verbs'], ['physx'])
        self.assertEqual(len(recipe['skipped']), 1)
        branching = payload.recipe("def main():\n    if skip():\n        return\n    util.protontricks('dotnet48')\n")
        self.assertEqual(branching['verbs'], [])
        self.assertEqual(len(branching['skipped']), 1)
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp)
            payload.build(ROOT / 'vendor/windows-dependencies', output)
            table = json.loads((output / 'dependency-table.json').read_text())
            self.assertIn('physx', table['steam']['49520']['verbs'])
            self.assertEqual(table['direct']['gtaiv.exe']['verbs'], ['vcrun2012', 'd3dx9'])
            self.assertEqual(table['prerequisites']['dotnet48'], ['dotnet40', 'remove_mono', 'winxp'])
            self.assertEqual(table['prerequisites']['xna40'], ['dotnet40', 'remove_mono', 'winxp'])
            script = (output / 'winetricks').read_text()
            self.assertIn('LIMEN_DEPS_CHECKSUM_REJECTED', script)
            self.assertIn('LIMEN_DEPS_CHECKSUM_REQUIRED', script)
            self.assertNotIn('Continue anyway?', script[script.index('w_verify_sha256sum()'):script.index('# verify any kind')])

    def test_selection_skips_installed_and_unknown_title(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            payload.build(ROOT / 'vendor/windows-dependencies', root / 'payload')
            (root / 'prefix/pfx').mkdir(parents=True)
            (root / 'prefix/pfx/winetricks.log').write_text('physx\n')
            globals_ = deps['selection'].__globals__
            with patch.dict(globals_, PAYLOAD=root / 'payload', scan=lambda *a: ({}, [], [])):
                self.assertEqual(deps['selection'](root / 'prefix', root / 'game.exe', appid='49520')['proposals'], {})
                self.assertEqual(deps['selection'](root / 'prefix', root / 'game.exe', appid='999999999')['proposals'], {})
                direct = deps['selection'](root / 'prefix', root / 'GTAIV.exe', appid='480')
                self.assertEqual(set(direct['proposals']), {'vcrun2012', 'd3dx9'})
            with patch.dict(os_environ(), {}, clear=True):
                self.assertFalse(deps['confirm']('headless does not consent'))


def os_environ():
    import os
    return os.environ
