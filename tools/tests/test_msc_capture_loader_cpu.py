#!/usr/bin/env python3
"""Actual Vulkan loader + synthetic ICD; no hardware driver, VM or GPU."""
import argparse
import json
import os
from pathlib import Path
import platform
import re
import resource
import shutil
import subprocess

from test_msc_device_recording_cpu import entries

ROOT = Path(__file__).resolve().parents[2]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--source', type=Path, required=True)
    p.add_argument('--build', type=Path, required=True)
    p.add_argument('--capture', type=Path, required=True)
    p.add_argument('--headers', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    a = p.parse_args()
    if platform.system() != 'Linux' or platform.machine() not in ('aarch64', 'arm64'):
        p.error('native AArch64 Linux SDK required')
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    source, build, capture = a.source.resolve(), a.build.resolve(), a.capture.resolve()
    output = a.output.resolve()
    if not output.is_relative_to((ROOT / 'build/results').resolve()):
        p.error('output must be a fresh disposable below build/results')
    output.mkdir(parents=True, exist_ok=False)
    layers = output / 'layers'
    layers.mkdir()
    app = output / 'loader-cpu-app'
    icd = output / 'liblimen_cpu_icd.so'
    commands = [
        ['clang++', '-std=c++14', '-O0', '-g', '-I' + str(source), '-I' + str(source / 'khronos'),
         str(ROOT / 'tools/tests/msc_device_recording_cpu.cpp'), str(build / 'libfossilize.a'),
         str(build / 'libminiz.a'), '-pthread', '-ldl', '-o', str(app)],
        ['clang++', '-std=c++14', '-O0', '-g', '-shared', '-fPIC', '-Wl,-Bsymbolic',
         '-I' + str(a.headers.resolve()), str(ROOT / 'tools/tests/msc_capture_cpu_icd.cpp'), '-o', str(icd)],
        ['clang', '-std=c11', '-O1', '-shared', '-fPIC', '-Wl,-Bsymbolic',
         '-DLIMEN_MSC_PROFILE_CPU_CONTROL=1', '-I' + str(source / 'khronos'), '-I' + str(capture),
         str(capture / 'msc_guest_profile_layer.c'), '-pthread',
         '-o', str(layers / 'liblimen_msc_device_capture.so')],
    ]
    for index, command in enumerate(commands):
        result = subprocess.run(command, capture_output=True, text=True, timeout=60)
        (output / f'compile-{index}.log').write_text(result.stdout + result.stderr)
        if result.returncode:
            raise SystemExit(result.stderr)
    shutil.copyfile(build / 'layer/libVkLayer_fossilize.so', layers / 'libVkLayer_fossilize.so')
    for name in ('VkLayer_LIMEN_device_fossilize.json', 'VkLayer_LIMEN_msc_device_capture.json'):
        shutil.copyfile(capture.parent / 'layers' / name, layers / name)
    manifest = output / 'cpu-icd.json'
    manifest.write_text(json.dumps(dict(file_format_version='1.0.0', ICD=dict(
        library_path=str(icd), api_version='1.3.0'))))
    loader = Path('/usr/lib/aarch64-linux-gnu/libvulkan.so.1')
    if not loader.is_file():
        raise SystemExit('SDK Vulkan loader unavailable; no substitute ICD or driver allowed')

    clean = {key: value for key, value in os.environ.items()
             if not key.startswith(('VK_', 'LIMEN_FOSSILIZE_CAPTURE_', 'MESA_VK_'))
             and key not in ('LIMEN_MSC_DEVICE_CAPTURE_DIR', 'LIMEN_MSC_CAPTURE_SESSION',
                             'LD_PRELOAD', 'FOSSILIZE_DUMP_SYNC', 'FOSSILIZE_DUMP_SIGSEGV',
                             'FOSSILIZE_PRECOMPILE_QA')}
    cases = [
        ('ordered', 'VK_LAYER_fossilize:VK_LAYER_LIMEN_msc_device_capture', 2, None),
        ('reversed', 'VK_LAYER_LIMEN_msc_device_capture:VK_LAYER_fossilize', 0, None),
        ('disabled', '', 0, None),
    ]
    cases += [(name, 'VK_LAYER_fossilize:VK_LAYER_LIMEN_msc_device_capture', 2, name)
              for name in ('null-names', 'null-engine', 'empty-names', 'api-zero', 'api-10', 'no-app')]
    results = []
    for name, order, expected_count, metadata in cases:
        case = output / name
        bound = case / 'devices'
        bound.mkdir(parents=True, mode=0o700)
        session = 'capture-' + 'b' * 32
        control = bound / 'launch.control'
        control.write_text('limen-capture-v1\n' + session + '\n230410\nkosmickrisp\n8\n536870912\n')
        control.chmod(0o600)
        environment = dict(clean, VK_DRIVER_FILES=str(manifest), VK_LAYER_PATH=str(layers),
                           VK_INSTANCE_LAYERS=order, VK_LOADER_DEBUG='all', LD_DEBUG='libs',
                           VK_LOADER_LAYERS_DISABLE='~implicit~',
                           LIMEN_FOSSILIZE_CAPTURE_MODE='application',
                           LIMEN_FOSSILIZE_CAPTURE_DIR=str(bound),
                           LIMEN_FOSSILIZE_CAPTURE_APPID='230410', LIMEN_FOSSILIZE_CAPTURE_LANE='kosmickrisp',
                           LIMEN_MSC_CAPTURE_SESSION=session)
        if metadata:
            environment['LIMEN_CPU_APPLICATION_CASE'] = metadata
        run = subprocess.run([str(app), str(loader), 'unused', 'loader'], cwd=case,
                             env=environment, capture_output=True, text=True, timeout=20)
        (case / 'run.log').write_text(run.stdout + run.stderr)
        if run.returncode:
            raise AssertionError(f'{name}: loader CPU fixture exited {run.returncode}; see {case}/run.log')
        assert 'CPU_LOADER_DRIVER Limen CPU synthetic ICD; no GPU' in run.stdout
        assert 'LIMEN_CPU_ICD_INSTANCE no-GPU' in run.stderr
        loaded = [str(Path(path.strip()).resolve()) for path in
                  re.findall(r'calling init:\s+([^\n]+)', run.stderr)]
        assert str(icd.resolve()) in loaded
        assert str(loader.resolve()) in loaded
        if order:
            assert str((layers / 'liblimen_msc_device_capture.so').resolve()) in loaded
            assert str((layers / 'libVkLayer_fossilize.so').resolve()) in loaded
        expected = {row['module_hash']: row for row in
                    (json.loads(line.removeprefix('CPU_DEVICE ')) for line in run.stdout.splitlines()
                     if line.startswith('CPU_DEVICE '))}
        receipts = sorted(bound.glob('device-*/complete.json'))
        assert len(receipts) == expected_count, (name, len(receipts), expected_count)
        associations = []
        for marker in receipts:
            receipt = json.loads(marker.read_text())
            profile = json.loads((marker.parent / 'profile.json').read_text())
            shaders = [key for tag, key, _ in entries(marker.parent / 'recording.foz') if tag == 4]
            assert len(shaders) == 1
            row = expected[shaders[0]]
            assert profile['synthetic'] is True and profile['complete'] is True
            assert profile['vkCreateDevice_result'] == 0 and profile['session'] == session
            assert profile['schema'] == 2
            app_info = profile['application']
            if metadata == 'null-names':
                assert app_info['name'] is None and app_info['engine'] is None
            elif metadata == 'null-engine':
                assert app_info['engine'] is None
            elif metadata == 'empty-names':
                assert app_info['name'] == '' and app_info['engine'] == ''
            elif metadata == 'api-zero':
                assert app_info['api_version'] == 0
            elif metadata == 'api-10':
                assert app_info['api_version'] == 1 << 22
            elif metadata == 'no-app':
                assert app_info == dict(present=False, name=None, engine=None,
                                        version=0, engine_version=0, api_version=0)
            assert profile['process']['pid'] == receipt['pid'] == row['pid']
            assert profile['device']['core_features']['geometryShader'] == row['geometry']
            assert receipt['association'] == 'successful-vkCreateDevice'
            associations.append(dict(device=receipt['device_token'], geometry=row['geometry'], shader=shaders[0]))
        results.append(dict(name=name, passed=True, completed=len(receipts),
                            configured_layers=order, loaded_libraries=loaded,
                            associations=associations))
    summary = dict(schema=1, tests=len(results), passed=len(results), gpu_run=False,
                   vulkan_loader=str(loader.resolve()), driver='synthetic CPU ICD only',
                   synthetic_profiles=True, cases=results)
    (output / 'results.json').write_text(json.dumps(summary, indent=2) + '\n')
    print(json.dumps(summary))


if __name__ == '__main__':
    main()
