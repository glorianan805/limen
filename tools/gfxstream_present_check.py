#!/usr/bin/env python3
"""Capture only the owned native presenter window, then check embedded slots."""
import os
from pathlib import Path
import subprocess
import sys
import time

from validation_interaction import MacOSInteractionBackend


def main():
    fd = int(sys.argv[1])
    metadata = Path(sys.argv[2])
    executable = os.environ['LIMEN_NATIVE_ACTUAL_PRESENTER']
    for mode in ('window', 'embedded'):
        log = metadata.with_name(f'actual-presenter-{mode}.log')
        env = os.environ | {'LIMEN_BACKGROUND_WINDOW': '1', 'LIMEN_INPUT_TRACE': '1',
                            'LIMEN_PRESENTATION_DIAGNOSTIC_GPU_READ_DELAY_MS': '200'}
        if mode == 'embedded':
            env['LIMEN_GFXSTREAM_CHECK_EMBEDDED'] = '1'
        with log.open('w') as output:
            child = subprocess.Popen([executable, str(fd), str(metadata)], env=env,
                                     pass_fds=(fd,), stdout=output, stderr=output)
            backend = None
            captured = False
            focus_observations = []
            stole_focus = False
            while child.poll() is None:
                if mode == 'window' and 'LIMEN_INPUT_WINDOW:' in log.read_text():
                    if backend is None:
                        backend = MacOSInteractionBackend(child.pid, metadata.parent, log, capture_only=True)
                        backend.allow_capture_focus = False
                    observed = backend._appkit_script("$.NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier")
                    focus_observations.append(observed)
                    if observed == str(child.pid):
                        stole_focus = True
                    # Wait for source-read completion before checking displayed pixels.
                    if not captured and 'GPU source read complete' in log.read_text():
                        backend._capture_exact_window(metadata.with_name('actual-presenter-window.png'))
                        captured = True
                time.sleep(0.05)
            code = child.wait()
        metadata.with_name(f'actual-presenter-{mode}-focus.txt').write_text('\n'.join(focus_observations) + '\n')
        print(log.read_text(), flush=True)
        if code or stole_focus or (mode == 'window' and not captured):
            raise RuntimeError(f'{mode} presenter failed: exit={code}, captured={captured}, stole_focus={stole_focus}')


if __name__ == '__main__':
    main()
