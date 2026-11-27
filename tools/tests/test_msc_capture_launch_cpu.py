#!/usr/bin/env python3
"""Native CPU coverage of application-scoped shared capture reservations."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import platform
import subprocess

from test_msc_device_recording_cpu import entries

ROOT = Path(__file__).resolve().parents[2]


def automatic_cases(binary, capture_library, fossil_library, output):
    """Exercise the real paired layers in separate native OS processes."""
    clean = {key: value for key, value in os.environ.items()
             if not key.startswith('LIMEN_FOSSILIZE_CAPTURE_')
             and key not in ('LIMEN_MSC_DEVICE_CAPTURE_DIR', 'LIMEN_MSC_CAPTURE_SESSION',
                             'LD_PRELOAD', 'FOSSILIZE_DUMP_SYNC', 'FOSSILIZE_DUMP_SIGSEGV',
                             'FOSSILIZE_PRECOMPILE_QA')}
    results = []

    def run_case(name, modes, expected_closed, expected_slots, *, parallel=False,
                 extra=None, control=None, mutation=None):
        case = output / name
        bound, raw = case / 'bound', case / 'unused-raw'
        bound.mkdir(parents=True, mode=0o700)
        raw.mkdir(mode=0o700)
        session = 'capture-' + 'a' * 32
        expected_control = 'limen-capture-v1\n' + session + '\n230410\nkosmickrisp\n8\n536870912\n'
        marker = bound / 'launch.control'
        marker.write_text(expected_control if control is None else control)
        marker.chmod(0o600)
        if mutation:
            mutation(marker)
        environment = dict(clean, LIMEN_FOSSILIZE_CAPTURE_MODE='application',
                           LIMEN_FOSSILIZE_CAPTURE_DIR=str(bound),
                           LIMEN_FOSSILIZE_CAPTURE_APPID='230410',
                           LIMEN_FOSSILIZE_CAPTURE_LANE='kosmickrisp',
                           LIMEN_MSC_DEVICE_CAPTURE_DIR=str(raw),
                           LIMEN_MSC_CAPTURE_SESSION=session, LD_DEBUG='libs')
        environment.update(extra or {})

        def child(item):
            index, mode = item
            run = subprocess.run([str(binary), str(capture_library), str(fossil_library), mode],
                                 cwd=case, env=environment, capture_output=True, text=True, timeout=30)
            (case / f'child-{index}.log').write_text(run.stdout + run.stderr)
            if run.returncode or 'libvulkan' in run.stderr.lower():
                raise AssertionError(f'{name}/{index}: exit={run.returncode}; unexpected Vulkan loader')
            return [json.loads(line.removeprefix('CPU_DEVICE ')) for line in run.stdout.splitlines()
                    if line.startswith('CPU_DEVICE ')]

        items = list(enumerate(modes))
        if parallel:
            with ThreadPoolExecutor(max_workers=len(items)) as pool:
                outputs = list(pool.map(child, items))
        else:
            outputs = [child(item) for item in items]
        expected = {(row['pid'], row['module_hash']): row for rows in outputs for row in rows}
        receipts = sorted(bound.glob('device-*/complete.json'))
        reservations = sorted(bound.glob('.reserve-*'))
        assert len(receipts) == expected_closed, (name, len(receipts), expected_closed)
        assert len(reservations) == expected_slots, (name, len(reservations), expected_slots)
        assert not list(raw.iterdir()), 'application mode wrote an unreserved raw profile'
        pids, profiles, total_bytes = set(), [], 0
        for receipt_path in receipts:
            receipt = json.loads(receipt_path.read_text())
            directory = receipt_path.parent
            profile = json.loads((directory / 'profile.json').read_text())
            records = entries(directory / 'recording.foz')
            shaders = [key for tag, key, _ in records if tag == 4]
            assert len(shaders) == 1
            row = expected[(receipt['pid'], shaders[0])]
            assert profile['synthetic'] is True and profile['complete'] is True
            assert profile['session'] == session and profile['vkCreateDevice_result'] == 0
            assert profile['application']['name'] == 'cpu-fixture.exe'
            assert profile['process']['pid'] == receipt['pid']
            assert profile['device']['core_features']['geometryShader'] == row['geometry']
            assert receipt['device_token'] == directory.name
            slot = int(receipt['device_token'].rsplit('-', 1)[1])
            assert 1 <= slot <= 8
            assert (bound / f'.reserve-{slot}').read_text() == str(receipt['pid']) + '\n'
            assert receipt['profile_bytes'] == (directory / 'profile.json').stat().st_size <= 1024**2
            assert receipt['database_bytes'] == (directory / 'recording.foz').stat().st_size <= 512 * 1024**2
            assert receipt['database_entries'] == len(records)
            assert receipt['association'] == 'successful-vkCreateDevice' and receipt['closed'] is True
            pids.add(receipt['pid'])
            profiles.append(dict(device=receipt['device_token'], geometry=row['geometry']))
        for path in bound.glob('device-*/*'):
            if path.name == 'profile.json':
                assert path.stat().st_size <= 1024**2
            elif path.name == 'recording.foz':
                assert path.stat().st_size <= 512 * 1024**2
            total_bytes += path.stat().st_size
        assert len(list(bound.glob('device-*'))) <= len(reservations) <= 8
        # Receipts have a separate tiny fixed bound; payload reservations are
        # eight*(512MiB FOZ + 1MiB profile), regardless of child process count.
        assert total_bytes <= 8 * (513 * 1024**2 + 16384)
        if name == 'application-concurrent-children':
            assert len(pids) >= 2
        results.append(dict(name=name, passed=True, completed=len(receipts),
                            reservations=len(reservations), captured_processes=len(pids),
                            payload_and_receipt_bytes=total_bytes, associations=profiles,
                            vulkan_loader_seen=False))

    run_case('application-two-devices', ['two-devices'], 2, 2)
    run_case('application-wildcard', ['wildcard'], 1, 1)
    run_case('application-concurrent-children', ['two-devices'] * 8, 8, 8, parallel=True)
    run_case('application-crash-reservations', ['abort'] * 8 + ['two-devices'], 0, 8)
    run_case('application-failed-reservations', ['failed-create'] * 8 + ['two-devices'], 0, 8)
    run_case('application-oversized-profile', ['oversized-profile'], 0, 1)
    run_case('application-incomplete-profile', ['unknown-pnext'], 0, 1)
    run_case('application-wrong-name', ['wrong-app'], 0, 0)
    run_case('application-no-bridge', ['no-bridge'], 0, 0)
    run_case('application-conflicting-pid', ['two-devices'], 0, 0,
             extra={'LIMEN_FOSSILIZE_CAPTURE_PID': '1'})
    run_case('application-invalid-mode', ['two-devices'], 0, 0,
             extra={'LIMEN_FOSSILIZE_CAPTURE_MODE': 'unknown'})
    run_case('application-context-mismatch', ['two-devices'], 0, 0,
             extra={'LIMEN_FOSSILIZE_CAPTURE_APPID': '230411'})
    portable = 'exe-' + 'b' * 64
    portable_control = 'limen-capture-v1\ncapture-' + 'a' * 32 + '\n' + portable + '\nkosmickrisp\n8\n536870912\n'
    run_case('application-portable-title', ['two-devices'], 2, 2,
             extra={'LIMEN_FOSSILIZE_CAPTURE_APPID': portable}, control=portable_control)
    run_case('application-portable-control-mismatch', ['two-devices'], 0, 0,
             extra={'LIMEN_FOSSILIZE_CAPTURE_APPID': 'exe-' + 'c' * 64}, control=portable_control)
    run_case('application-noncanonical-title', ['two-devices'], 0, 0,
             extra={'LIMEN_FOSSILIZE_CAPTURE_APPID': '0230410'})
    run_case('application-missing-control', ['two-devices'], 0, 0, mutation=lambda p: p.unlink())
    run_case('application-public-control', ['two-devices'], 0, 0, mutation=lambda p: p.chmod(0o644))
    run_case('application-invalid-control', ['two-devices'], 0, 0, control='untrusted control\n')
    run_case('application-byte-budget', ['two-devices'], 0, 2,
             extra={'LIMEN_FOSSILIZE_CAPTURE_MAX_BYTES': '64'})
    return results


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--binary', type=Path, required=True)
    p.add_argument('--capture-layer', type=Path, required=True)
    p.add_argument('--fossilize-layer', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    a = p.parse_args()
    if platform.system() != 'Linux' or platform.machine() not in ('aarch64', 'arm64'):
        p.error('native AArch64 Linux CPU environment required')
    output = a.output.resolve()
    if not output.is_relative_to((ROOT / 'build/results').resolve()):
        p.error('output must be a fresh disposable below build/results')
    output.mkdir(parents=True, exist_ok=False)
    results = automatic_cases(a.binary.resolve(), a.capture_layer.resolve(),
                              a.fossilize_layer.resolve(), output)
    summary = dict(schema=1, tests=len(results), passed=len(results), gpu_run=False,
                   driver='CPU dispatch doubles', synthetic_profiles=True,
                   shared_launch_devices=8, cases=results)
    (output / 'results.json').write_text(json.dumps(summary, indent=2) + '\n')
    print(json.dumps(summary))


if __name__ == '__main__':
    main()
