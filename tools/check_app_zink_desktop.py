"""Prepare/run embedded presenter checks against an explicitly isolated app.

This doesn't install a runtime, start a VM, repair a disk, or stop an app.
The caller prepares and starts a disposable test machine in the signed root.
Results require visual review and guest resize/scanout evidence; completing
host AX operations alone isn't a qualification pass.
"""
import argparse
import json
from pathlib import Path
import plistlib
import shutil
import subprocess
import time
import tomllib
import re

ROOT = Path(__file__).resolve().parents[1]


def require_quiet_power(settings: str, source: str) -> int:
    mode = re.search(r'^\s*powermode\s+(\d+)\s*$', settings, re.MULTILINE)
    if 'AC Power' not in source or mode is None or int(mode.group(1)) not in (0, 2):
        raise ValueError('quiet checks require AC power with Low Power Mode off')
    return int(mode.group(1))


def require_unchanged_power(settings: str, source: str, initial_mode: int) -> None:
    if require_quiet_power(settings, source) != initial_mode:
        raise ValueError('power mode changed during quiet checks')


def checked_configuration(bundle: Path, data_root: Path,
                          desktop_profile: str = 'zink-venus-kosmickrisp') -> dict:
    bundle = bundle.resolve(strict=True)
    data_root = data_root.resolve(strict=True)
    if not bundle.is_relative_to(ROOT / 'build/bundles'):
        raise ValueError('bundle must be an owned build/bundles test build')
    if (data_root.parent != ROOT / 'build/results'
            or not data_root.name.startswith('app-zink-embedded-')):
        raise ValueError('requires a disposable build/results/app-zink-embedded-* root')
    with (bundle / 'Contents/Info.plist').open('rb') as stream:
        info = plistlib.load(stream)
    signed_root = info.get('LimenTestApplicationSupportRoot')
    if not signed_root or Path(signed_root).resolve() != data_root:
        raise ValueError('signed test data root must match; no Application Support fallback')
    if info.get('LimenTestDesktopBackend') != 'labwc':
        raise ValueError('requires the signed labwc test desktop override')
    preferences = tomllib.loads((data_root / 'preferences.toml').read_text())
    if desktop_profile not in ('zink-venus-kosmickrisp', 'virgl-angle'):
        raise ValueError('unsupported desktop comparison arm')
    if preferences['graphics']['desktop'] != desktop_profile:
        raise ValueError(f'test preferences must explicitly select {desktop_profile}')
    if preferences['display']['resize_policy'] != 'follow-window':
        raise ValueError('host-driven guest resize requires follow-window policy')
    return {
        'bundle': str(bundle), 'data_root': str(data_root),
        'executable': str(bundle / 'Contents/MacOS/Limen'),
        'desktop_profile': desktop_profile,
        'steps': ['capture initial embedded desktop',
                  'resize host window to 1100x800, 1400x950, then restore',
                  'review guest modesets and scanout replacement at each size',
                  'minimize/restore three times and cover/uncover twice with an owned window',
                  'stop via the app normally, then offline fsck and loader review'],
        'automatic_qualification': False,
        'release_fence_protocol': 'default-off',
    }


def execute(plan: dict, pid: int, output: Path) -> None:
    from profiling_input import backend

    executable = subprocess.check_output(
        ['ps', '-p', str(pid), '-o', 'comm='], text=True).strip()
    if Path(executable).resolve() != Path(plan['executable']):
        raise ValueError('PID is not the isolated test bundle executable')
    power = subprocess.check_output(['pmset', '-g'], text=True)
    source = subprocess.check_output(['pmset', '-g', 'batt'], text=True).splitlines()[0]
    free = shutil.disk_usage('/System/Volumes/Data').free
    output.mkdir(parents=True, exist_ok=False)
    (output / 'power-storage.json').write_text(json.dumps(
        dict(pmset=power, source=source, free_bytes=free), indent=2) + '\n')
    initial_mode = require_quiet_power(power, source)
    if free < 100 * 1024**3:
        raise ValueError('requires at least 100 GiB free')
    controls = backend(pid, output)
    controls.allow_capture_focus = False
    controls.focus_window()
    original = controls._native_window_bounds()
    if original is None:
        raise ValueError('close app dialogs and show the embedded desktop first')
    controls.capture('initial')
    observations = []
    def check_power():
        current = subprocess.check_output(['pmset', '-g'], text=True)
        current_source = subprocess.check_output(['pmset', '-g', 'batt'], text=True).splitlines()[0]
        try:
            require_unchanged_power(current, current_source, initial_mode)
        except ValueError:
            (output / 'power-changed.json').write_text(json.dumps(
                dict(pmset=current, source=current_source), indent=2) + '\n')
            raise
    try:
        for index, size in enumerate([(1100, 800), (1400, 950), original[2:4]]):
            check_power()
            controls._require_frontmost()
            controls._applescript(f'''tell application "System Events"
tell first process whose unix id is {pid}
set size of (first window whose name is "Limen" or name starts with "Limen – ") to {{{size[0]}, {size[1]}}}
end tell
end tell''')
            time.sleep(3)
            observations.append(dict(step=f'resize-{index}', window=controls._native_window_bounds()))
            controls.capture(f'resize-{index}')
        for index in range(3):
            check_power()
            controls._require_frontmost()
            controls._applescript(f'''tell application "System Events"
tell first process whose unix id is {pid}
set value of attribute "AXMinimized" of (first window whose name is "Limen" or name starts with "Limen – ") to true
end tell
end tell''')
            time.sleep(3)
            controls._applescript(f'''tell application "System Events"
tell first process whose unix id is {pid}
set value of attribute "AXMinimized" of (first window whose name is "Limen" or name starts with "Limen – ") to false
end tell
end tell''')
            controls.focus_window()
            time.sleep(3)
            controls.capture(f'restore-{index}')
        occluder = output / 'owned-occluder'
        subprocess.run(['swiftc', '-O', '-target', 'arm64-apple-macos15.0',
                        str(ROOT / 'tools/app_zink_occluder.swift'), '-o', str(occluder)], check=True)
        for index in range(2):
            check_power()
            controls._require_frontmost()
            bounds = controls._native_window_bounds()
            if bounds is None:
                raise ValueError('embedded window disappeared')
            child = subprocess.Popen([str(occluder), *map(str, bounds[:4])],
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            try:
                time.sleep(1)
                controls._require_frontmost()
                controls.capture(f'covered-{index}')
            finally:
                stdout, stderr = child.communicate(timeout=10)
            if child.returncode:
                raise RuntimeError(f'owned occluder failed: {stderr}')
            observations.append(dict(step=f'cover-{index}', helper_output=stdout, window=bounds))
            controls.focus_window()
            time.sleep(3)
            controls.capture(f'uncovered-{index}')
        check_power()
    finally:
        (output / 'observations.json').write_text(json.dumps(observations, indent=2) + '\n')
        (output / 'review-required.json').write_text(json.dumps({
            'status': 'pending-human-review',
            'required': ['correct guest frames', 'guest modesets', 'new IOSurface/scanout identities',
                         'fresh frames after restore', 'one ICD and dyld proof',
                         'normal app stop and offline fsck'],
            'scope': 'resize, minimize/restore and owned cover/uncover; device reset remains separate',
        }, indent=2) + '\n')


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bundle', type=Path, required=True)
    parser.add_argument('--data-root', type=Path, required=True)
    parser.add_argument('--desktop-profile',
                        choices=('zink-venus-kosmickrisp', 'virgl-angle'),
                        default='zink-venus-kosmickrisp')
    parser.add_argument('--execute-quiet-checks', action='store_true')
    parser.add_argument('--pid', type=int)
    parser.add_argument('--output', type=Path)
    args = parser.parse_args()
    plan = checked_configuration(args.bundle, args.data_root, args.desktop_profile)
    print(json.dumps(plan, indent=2))
    if args.execute_quiet_checks:
        if not args.pid or args.pid <= 1 or not args.output:
            parser.error('execution requires the owned app PID and a fresh evidence output')
        execute(plan, args.pid, args.output.resolve())


if __name__ == '__main__':
    main()
