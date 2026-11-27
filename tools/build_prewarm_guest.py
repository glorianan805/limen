#!/usr/bin/env python3
"""Build Limen's opt-in native AArch64 prewarm tools in a fresh disposable tree.

Uses an already-installed immutable ARM64 Docker toolchain. Reads pinned Git
objects without checking out or editing the shared upstream source. No GPU,
game, guest VM, source download, or implicit layer installation is performed.
Assisted-by: LLM. SPDX-License-Identifier: MIT
"""
import argparse
import datetime
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile

import msc_device_recording as recording
import msc_runtime_profile as runtime

ROOT = Path(__file__).resolve().parents[1]
# Existing native Debian trixie toolchain used by the CPU qualification.
# The image happens to be named limen-fex-builder locally; no FEX source is used.
DEFAULT_IMAGE = 'sha256:857e784602cccaf9309bea9ebf5f566181beb48e0990158b04e5225f0662297d'
SUBMODULES = {
    'cli/SPIRV-Cross': 'a0fba56c34a6700f1724bf9b751da5b488a3775c',
    'cli/SPIRV-Headers': '496543121ce6419f23d6fa5d7194ba66c36212d2',
    'cli/SPIRV-Tools': 'd7ca4efbbe36709fc49e1a102cdbe1d970d5eb7e',
    'cli/dirent': 'c885633e126a3a949ec0497273ec13e2c03e862c',
    'cli/volk': '8a2387afabdf1336f132e0a8bf38701df9838130',
    'rapidjson': '8f4c021fa2f1e001d2376095928fc0532adf2ae6',
}
RECIPE = (
    'tools/build_prewarm_guest.py', 'tools/msc_device_recording.py',
    'tools/msc_device_recording.cpp', 'tools/msc_device_recording.hpp',
    'tools/msc_capture_launch.h',
    'tools/msc_runtime_profile.py', 'tools/msc_runtime_profile.hpp.in',
    'tools/msc_guest_profile.py', 'tools/msc_guest_profile_layer.c',
)
BUILD_SCRIPT = """#!/bin/sh
set -eu
test "$(uname -m)" = aarch64
clang --version
cmake --version
ninja --version
export CFLAGS="-ffile-prefix-map=/src=/usr/src/fossilize -ffile-prefix-map=/build=/usr/src/fossilize-build -ffile-prefix-map=/capture=/usr/src/limen"
export CXXFLAGS="$CFLAGS"
cmake -S /src -B /build/cmake -G Ninja \\
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ \\
    '-DCMAKE_CXX_FLAGS_RELEASE=-O1 -DNDEBUG' \\
    -DFOSSILIZE_VULKAN_LAYER=ON -DFOSSILIZE_LAYER_CAPTURE_SIGSEGV=OFF \\
    -DFOSSILIZE_TESTS=OFF -DFOSSILIZE_REPLAYER_SPIRV_VAL=OFF
cmake --build /build/cmake --parallel "$1" --target fossilize-replay VkLayer_fossilize
clang $CFLAGS -std=c11 -O1 -fPIC -shared -Wl,-Bsymbolic -I/src/khronos -I/capture \\
    /capture/msc_guest_profile_layer.c -pthread -o /build/liblimen_msc_device_capture.so
readelf -d /build/cmake/cli/fossilize-replay
readelf -d /build/cmake/layer/libVkLayer_fossilize.so
readelf -d /build/liblimen_msc_device_capture.so
"""


def git(source, *args):
    return subprocess.check_output(['git', '-C', str(source), *args], text=True).strip()


def export_revision(source, revision, destination, archive):
    destination.mkdir(parents=True, exist_ok=True)
    with archive.open('xb') as output:
        subprocess.run(['git', '-C', str(source), 'archive', '--format=tar', revision],
                       stdout=output, check=True)
    try:
        with tarfile.open(archive) as stream:
            stream.extractall(destination, filter='data')
    finally:
        archive.unlink()


def image_identity(image):
    if not re.fullmatch(r'(?:sha256:[0-9a-f]{64}|[A-Za-z0-9_./:-]+@sha256:[0-9a-f]{64})', image):
        raise ValueError('builder image must be an immutable local ID or digest')
    result = subprocess.check_output(
        ['docker', 'image', 'inspect', image, '--format', '{{.Id}} {{.Architecture}} {{.Os}}'],
        text=True).strip().split()
    if len(result) != 3 or result[1:] != ['arm64', 'linux']:
        raise ValueError('builder image must already be installed for native ARM64 Linux')
    return dict(reference=image, local_id=result[0], architecture=result[1], os=result[2])


def prepare(source, registry, output, image):
    source, registry, output = source.resolve(), registry.resolve(), output.resolve()
    if not output.is_relative_to((ROOT / 'build/results').resolve()):
        raise ValueError('output must be a fresh directory under build/results')
    if output.exists():
        raise ValueError('refusing to overwrite an existing build/output directory')
    if any(':' in str(path) or '\n' in str(path) for path in (source, registry, output)):
        raise ValueError('build paths cannot contain colon or newline')
    if git(source, 'rev-parse', 'HEAD') != runtime.REVISION:
        raise ValueError('Fossilize checkout does not match the reviewed revision')
    pins = {}
    for row in git(source, 'ls-tree', '-r', runtime.REVISION).splitlines():
        metadata, path = row.split('\t', 1)
        mode, kind, revision = metadata.split()
        if mode == '160000':
            pins[path] = revision
    if pins != SUBMODULES:
        raise ValueError('Fossilize build submodule pins changed')
    runtime.registry(registry)
    output.mkdir(parents=True, exist_ok=False)  # also excludes concurrent builds
    profile = output / 'profile-preparation'
    capture = output / 'capture-preparation'
    profile_meta = runtime.prepare(source, registry, profile)
    capture_meta = recording.prepare(source, registry, capture)
    prepared = output / 'source'
    export_revision(source, runtime.REVISION, prepared, output / '.fossilize.tar')
    for path, revision in SUBMODULES.items():
        export_revision(source / path, revision, prepared / path, output / '.submodule.tar')
    # RapidJSON's nested gtest gitlink is test-only and outside this build
    # closure. Fossilize uses rapidjson/include, never RapidJSON's CMake project.
    for directory, meta in ((profile, profile_meta), (capture, capture_meta)):
        for name in meta['generated_files']:
            target = prepared / name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(directory / name, target)
    recipe = output / 'recipe'
    for name in RECIPE:
        target = recipe / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / name, target)
    shutil.copyfile(registry, recipe / 'vk.xml')
    build = output / 'build'
    build.mkdir()
    (build / 'build.sh').write_text(BUILD_SCRIPT)
    metadata = dict(schema=1, component='fossilize-prewarm', fossilize_revision=runtime.REVISION,
                    registry_sha256=runtime.REGISTRY, submodules=SUBMODULES, builder=image,
                    unix_abi='aarch64-linux-gnu', capture_default='off',
                    capture_modes=['pid', 'application'], launch_control='limen-capture-v1',
                    launch_max_devices=8, launch_max_foz_bytes_per_device=536870912,
                    launch_max_profile_bytes_per_device=1048576,
                    profile_schema='limen-vkCreateDevice-capture-v1', completion_schema=1,
                    runtime_profile='runtime-json', profile_check='cpu-only',
                    association='successful-vkCreateDevice',
                    source_recipe_files=list(RECIPE), recipe_copy='recipe/',
                    excluded_test_only_gitlink='rapidjson/thirdparty/gtest',
                    source=str(source), registry=str(registry), prepared_source=str(prepared),
                    prepared_at=datetime.datetime.now(datetime.timezone.utc).isoformat(),
                    compiled=False, gpu_run=False)
    (output / 'preparation.json').write_text(json.dumps(metadata, indent=2) + '\n')
    return metadata


def aarch64_elf(path):
    with path.open('rb') as stream:
        header = stream.read(64)
    if (len(header) != 64 or header[:6] != b'\x7fELF\x02\x01'
            or int.from_bytes(header[18:20], 'little') != 183):
        raise ValueError('prewarm artifact is not native AArch64 ELF: ' + str(path))




def lock_fields(metadata):
    return dict(schema=1, component='fossilize-prewarm', fossilize_revision=runtime.REVISION,
                registry_sha256=runtime.REGISTRY, builder_image=metadata['builder']['reference'],
                builder_image_id=metadata['builder']['local_id'], unix_abi='aarch64-linux-gnu',
                capture_default='off', capture_modes='pid,application', launch_control='limen-capture-v1',
                launch_max_devices=8, launch_max_foz_bytes_per_device=536870912,
                launch_max_profile_bytes_per_device=1048576,
                device_association='successful-vkCreateDevice',
                profile_schema='limen-vkCreateDevice-capture-v1', completion_schema=1,
                runtime_profile='runtime-json', profile_check='cpu-only')


def package_file(package, relative):
    path = package / relative
    current = package
    for part in Path(relative).parts:
        current /= part
        if current.is_symlink():
            raise ValueError('package path is a symlink: ' + relative)
    if not path.is_file():
        raise ValueError('package file is missing: ' + relative)
    return path


def package_json(package, relative):
    path = package_file(package, relative)
    if path.stat().st_size > 65536:
        raise ValueError('oversized package metadata: ' + relative)
    def pairs(items):
        value = {}
        for key, item in items:
            if key in value:
                raise ValueError('duplicate package metadata key: ' + key)
            value[key] = item
        return value
    def constant(_):
        raise ValueError('nonfinite package metadata')
    try:
        return json.loads(path.read_bytes(), object_pairs_hook=pairs, parse_constant=constant)
    except (UnicodeError, RecursionError) as error:
        raise ValueError('invalid package metadata') from error


def validate_package(package):
    """Admit an already-built component without Docker, compilation or Vulkan."""
    package = Path(os.path.abspath(package))
    if package.is_symlink() or not package.is_dir():
        raise ValueError('package root must be a real directory')
    metadata = package_json(package, 'build.json')
    expected = dict(schema=1, component='fossilize-prewarm', fossilize_revision=runtime.REVISION,
                    registry_sha256=runtime.REGISTRY, submodules=SUBMODULES,
                    unix_abi='aarch64-linux-gnu', capture_default='off',
                    capture_modes=['pid', 'application'], launch_control='limen-capture-v1',
                    launch_max_devices=8, launch_max_foz_bytes_per_device=536870912,
                    launch_max_profile_bytes_per_device=1048576,
                    profile_schema='limen-vkCreateDevice-capture-v1', completion_schema=1,
                    runtime_profile='runtime-json', profile_check='cpu-only',
                    association='successful-vkCreateDevice', source_recipe_files=list(RECIPE),
                    recipe_copy='recipe/', compiled=True, gpu_run=False, install_root='stage')
    if (not isinstance(metadata, dict) or any(metadata.get(k) != v for k, v in expected.items())
            or type(metadata.get('schema')) is not int
            or type(metadata.get('completion_schema')) is not int
            or metadata.get('compiled') is not True or metadata.get('gpu_run') is not False):
        raise ValueError('package metadata does not match the current pinned prewarm contract')
    image = metadata.get('builder')
    if (not isinstance(image, dict) or set(image) != {'reference', 'local_id', 'architecture', 'os'}
            or image['architecture'] != 'arm64' or image['os'] != 'linux'
            or not re.fullmatch(r'sha256:[0-9a-f]{64}', str(image['local_id']))
            or not re.fullmatch(r'(?:sha256:[0-9a-f]{64}|[A-Za-z0-9_./:-]+@sha256:[0-9a-f]{64})',
                                str(image['reference']))):
        raise ValueError('package builder image is not pinned native ARM64 Linux')
    if image['reference'].startswith('sha256:') and image['reference'] != image['local_id']:
        raise ValueError('package local builder image identity differs')
    for name in RECIPE:
        if package_file(package, 'recipe/' + name).read_bytes() != (ROOT / name).read_bytes():
            raise ValueError('package has stale recipe input: ' + name)
    # Registry contents are independently pinned by the parser preparation.
    runtime.registry(package_file(package, 'recipe/vk.xml'))
    install = 'stage/opt/limen/steam-compat/'
    layer_directory = install + 'prewarm/layers/'
    binaries = ('limen-fossilize-replay-exact', 'prewarm/layers/libVkLayer_fossilize.so',
                'prewarm/layers/liblimen_msc_device_capture.so')
    expected_artifacts = [str(Path(install + name).relative_to('stage')) for name in binaries]
    if metadata.get('artifacts') != expected_artifacts:
        raise ValueError('package artifact list differs from the private prewarm component')
    for name in binaries:
        path = package_file(package, install + name)
        aarch64_elf(path)
        if name == binaries[0] and not os.access(path, os.X_OK):
            raise ValueError('package replayer is not executable')
    manifests = recording.layer_manifests()
    for name, expected_manifest in manifests.items():
        if package_json(package, layer_directory + name) != expected_manifest:
            raise ValueError('package manifest is not the private explicit layer: ' + name)
    expected_files = set(binaries) | {'prewarm/layers/' + name for name in manifests}
    expected_files |= {'prewarm/build.lock', 'prewarm/build.json', 'prewarm/LICENSE.Fossilize'}
    install_path = package / install
    actual_files = {str(path.relative_to(install_path)) for path in install_path.rglob('*')
                    if path.is_file() or path.is_symlink()}
    if actual_files != expected_files:
        raise ValueError('package has unexpected or missing staged prewarm files')
    if package_json(package, install + 'prewarm/build.json') != metadata:
        raise ValueError('package/staged build metadata differs')
    lock = ''.join(f'{key}={value}\n' for key, value in lock_fields(metadata).items())
    if package_file(package, install + 'prewarm/build.lock').read_text() != lock:
        raise ValueError('package build.lock does not match its metadata')
    if not package_file(package, install + 'prewarm/LICENSE.Fossilize').stat().st_size:
        raise ValueError('package has no Fossilize licence notice')
    return dict(valid=True, component='fossilize-prewarm', stage=str(package / 'stage'),
                fossilize_revision=runtime.REVISION, capture_default='off',
                unix_abi='aarch64-linux-gnu')


def stage(output, metadata):
    package = output / 'stage/opt/limen/steam-compat'
    layers = package / 'prewarm/layers'
    layers.mkdir(parents=True, exist_ok=False)
    artifacts = {
        output / 'build/cmake/cli/fossilize-replay': package / 'limen-fossilize-replay-exact',
        output / 'build/cmake/layer/libVkLayer_fossilize.so': layers / 'libVkLayer_fossilize.so',
        output / 'build/liblimen_msc_device_capture.so': layers / 'liblimen_msc_device_capture.so',
    }
    for source, destination in artifacts.items():
        aarch64_elf(source)
        shutil.copyfile(source, destination)
        destination.chmod(0o755)
    for source in sorted((output / 'capture-preparation/layers').glob('*.json')):
        shutil.copyfile(source, layers / source.name)
    shutil.copyfile(output / 'source/LICENSE', package / 'prewarm/LICENSE.Fossilize')
    complete = metadata | dict(compiled=True, install_root='stage',
                               artifacts=[str(p.relative_to(output / 'stage')) for p in artifacts.values()],
                               native_cpu_qualification='separate tests; no GPU qualification')
    lock = lock_fields(metadata)
    (package / 'prewarm/build.lock').write_text(''.join(f'{key}={value}\n' for key, value in lock.items()))
    (package / 'prewarm/build.json').write_text(json.dumps(complete, indent=2) + '\n')
    (output / 'build.json').write_text(json.dumps(complete, indent=2) + '\n')
    return complete


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--source', type=Path, default=ROOT / 'build/upstream/fossilize')
    p.add_argument('--registry', type=Path, default=ROOT / 'build/upstream/vulkan-headers/registry/vk.xml')
    destination = p.add_mutually_exclusive_group(required=True)
    destination.add_argument('--output', type=Path)
    destination.add_argument('--validate-package', type=Path)
    p.add_argument('--image', default=DEFAULT_IMAGE, help='already-installed immutable ARM64 Docker image')
    p.add_argument('--jobs', type=int, default=4)
    p.add_argument('--prepare-only', action='store_true')
    a = p.parse_args()
    if a.validate_package:
        print(json.dumps(validate_package(a.validate_package)))
        return
    if not 1 <= a.jobs <= 64:
        p.error('--jobs must be between 1 and 64')
    output = a.output.resolve()
    identity = image_identity(a.image)
    metadata = prepare(a.source, a.registry, output, identity)
    if a.prepare_only:
        print(json.dumps(metadata))
        return
    command = ['docker', 'run', '--rm', '--network=none', '--platform', 'linux/arm64',
               '-v', str(output / 'source') + ':/src:ro',
               '-v', str(output / 'capture-preparation/capture') + ':/capture:ro',
               '-v', str(output / 'build') + ':/build',
               a.image, 'sh', '/build/build.sh', str(a.jobs)]
    with (output / 'native-build.log').open('x') as log:
        subprocess.run(command, stdout=log, stderr=subprocess.STDOUT, check=True)
    complete = stage(output, metadata)
    validate_package(output)
    print(json.dumps(dict(output=str(output), stage=str(output / 'stage'),
                          compiled=complete['compiled'], unix_abi=complete['unix_abi'],
                          capture_default=complete['capture_default'])))


if __name__ == '__main__':
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        raise SystemExit('prewarm builder: ' + str(error)) from error
