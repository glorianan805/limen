#!/usr/bin/env python3
"""Run an owned candidate/game with background window captures, without profiling.

The launcher currently couples its candidate-source CLI to guest CPU profiling.
This correctness harness selects SOURCE_DISK directly and retains the launcher's
normal disposable-disk leases, shutdown checks and offline fsck.
"""
import argparse
import ctypes
import os
from pathlib import Path
import subprocess
import sys
import threading

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tools'))
import run_proton_game as launcher
from validation_interaction import MacOSInteractionBackend


class OwnedWindowCapture(MacOSInteractionBackend):
    def _native_window_number(self):
        # Ordinary launches don't enable the input trace that logs NSWindow's
        # number. Read only window IDs/PIDs/layers from WindowServer and select
        # this child VMM's single normal window. The capture method checks its
        # ownership and onscreen state again; it never activates a window.
        windows = self.cg.CGWindowListCopyWindowInfo(1, 0)
        if not windows:
            raise RuntimeError('no onscreen window list')
        try:
            def number(info, name):
                key = ctypes.c_void_p.in_dll(self.cg, name).value
                entry = self.cf.CFDictionaryGetValue(info, ctypes.c_void_p(key))
                value = ctypes.c_int64()
                if entry and self.cf.CFNumberGetValue(entry, 4, ctypes.byref(value)):
                    return value.value
            owned = []
            for i in range(self.cf.CFArrayGetCount(windows)):
                info = self.cf.CFArrayGetValueAtIndex(windows, i)
                if number(info, 'kCGWindowOwnerPID') == self.pid and number(info, 'kCGWindowLayer') == 0:
                    owned.append(number(info, 'kCGWindowNumber'))
            if len(owned) != 1:
                raise RuntimeError(f'expected one onscreen VMM window, got {len(owned)}')
            return owned[0]
        finally:
            self.cf.CFRelease(windows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--candidate', type=Path, required=True)
    parser.add_argument('--game', type=Path, required=True, help='owned QuakeSpasm directory with autonomous config')
    parser.add_argument('--results', type=Path, required=True)
    parser.add_argument('--tso', choices=('software', 'hardware'), required=True)
    parser.add_argument('--fex-cache-mode', choices=('disabled', 'ephemeral-bounded'), default='disabled')
    args = parser.parse_args()
    candidate, game, results = (p.resolve() for p in (args.candidate, args.game, args.results))
    for path in (candidate, game, results):
        if not path.is_relative_to(ROOT / 'build/results'):
            parser.error('candidate, game and results must be owned paths under build/results')
    if results.exists():
        parser.error('choose a fresh results directory')
    if not candidate.is_file() or not (game / 'quakespasm.exe').is_file():
        parser.error('candidate image and quakespasm.exe are required')
    results.mkdir(parents=True)
    os.environ['LIMEN_BACKGROUND_WINDOW'] = '1'
    os.environ['LIMEN_EXPERIMENTAL_TSO_ABI'] = '1' if args.tso == 'hardware' else '0'
    os.environ.pop('LIMEN_DEBUG_DISABLE_TSO', None)
    launcher.SOURCE_DISK = candidate
    configure_driver = launcher.configure_host_vulkan_environment

    def configure_one_driver(environment, root, name):
        lane = configure_driver(environment, root, name)
        # The direct MoltenVK launch normally clears VK_DRIVER_FILES. Use
        # the existing explicit-manifest helper for this qualification run;
        # it records environment only and doesn't enable CPU profiling.
        launcher.profiling_vulkan_environment(environment, results)
        return lane

    launcher.configure_host_vulkan_environment = configure_one_driver
    sys.argv = ['run-proton-game', '--state-root', str(results), '--name', 'first-frame',
                '--game-dir', str(game), '--copy-game', '--game-api', 'opengl',
                '--backend', 'wined3d-gl', '--desktop-profile', 'virgl-angle',
                '--fex-cache-mode', args.fex_cache_mode, '--guest-env', 'WINEDEBUG=+loaddll',
                str(game / 'quakespasm.exe'),
                '-basedir', 'full', '-window', '-width', '640', '-height', '480',
                '+exec', 'fex-first-frame.cfg']
    stop = threading.Event()

    def captures():
        backend, sequence = None, 0
        with (results / 'capture.log').open('w') as log:
            while not stop.wait(2):
                try:
                    if backend is None:
                        children = subprocess.run(['pgrep', '-P', str(os.getpid())], capture_output=True, text=True)
                        for child in children.stdout.split():
                            name = subprocess.check_output(['ps', '-p', child, '-o', 'comm='], text=True).strip()
                            if Path(name).name == 'limen-vmm':
                                host_log = next(results.rglob('host.log'))
                                backend = OwnedWindowCapture(int(child), results / 'captures', host_log,
                                                             capture_only=True)
                                backend.allow_capture_focus = False
                                break
                    if backend is not None:
                        backend._capture_exact_window(results / 'captures' / f'window-{sequence:03d}.png')
                        sequence += 1
                except Exception as error:
                    log.write(str(error) + '\n')
                    log.flush()

    thread = threading.Thread(target=captures, daemon=True)
    thread.start()
    try:
        return launcher.main()
    finally:
        stop.set()
        thread.join(timeout=15)


if __name__ == '__main__':
    raise SystemExit(main())
