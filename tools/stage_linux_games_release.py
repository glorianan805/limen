"""Prepare versioned Linux Games assets and complete corresponding source.

Runs after build-linux-games. It never contacts a publication service.
"""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tarfile
from public_material import provenance
from linux_games_source import repack_gcc_source, verify_dsc


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def archive(root, target):
    temporary = target.with_suffix('')
    with tarfile.open(temporary, 'w', format=tarfile.GNU_FORMAT) as tar:
        for path in sorted(root.rglob('*')):
            info = tar.gettarinfo(path, arcname=str(path.relative_to(root)))
            info.uid = info.gid = info.mtime = 0
            info.uname = info.gname = ''
            if info.isfile():
                with path.open('rb') as stream:
                    tar.addfile(info, stream)
            else:
                tar.addfile(info)
    subprocess.run(['zstd', '-q', '-f', '-T1', '-10', str(temporary), '-o', str(target)], check=True)
    temporary.unlink()


def stage(project, out, version):
    assert version > 0
    release = out / 'release'
    release.mkdir(exist_ok=True)
    source = out / 'corresponding-source'
    if source.exists():
        shutil.rmtree(source)
    source.mkdir()
    for name in ('upstream', 'patches', 'tools', 'config', 'guest-helpers'):
        (source / name).mkdir()
    artifact = json.loads((out / 'artifact.json').read_text())
    binary_name = f'limen-linux-games-{version}.tar.zst'
    assert digest(out / 'linux-games.tar.zst') == artifact['sha256']
    shutil.copy2(out / 'linux-games.tar.zst', release / binary_name)
    mesa = out / 'venus-source/build/source'
    subprocess.run(['git', '-C', str(mesa), 'archive', '--format=tar',
                    '-o', str(source / 'upstream/mesa.tar'), artifact['mesa_revision']], check=True)
    patches = []
    for line in (out / 'source.inputs').read_text().splitlines():
        fields = line.split(None, 1)
        if len(fields) == 2 and '/patches/mesa/' in fields[1]:
            path = Path(fields[1])
            assert digest(path) == fields[0]
            patches.append(path)
    patches += [project / 'patches/mesa' / name for name in (
        '0005-zink-update-pipeline-on-vertex-elements-change.patch',
        '0014-tc-failed-buffer-map.patch', '0009-upstream-zink-ordered-read-sync.patch')]
    for path in patches:
        shutil.copy2(path, source / 'patches' / path.name)
    (source / 'patches/series').write_text(''.join(p.name + '\n' for p in patches))
    for name in ('build_linux_games.py', 'linux_games_ldconfig.c', 'linux-games-builder.Dockerfile',
                 'debian-trixie.sources', 'limen_compilation_policy.h', 'limen_frame_timeline.h'):
        shutil.copy2(project / 'tools' / name, source / 'tools' / name)
    shutil.copy2(out / 'wayland-egl/wayland-egl-backend.h', source / 'upstream')
    shutil.copytree(out / 'debian-source', source / 'debian-source')
    for dsc in (source / 'debian-source').glob('*.dsc'):
        verify_dsc(dsc)
    repack_gcc_source(source / 'debian-source')
    shutil.copy2(project / 'tools/linux_games_source.py', source / 'tools')
    for name in ('packages.lock', 'packages.sha256.json', 'shipped-packages.json',
                 'artifact.json', 'elf-closure.json'):
        shutil.copy2(out / name, source / name)
    (source / 'artifact.json').write_text(json.dumps(provenance(artifact), indent=2, sort_keys=True) + '\n')
    for name in ('limen-steam', 'limen-steam-policy', 'limen-steam-builds'):
        shutil.copy2(project / 'guest/runtime' / name, source / 'guest-helpers' / name)
    for name in ('steam-runtime-packages.json', 'online-multiplayer.toml'):
        shutil.copy2(project / 'config' / name, source / 'config' / name)
    for name in ('LICENSE', 'LICENSE-MIT', 'LICENSE-APACHE'):
        shutil.copy2(project / name, source / name)
    (source / 'BUILD.txt').write_text(
        'Linux Games ' + str(version) + '\n\n'
        'Run ./reproduce.sh from this directory on macOS or Linux with Docker\n'
        'and zstd installed. All build executables run as Linux ARM64.\n'
        'The pinned Debian snapshot supplies build tools and binary sysroots;\n'
        'packages.lock and packages.sha256.json record versions and hashes.\n'
        'debian-source contains the complete source packages for shipped Debian\n'
        'binaries, including original tarballs, Debian changes and .dsc records.\n'
        'Use dpkg-source -x FILE.dsc to reconstruct each Debian source tree.\n'
        'GCC source is repacked to omit one unrelated Go ELF core test fixture\n'
        'containing an upstream environment credential pair. All program\n'
        'source for the shipped GCC runtime libraries is unchanged. Its unsigned\n'
        '.dsc has updated checksums; original signed metadata and exact original\n'
        'and repacked hashes are in debian-source/SOURCE-REPACKS.json and\n'
        'debian-source/original-records/. No original credential bytes are supplied.\n'
        'upstream/mesa.tar is the pristine pinned revision; patches/series and\n'
        'the two Limen headers reconstruct the exact driver source.\n'
        'The Wayland interface header is included and hash-checked by the builder.\n'
        'Mesa is MIT and other permissive licences; Debian copyright notices\n'
        'in the binary package identify each component and its licence.\n'
        'No FEX executable or Steam/game content is included. FEX itself is\n'
        'supplied by Steam; the ARM64 libraries here are its system dependencies.\n'
        'guest-helpers contains the matching Limen integration source, delivered\n'
        'in the separately signed main runtime. Windows remains the default.\n')
    reproduce = source / 'reproduce.sh'
    reproduce.write_text('''#!/bin/sh
set -eu
cd "$(dirname "$0")"
shasum -a 256 -c SHA256SUMS
test ! -e build || { echo 'Choose a clean extracted source directory.' >&2; exit 1; }
mkdir -p build/mesa build/output
tar -xf upstream/mesa.tar -C build/mesa
git -C build/mesa init -q
while IFS= read -r patch; do
    git -C build/mesa apply "../../patches/$patch"
done < patches/series
cp tools/limen_compilation_policy.h tools/limen_frame_timeline.h build/mesa/src/virtio/vulkan/
docker build --platform linux/arm64 -t limen-linux-games-reproduce -f tools/linux-games-builder.Dockerfile tools
docker run --rm --platform linux/arm64 -v "$PWD/build/mesa:/src:ro" -v "$PWD/build/output:/out" \\
    -v "$PWD/tools/build_linux_games.py:/builder.py:ro" \\
    -v "$PWD/tools/linux_games_ldconfig.c:/linux_games_ldconfig.c:ro" \\
    -v "$PWD/LICENSE-MIT:/limen-license:ro" limen-linux-games-reproduce python3 /builder.py
python3 -c 'import json; assert json.load(open("artifact.json")) == json.load(open("build/output/artifact.json"))'
cmp packages.lock build/output/packages.lock
cmp packages.sha256.json build/output/packages.sha256.json
''')
    reproduce.chmod(0o755)
    lock = {'schema_version': 1, 'package_version': version,
            'mesa_revision': artifact['mesa_revision'],
            'source_inputs_sha256': digest(out / 'source.inputs'),
            'ordered_patches': [{'path': 'patches/' + p.name, 'sha256': digest(p)} for p in patches],
            'recipes': {str(p.relative_to(source)): digest(p) for p in sorted((source / 'tools').iterdir())},
            'debian_sources': {str(p.relative_to(source / 'debian-source')): digest(p)
                               for p in sorted((source / 'debian-source').rglob('*')) if p.is_file()}}
    (source / 'build.lock.json').write_text(json.dumps(lock, indent=2, sort_keys=True) + '\n')
    records = {str(p.relative_to(source)): digest(p) for p in sorted(source.rglob('*')) if p.is_file()}
    (source / 'SHA256SUMS').write_text(''.join(f'{h}  {name}\n' for name, h in records.items()))
    archive(source, release / f'limen-linux-games-{version}-source.tar.zst')
    notices = out / 'root/usr/share/doc'
    texts = [f'Linux Games {version} — third-party licences\n',
             'Corresponding source accompanies this package in the -source archive.\n',
             'No FEX, Steam or game executable is distributed in this package.\n']
    for path in sorted(notices.rglob('*')):
        if path.is_file() and ('copyright' in path.name.lower() or 'license' in path.name.lower()
                               or 'linux-games/common-licenses/' in str(path.relative_to(notices))
                               or 'linux-games/Mesa-licenses/' in str(path.relative_to(notices))):
            texts += ['\n===== ' + str(path.relative_to(notices)) + ' =====\n', path.read_text()]
    (release / f'limen-linux-games-{version}-licences.txt').write_text(''.join(texts))
    (release / 'SHA256SUMS').write_text(''.join(f'{digest(p)}  {p.name}\n' for p in sorted(release.glob('limen-linux-games-*'))))
    (release / 'RELEASE-NOTES.txt').write_text(
        f'Linux Games {version}\n\n'
        'Optional Linux graphics support for Limen. Windows remains the default.\n'
        'Includes x86-64 and i386 Mesa Venus/Zink drivers and their system libraries.\n'
        'Limen verifies the pinned package size and SHA-256 before installation.\n'
        'Native Teeworlds and Team Fortress 2 have menu screening only.\n'
        'Protected online play is not qualified.\n'
        'Corresponding source and licence notices are included as separate assets.\n')
    relative = out.relative_to(project)
    asset_paths = ' '.join(str(relative / 'release' / name) for name in (
        binary_name, f'limen-linux-games-{version}-source.tar.zst',
        f'limen-linux-games-{version}-licences.txt'))
    url = (f'https://github.com/<public-owner>/<public-repo>/releases/download/'
           f'linux-games-{version}/{binary_name}')
    (release / 'PUBLISH.md').write_text(
        f'# Linux Games {version}\n\n'
        'Run from the Limen checkout after replacing the public repository placeholder.\n'
        'Published tags and assets are immutable. A later package uses a new tag\n'
        'and reaches users through a signed app update.\n\n'
        '```sh\n'
        f"gh release create linux-games-{version} --repo '<public-owner>/<public-repo>' "
        f"--title 'Linux Games {version}' --notes-file {relative}/release/RELEASE-NOTES.txt {asset_paths}\n"
        '```\n\n'
        'Then build the signed app with that exact asset URL:\n\n'
        '```sh\n'
        f"LIMEN_LINUX_GAMES_URL='{url}' {relative}/build-signed-app\n"
        '```\n')
    return release


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    parser.add_argument('--version', type=int, default=1)
    args = parser.parse_args()
    print(stage(Path(__file__).resolve().parents[1], args.output.resolve(), args.version))
