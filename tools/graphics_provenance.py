#!/usr/bin/env python3
"""Fail closed on stale graphics patches before packaging host or guest bytes.

Existing component locks are build records, not proof that today's patch stack
was used. Compare their digests with the selected recipe, then verify the actual
artifacts. Paths in old locks may name another checkout; patch identity is its
repository-relative name and SHA-256, never its mtime or absolute directory.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import posixpath
import re
import subprocess
import tempfile
import tomllib

try:
    from tools.runtime_requirement import read_package_manifest
except ImportError:
    from runtime_requirement import read_package_manifest

ROOT = Path(__file__).resolve().parents[1]
HEX = re.compile(r"(?<![a-f0-9])[a-f0-9]{64}(?![a-f0-9])")

# Retired alternatives and explicit test builds aren't in the production recipe.
# Their hashes, when present, are still recorded by check_lock.
KK_NONDEFAULT_PATCHES = (
    '0014-placement-sparse-binding.patch', '0016-sparse-texel-buffers.patch',
    '0033-rgb32-uniform-texel-buffers.patch', '0037-upstream-linear-attachments.patch',
    '0038-linear-input-typed-read.patch', '0068-steamac-pre-render-unroll.patch',
    '0071-upstream-mip-tail-fixes-rebased.patch',
    '0173-skip-indirect-index-unroll-test.patch', '0176-triggered-gpu-capture.patch',
    '0177-capture-test-single-tess-draw.patch', '0178-capture-test-no-counter-heaps.patch',
    '0179-capture-test-no-metal-archives.patch',
)


def sha(path: Path) -> str:
    h = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            h.update(block)
    return h.hexdigest()


def tracked_patches() -> list[Path]:
    return [ROOT / name for name in subprocess.check_output(
        ['git', '-C', str(ROOT), 'ls-files', 'patches/*.patch'], text=True).splitlines()]


def recipe_patches(builder: str, exclude: tuple[str, ...] = ()) -> list[Path]:
    text = (ROOT / 'scripts' / builder).read_text()
    names = re.findall(r'patches/[A-Za-z0-9_./-]+\.patch', text)
    if builder == 'build-dxvk-compat':
        # The isolated proton-stable comparison profile requires its own output
        # directory and cannot be assembled as the shipping 3.1.1 component.
        # These backports belong to that comparison, not the default recipe.
        exclude += ('0005-dxvk-reject-unsupported-pipeline-statistics.patch',
                    '0008-dxvk-flush-cache-on-last-reference.patch')
    return list(dict.fromkeys(ROOT / name for name in names if Path(name).name not in exclude))


def check_lock(name: str, lock: Path, required: list[Path]) -> dict:
    text = lock.read_text()
    hashes = set(HEX.findall(text))
    missing = [str(p.relative_to(ROOT)) for p in required if sha(p) not in hashes]
    if missing:
        raise ValueError(f'{name}: stale build {lock}; rebuild with current patches: {", ".join(missing)}')
    patches = {str(p.relative_to(ROOT)): sha(p) for p in tracked_patches() if sha(p) in hashes}
    return {'lock_sha256': sha(lock), 'lock_text': text, 'patches': patches,
            'patch_set_sha256': hashlib.sha256(json.dumps(patches, sort_keys=True).encode()).hexdigest()}


def check_artifacts(manifest: Path, base: Path) -> dict:
    records = {}
    for line in manifest.read_text().splitlines():
        digest, name = line.split(maxsplit=1)
        path = Path(name.lstrip('*'))
        if not path.is_absolute():
            path = base / path
        if sha(path) != digest:
            raise ValueError(f'graphics artifact changed: {path}')
        records[str(path)] = digest
    if not records:
        raise ValueError(f'empty graphics artifact manifest: {manifest}')
    return records


def check_renderer_artifacts(lock: Path, directory: Path) -> dict:
    # The renderer lock embeds ANGLE's relative dependency manifest too.
    # Those bytes are verified by ANGLE's own component gate below.
    records = {}
    lines = lock.read_text().splitlines()
    for relative in ('src/libvirglrenderer.1.dylib', 'server/virgl_render_server'):
        path = directory / relative
        matches = [line.split(maxsplit=1)[0] for line in lines
                   if re.fullmatch(r'[a-f0-9]{64}  ' + re.escape(str(path)), line)]
        if len(matches) != 1 or sha(path) != matches[0]:
            raise ValueError(f'renderer artifact missing or changed: {path}')
        records[str(path)] = matches[0]
    return records


def host(virgl: Path, kk: Path, mvk: Path, cgl: Path | None = None) -> dict:
    runtime = ROOT / 'build/runtime'
    specs = [
        ('virglrenderer', virgl, 'limen-artifacts.lock', 'build-venus-host', ()),
        # 0014/0016/0033 are retired by the steamac sparse series; 0037/0038,
        # 0068 and 0071 are opt-in builds that default lanes leave out. A new
        # opt-in patch must be listed here, or every pinned KosmicKrisp build
        # reads as stale although no default lane applies it.
        ('kosmickrisp', kk, 'build.lock', 'build-kosmickrisp-host',
         KK_NONDEFAULT_PATCHES),
        ('moltenvk', mvk, 'build.lock', 'build-moltenvk-host', ()),
        ('angle', runtime / 'angle', 'build.lock', 'build-angle-host', ()),
        ('epoxy', runtime / 'epoxy-angle', 'build.lock', 'build-epoxy-angle-host', ()),
        ('dxmt', runtime / 'dxmt', 'build.lock', 'build-dxmt-host', ()),
        ('vulkan-loader', kk / 'loader', 'build.lock', 'build-vulkan-loader-host', ()),
    ]
    if cgl:
        specs.append(('virgl-cgl', cgl, 'build.lock', 'build-virgl-cgl-host', ()))
    result = {}
    for name, directory, lockname, builder, excluded in specs:
        required = recipe_patches(builder, excluded)
        if name == 'virglrenderer':
            required += [ROOT / 'tools/limen_compilation_policy.h',
                         ROOT / 'tools/limen_host_compilation_policy.h']
        if name == 'virgl-cgl':
            required += [p for p in tracked_patches() if p.parent.name == 'virglrenderer']
        # Optional diagnostic patches have no default path in the recipe.
        record = check_lock(name, directory / lockname, required)
        source_key = 'mesa_revision' if name == 'kosmickrisp' else (
            'loader_revision' if name == 'vulkan-loader' else 'revision')
        pin = re.search(rf'^{source_key}=([a-f0-9]{{40}})$',
                        (ROOT / 'scripts' / builder).read_text(), re.MULTILINE)
        if pin is None or pin[1] not in record['lock_text']:
            raise ValueError(f'{name}: build lock does not match current source pin')
        record['source_revision'] = pin[1]
        if name == 'virglrenderer':
            artifacts = check_renderer_artifacts(directory / lockname, directory)
        elif name == 'dxmt':
            artifact = directory / 'lib/libdxmt-native.dylib'
            digest = json.loads((directory / lockname).read_text())['artifact_sha256']
            if sha(artifact) != digest:
                raise ValueError(f'graphics artifact changed: {artifact}')
            artifacts = {str(artifact): digest}
        else:
            artifacts = check_artifacts(directory / 'artifacts.sha256', directory)
        record.update(artifacts=artifacts, builder=builder)
        result[name] = record
    return {'schema_version': 1, 'components': result}


GUEST_GRAPHICS = ('venus', 'zink', 'zink-desktop', 'neptune', 'proton',
                  'vkd3d-proton', 'wine-vkd3d', 'dxvk-compat', 'legacy-compat')


def check_guest_record(record: dict) -> None:
    components = record['components']
    if record.get('schema_version') != 1 or not {'venus', 'zink'} <= components.keys():
        raise ValueError('guest graphics provenance must identify Venus and Zink')
    venus = recipe_patches('build-venus-guest')
    stable_pin = re.search(
        r'guest_mesa_stable_revision=(\w+)', (ROOT / 'config/guest-mesa-stable.env').read_text())[1]
    baseline_pin = re.search(r'mesa_revision=([a-f0-9]{40})',
                             (ROOT / 'scripts/build-venus-guest').read_text())[1]
    pin = components['venus']['source_revision']
    if pin not in (stable_pin, baseline_pin):
        raise ValueError('guest Venus: unknown source revision; rebuild with the current pin')
    stable = pin == stable_pin
    omit = '0010-upstream-venus-tls-unload.patch' if stable else '0011-upstream-venus-sync-fd-signal-payload.patch'
    venus = [p for p in venus if p.name != omit and (
        'zink-desktop' in components or p.name[:4] not in ('0007', '0008'))]
    for name, component in components.items():
        if name == 'proton':
            allowed = set(re.findall(r'^\s*revision=([a-f0-9]{40})$',
                                     (ROOT / 'scripts/build-proton-guest').read_text(), re.MULTILINE))
            if component.get('source_revision') not in allowed:
                raise ValueError('guest Proton: stale source pin')
        if name == 'neptune':
            current = re.search(r'write_component neptune ([a-f0-9]{40})',
                                (ROOT / 'scripts/build-runtime-guest').read_text())[1]
            if component.get('source_revision') != current:
                raise ValueError('guest Neptune: stale source pin')
        hashes = {p['sha256'] for p in component.get('patches', [])}
        required = venus if name == 'venus' else []
        # The runtime assembler defines the frozen Proton/Neptune patch set,
        # including both Neptune ABIs. Do not consult a developer's in-progress
        # build-neptune-guest overrides when validating a frozen user runtime.
        if name not in ('venus', 'zink'):
            recipe = (ROOT / 'scripts/build-runtime-guest').read_text().replace('\\\n', ' ')
            for args in re.findall(r'write_component_patches ' + re.escape(name) + r'\s+([^\n]+)', recipe):
                required += [ROOT / p for p in re.findall(r'patches/[\w./-]+\.patch', args)]
        if name == 'proton':
            stable_proton = re.search(r'^revision=([a-f0-9]{40})$',
                (ROOT / 'scripts/build-proton-guest').read_text(), re.MULTILINE)[1]
            # These mutually exclusive cache fixes belong to different Proton
            # bundles; the manifest must not claim both were applied.
            omit_cache = ('0009-dxvk-seq-cst-cache-flush.patch'
                          if component['source_revision'] == stable_proton else
                          '0008-dxvk-flush-cache-on-last-reference.patch')
            required = [p for p in required if p.name != omit_cache]
            if any(p['id'] == omit_cache for p in component.get('patches', [])):
                raise ValueError('guest Proton: cache patch belongs to a different source pin')
        if name == 'zink':
            if component.get('source_revision') != pin:
                raise ValueError('guest Zink: source revision differs from the selected Mesa pin')
            required = recipe_patches('build-zink-guest')
            required = [p for p in required if p.name[:4] not in ('0004', '0006') and (
                not stable or p.name[:4] != '0009')]
        if name == 'dxvk-compat':
            required = recipe_patches('build-dxvk-compat')
            current = re.search(r'^revision=([a-f0-9]{40})$',
                                (ROOT / 'scripts/build-dxvk-compat').read_text(), re.MULTILINE)[1]
            if component.get('source_revision') != current:
                raise ValueError('guest compatibility DXVK: stale source pin')
        missing = [str(p.relative_to(ROOT)) for p in required if sha(p) not in hashes]
        if missing:
            raise ValueError(f'guest {name}: stale seed; missing current patches: {missing}')
        for patch in component.get('patches', []):
            candidates = [p for p in tracked_patches() if p.name == patch['id']]
            if len(candidates) != 1 or sha(candidates[0]) != patch['sha256']:
                raise ValueError(f'guest {name}: unknown or changed patch: {patch}')
    proton = components.get('proton', {})
    links = proton.get('submodules_lock_text', '')
    link_pins = proton.get('submodule_revisions', {})
    for name, path in (('wine-vkd3d', 'wine'), ('vkd3d-proton', 'vkd3d-proton')):
        if name in components and (links or link_pins):
            revision = re.search(r'^\s*([a-f0-9]{40}) ' + re.escape(path) + r' ', links, re.MULTILINE)
            pin = revision[1] if revision else link_pins.get(path)
            if components[name]['source_revision'] != pin:
                raise ValueError(f'guest {name}: source differs from the bundled Proton gitlink')
    if 'distribution_packages' in record:
        recipe = (ROOT / 'tools/runtime-arm64.Dockerfile').read_text()
        for name in ('libgl1-mesa-dri', 'mesa-vulkan-drivers', 'libvulkan1'):
            version = re.search(re.escape(name) + r'=([^\s\\]+)', recipe)[1]
            if record['distribution_packages'].get(name, {}).get('Version') != version:
                raise ValueError(f'guest {name}: stale distribution graphics package')


def guest_tree(stage: Path) -> dict:
    manifest = tomllib.loads((stage / 'usr/local/share/limen/runtime-manifest.toml').read_text())
    result = {}
    for name in GUEST_GRAPHICS:
        component = manifest.get('components', {}).get(name)
        if component is None:
            continue
        for artifact in component.get('artifacts', []):
            if sha(stage / artifact['path'].lstrip('/')) != artifact['sha256']:
                raise ValueError(f'guest {name}: artifact changed: {artifact["path"]}')
        result[name] = component
    backends = manifest.get('backends', {})
    for backend in backends.values():
        for artifact in backend.get('artifacts', []):
            if sha(stage / artifact['path'].lstrip('/')) != artifact['sha256']:
                raise ValueError(f'guest backend artifact changed: {artifact["path"]}')
    record = {'schema_version': 1, 'components': result, 'backends': backends}
    check_guest_record(record)
    for component in result.values():
        patches = {p['id']: p['sha256'] for p in component.get('patches', [])}
        component['patch_set_sha256'] = hashlib.sha256(json.dumps(patches, sort_keys=True).encode()).hexdigest()
    return record


def resolve_seed_path(debugfs: Path, seed: Path, guest: str) -> str:
    """Follow guest links inside ext4, without resolving them on the host."""
    path = posixpath.normpath('/' + guest.lstrip('/'))
    for _ in range(16):
        stat = subprocess.run([str(debugfs), '-R', f'stat {path}', str(seed)],
                              check=True, capture_output=True, text=True).stdout
        if not re.search(r'Type:\s+symlink\b', stat):
            return path
        fast = re.search(r'^Fast link dest: "(.*)"$', stat, re.MULTILINE)
        target = fast[1] if fast else subprocess.run(
            [str(debugfs), '-R', f'cat {path}', str(seed)], check=True,
            capture_output=True, text=True).stdout
        path = posixpath.normpath(posixpath.join(posixpath.dirname(path), target))
    raise ValueError(f'too many symbolic links in guest graphics artifact: {guest}')


def guest_seed(seed: Path) -> dict:
    # Read-only, offline, and small: extract only the signed manifest and its
    # graphics artifacts, not another full disk. The package gate separately
    # verifies the signature and complete desktop/runtime closure.
    debugfs = ROOT / 'build/runtime/ext4-tools/dev-bin/debugfs'
    with tempfile.TemporaryDirectory(prefix='limen-graphics-') as directory:
        stage = Path(directory)
        manifest = stage / 'usr/local/share/limen/runtime-manifest.toml'
        manifest.parent.mkdir(parents=True)
        def dump(guest: str, local: Path) -> None:
            local.parent.mkdir(parents=True, exist_ok=True)
            resolved = resolve_seed_path(debugfs, seed, guest)
            subprocess.run([str(debugfs), '-R', f'dump {resolved} {local}', str(seed)],
                           check=True, capture_output=True)
            if not local.is_file():
                raise ValueError(f'graphics seed missing {guest}')
        dump('/usr/local/share/limen/runtime-manifest.toml', manifest)
        data = tomllib.loads(manifest.read_text())
        for name in GUEST_GRAPHICS:
            for artifact in data.get('components', {}).get(name, {}).get('artifacts', []):
                dump(artifact['path'], stage / artifact['path'].lstrip('/'))
        for backend in data.get('backends', {}).values():
            for artifact in backend.get('artifacts', []):
                local = stage / artifact['path'].lstrip('/')
                if not local.exists():
                    dump(artifact['path'], local)
        record = guest_tree(stage)
        # Runtime manifests describe desired patches. Old Mesa reuse could
        # stamp those names onto older binaries, so also inspect the actual
        # embedded component build locks and their artifact manifests.
        known = {p.name: p for p in tracked_patches()}
        for name, prefix in (('venus', '/opt/limen/venus-guest'), ('zink', '/opt/limen/zink')):
            lock_path = stage / prefix.lstrip('/') / 'build.lock'
            artifact_path = lock_path.with_name('artifacts.sha256')
            for guest, local in ((prefix + '/build.lock', lock_path),
                                 (prefix + '/artifacts.sha256', artifact_path)):
                if not local.exists():
                    dump(guest, local)
            patches = list(record['components'][name].get('patches', []))
            if name == 'zink':
                patches += record['components'].get('zink-desktop', {}).get('patches', [])
            lock = check_lock('embedded guest ' + name, lock_path, [known[p['id']] for p in patches])
            if f"mesa_revision={record['components'][name]['source_revision']}" not in lock['lock_text']:
                raise ValueError(f'embedded guest {name}: source pin differs from manifest')
            hashes = dict((line.split(maxsplit=1)[1].lstrip('*'), line.split()[0])
                          for line in artifact_path.read_text().splitlines())
            required_artifacts = (
                [('lib/libvulkan_virtio.so', '/usr/lib/aarch64-linux-gnu/libvulkan_virtio.so'),
                 ('icd.d/virtio_icd.json', '/usr/share/vulkan/icd.d/virtio_icd.json')]
                if name == 'venus' else
                [(entry['path'].lstrip('/'), entry['path'])
                 for entry in record['components'][name]['artifacts']
                 if entry['path'].lstrip('/') in hashes])
            for relative, guest in required_artifacts:
                if sha(stage / guest.lstrip('/')) != hashes.get(relative):
                    raise ValueError(f'embedded guest {name}: build artifact mismatch: {guest}')
        for filename, key in (('build.lock', 'build_lock_text'),
                              ('submodules.lock', 'submodules_lock_text')):
            path = stage / 'opt/limen/proton' / filename
            if path.is_file():
                record['components']['proton'][key] = path.read_text()
        # Separate ARM64EC compatibility DLLs exist only in developer images.
        # If bundled, they must not be confused with Proton's own DXVK gitlink.
        compat_path = '/opt/limen/dxvk-compat/d3d11.dll'
        compat_stat = subprocess.run([str(debugfs), '-R', f'stat {compat_path}', str(seed)],
                                     check=True, capture_output=True, text=True).stdout
        compat_bundled = bool(re.search(r'Type:\s+(regular|symlink)\b', compat_stat))
        record['compatibility_dxvk_bundled'] = compat_bundled
        if compat_bundled:
            directory = ROOT / 'build/runtime/dxvk-compat'
            required = recipe_patches('build-dxvk-compat')
            lock = check_lock('compatibility DXVK', directory / 'build.lock', required)
            artifacts = check_artifacts(directory / 'artifacts.sha256', directory)
            revision = re.search(r'^revision=([a-f0-9]{40})$',
                                 (ROOT / 'scripts/build-dxvk-compat').read_text(), re.MULTILINE)[1]
            if f'dxvk_revision={revision}' not in lock['lock_text']:
                raise ValueError('compatibility DXVK build lock has a stale source pin')
            entries = []
            for filename in ('d3d11.dll', 'dxgi.dll'):
                guest = '/opt/limen/dxvk-compat/' + filename
                local = stage / guest.lstrip('/')
                dump(guest, local)
                digest = artifacts[str(directory / filename)]
                if sha(local) != digest:
                    raise ValueError(f'guest compatibility DXVK differs from current build: {guest}')
                entries.append({'path': guest, 'sha256': digest})
            patches = {p.name: sha(p) for p in required}
            record['components']['dxvk-compat'] = {
                'source_repository': 'https://github.com/doitsujin/dxvk',
                'source_revision': revision, 'build_lock_sha256': lock['lock_sha256'],
                'build_lock_text': lock['lock_text'],
                'patch_set_sha256': hashlib.sha256(json.dumps(patches, sort_keys=True).encode()).hexdigest(),
                'patches': [{'id': name, 'sha256': digest} for name, digest in patches.items()],
                'artifacts': entries,
            }
        # Distribution graphics have no Limen patches. Preserve their actual
        # package/source versions alongside the signed backend library hashes.
        status = stage / 'dpkg-status'
        dump('/var/lib/dpkg/status', status)
        packages = {}
        for paragraph in status.read_text().split('\n\n'):
            fields = dict(re.findall(r'^(Package|Source|Version): (.+)$', paragraph, re.MULTILINE))
            if fields.get('Package') in ('libgl1-mesa-dri', 'mesa-vulkan-drivers', 'libegl-mesa0', 'libgbm1', 'libvulkan1'):
                packages[fields['Package']] = fields
        record['distribution_packages'] = packages
        check_guest_record(record)
        return record


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='command', required=True)
    h = sub.add_parser('host')
    h.add_argument('--virgl', type=Path, required=True)
    h.add_argument('--kosmickrisp', type=Path, required=True)
    h.add_argument('--moltenvk', type=Path, required=True)
    h.add_argument('--cgl', type=Path)
    g = sub.add_parser('guest')
    g.add_argument('--seed', type=Path, required=True)
    pkg = sub.add_parser('package')
    pkg.add_argument('--package', type=Path, required=True)
    for p in (h, g, pkg):
        p.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    try:
        if args.command == 'host':
            record = host(args.virgl, args.kosmickrisp, args.moltenvk, args.cgl)
        elif args.command == 'guest':
            record = guest_seed(args.seed)
        else:
            manifest = read_package_manifest(args.package)
            record = manifest['graphics_provenance']
            check_guest_record(record)
            if ('compatibility_dxvk_bundled' not in record or not record.get('backends') or
                    record['compatibility_dxvk_bundled'] != ('dxvk-compat' in record['components']) or
                    not record.get('distribution_packages') or
                    not (record['components'].get('proton', {}).get('submodules_lock_text') or
                         record['components'].get('proton', {}).get('submodule_revisions'))):
                raise ValueError('package lacks complete guest graphics provenance; rebuild the package')
        args.output.write_text(json.dumps(record, indent=2, sort_keys=True) + '\n')
    except (OSError, ValueError, KeyError) as exc:
        parser.exit(1, f'Graphics provenance rejected: {exc}\n')


if __name__ == '__main__':
    main()
