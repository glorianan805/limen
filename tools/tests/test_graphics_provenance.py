from __future__ import annotations

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()


import copy
import hashlib
from pathlib import Path
import re
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace

from tools import graphics_provenance as gate


class GraphicsProvenanceTests(unittest.TestCase):
    def test_production_kk_lock_needs_runtime_fixes_but_not_capture_tests(self):
        required = gate.recipe_patches('build-kosmickrisp-host', gate.KK_NONDEFAULT_PATCHES)
        names = {p.name for p in required}
        self.assertFalse(names.intersection(gate.KK_NONDEFAULT_PATCHES))
        for prefix in ('0172', '0174', '0180', '0183'):
            self.assertTrue(any(name.startswith(prefix) for name in names), prefix)
        with tempfile.TemporaryDirectory() as directory:
            lock = Path(directory) / 'build.lock'
            lock.write_text('\n'.join(gate.sha(p) for p in required))
            gate.check_lock('kosmickrisp', lock, required)
            lock.write_text('\n'.join(gate.sha(p) for p in required if not p.name.startswith('0183')))
            with self.assertRaisesRegex(ValueError, '0183'):
                gate.check_lock('kosmickrisp', lock, required)

    def test_runtime_manifest_tracks_the_venus_driver_patch_recipe(self):
        source = (gate.ROOT / 'scripts/build-runtime-guest').read_text()
        start = source.index('    write_component venus ')
        stop = source.index('    write_component dependencies ', start)
        published = set(re.findall(r'patches/mesa/[A-Za-z0-9_.-]+\.patch', source[start:stop]))
        required = {str(p.relative_to(gate.ROOT)) for p in
                    gate.recipe_patches('build-venus-guest')}
        self.assertFalse(required - published, sorted(required - published))

    def test_converter_builder_pins_match_reviewed_local_inputs(self):
        source = (gate.ROOT / "scripts/build-kosmickrisp-host").read_text()
        checked = 0
        for variable, relative in re.findall(r'^(\w+)="\$project_dir/([^"\n]+)"$', source, re.MULTILINE):
            expected = re.search(r'^' + variable + r'_sha256=([a-f0-9]{64})$', source, re.MULTILINE)
            path = gate.ROOT / relative
            if expected and path.is_file():
                self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), expected[1], relative)
                checked += 1
        self.assertGreaterEqual(checked, 5)

    def test_guest_artifact_follows_image_symlinks_and_rejects_cycles(self):
        with patch.object(gate.subprocess, 'run', side_effect=[
                SimpleNamespace(stdout='Type: symlink\nFast link dest: "libdril_dri.so"\n'),
                SimpleNamespace(stdout='Type: symlink\nFast link dest: "../libgallium.so"\n'),
                SimpleNamespace(stdout='Type: regular\n')]):
            result = gate.resolve_seed_path(Path('debugfs'), Path('seed'), '/opt/zink/dri/zink_dri.so')
            self.assertEqual(result, '/opt/zink/libgallium.so')
        with patch.object(gate.subprocess, 'run', return_value=SimpleNamespace(
                stdout='Type: symlink\nFast link dest: "loop"\n')):
            with self.assertRaisesRegex(ValueError, 'too many symbolic links'):
                gate.resolve_seed_path(Path('debugfs'), Path('seed'), '/opt/loop')

    def test_old_lock_cannot_claim_new_patch(self):
        required = gate.recipe_patches('build-venus-guest')
        with tempfile.TemporaryDirectory() as directory:
            lock = Path(directory) / 'build.lock'
            lock.write_text('\n'.join(gate.sha(p) for p in required if p.name[:4] != '0018'))
            with self.assertRaisesRegex(ValueError, '0018-venus-constructor-errors'):
                gate.check_lock('venus', lock, required)
            lock.write_text('\n'.join(gate.sha(p) for p in required))
            record = gate.check_lock('venus', lock, required)
            self.assertEqual(len(record['patches']), len(required))

    def test_artifact_bytes_must_match_lock(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / 'libdriver.dylib'
            binary.write_bytes(b'current build')
            manifest = root / 'artifacts.sha256'
            manifest.write_text(f'{gate.sha(binary)}  {binary.name}\n')
            gate.check_artifacts(manifest, root)
            binary.write_bytes(b'stale build')
            with self.assertRaisesRegex(ValueError, 'artifact changed'):
                gate.check_artifacts(manifest, root)

    def test_renderer_embedded_dependency_manifest_has_its_own_base(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            paths = [root / 'src/libvirglrenderer.1.dylib', root / 'server/virgl_render_server']
            for path in paths:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b'current renderer')
            lock = root / 'limen-artifacts.lock'
            lock.write_text('\n'.join(f'{gate.sha(p)}  {p}' for p in paths)
                            + '\n' + '0' * 64 + '  lib/EGL.framework/Versions/A/EGL\n')
            self.assertEqual(len(gate.check_renderer_artifacts(lock, root)), 2)
            paths[0].write_bytes(b'changed renderer')
            with self.assertRaisesRegex(ValueError, 'artifact missing or changed'):
                gate.check_renderer_artifacts(lock, root)

    def test_guest_record_rejects_missing_constructor_and_zink_map_fixes(self):
        pin = gate.re.search(r'guest_mesa_stable_revision=(\w+)',
                            (gate.ROOT / 'config/guest-mesa-stable.env').read_text())[1]
        def patches(builder, excluded):
            return [{'id': p.name, 'sha256': gate.sha(p)}
                    for p in gate.recipe_patches(builder) if p.name[:4] not in excluded]
        record = {'schema_version': 1, 'components': {
            'venus': {'source_revision': pin, 'patches': patches('build-venus-guest', ('0010',))},
            'zink': {'source_revision': pin, 'patches': patches('build-zink-guest', ('0004', '0006', '0009'))},
            'zink-desktop': {'patches': patches('build-zink-guest', ('0005', '0009', '0014'))},
        }}
        gate.check_guest_record(record)
        for component, number in (('venus', '0018'), ('zink', '0014')):
            old = copy.deepcopy(record)
            old['components'][component]['patches'] = [p for p in old['components'][component]['patches']
                                                       if not p['id'].startswith(number)]
            with self.assertRaisesRegex(ValueError, number):
                gate.check_guest_record(old)
        for change, message in [('source', 'unknown source'), ('desktop', '0006'), ('neptune', '0001')]:
            old = copy.deepcopy(record)
            if change == 'source':
                old['components']['venus']['source_revision'] = '0' * 40
            elif change == 'desktop':
                old['components']['zink-desktop']['patches'] = []
            else:
                old['components']['neptune'] = {'source_revision': gate.re.search(
                    r'write_component neptune ([a-f0-9]{40})',
                    (gate.ROOT / 'scripts/build-runtime-guest').read_text())[1], 'patches': []}
            with self.assertRaisesRegex(ValueError, message):
                gate.check_guest_record(old)
        old = copy.deepcopy(record)
        old['components']['proton'] = {'source_revision': '0' * 40}
        with self.assertRaisesRegex(ValueError, 'Proton: stale source pin'):
            gate.check_guest_record(old)
        old = copy.deepcopy(record)
        old['distribution_packages'] = {'libgl1-mesa-dri': {'Version': 'old'}}
        with self.assertRaisesRegex(ValueError, 'stale distribution graphics package'):
            gate.check_guest_record(old)


    def test_proton_patch_manifest_tracks_the_selected_bundle(self):
        pin = gate.re.search(r'guest_mesa_stable_revision=(\w+)',
                            (gate.ROOT / 'config/guest-mesa-stable.env').read_text())[1]
        def patches(builder, excluded):
            return [{'id': p.name, 'sha256': gate.sha(p)}
                    for p in gate.recipe_patches(builder) if p.name[:4] not in excluded]
        base = {'schema_version': 1, 'components': {
            'venus': {'source_revision': pin, 'patches': patches('build-venus-guest', ('0010', '0007', '0008'))},
            'zink': {'source_revision': pin, 'patches': patches('build-zink-guest', ('0004', '0006', '0009'))},
        }}
        script = (gate.ROOT / 'scripts/build-runtime-guest').read_text().replace('\\\n', ' ')
        all_paths = []
        for arguments in gate.re.findall(r'write_component_patches proton\s+([^\n]+)', script):
            all_paths += [gate.ROOT / p for p in gate.re.findall(r'patches/[\w./-]+\.patch', arguments)]
        pins = gate.re.findall(r'^\s*revision=([a-f0-9]{40})$',
                              (gate.ROOT / 'scripts/build-proton-guest').read_text(), gate.re.MULTILINE)
        for revision, omitted in zip(pins, ('0009', '0008')):
            with self.subTest(revision=revision):
                record = copy.deepcopy(base)
                wanted = [p for p in all_paths if not p.name.startswith(omitted)]
                record['components']['proton'] = {'source_revision': revision,
                    'patches': [{'id': p.name, 'sha256': gate.sha(p)} for p in wanted]}
                gate.check_guest_record(record)
                for prefix in ('0010', '0011', '0012', '0008' if omitted == '0009' else '0009'):
                    old = copy.deepcopy(record)
                    old['components']['proton']['patches'] = [
                        p for p in old['components']['proton']['patches'] if not p['id'].startswith(prefix)]
                    with self.assertRaisesRegex(ValueError, prefix):
                        gate.check_guest_record(old)
                wrong = copy.deepcopy(record)
                other = next(p for p in all_paths if p.name.startswith(omitted))
                wrong['components']['proton']['patches'].append({'id': other.name, 'sha256': gate.sha(other)})
                with self.assertRaisesRegex(ValueError, 'different source pin'):
                    gate.check_guest_record(wrong)


if __name__ == '__main__':
    unittest.main()
