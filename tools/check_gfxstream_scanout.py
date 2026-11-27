#!/usr/bin/env python3
"""Correctness-only background window check for the VMM's native scanout fixture."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import time

from validation_interaction import MacOSInteractionBackend


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--executable', required=True, type=Path)
    parser.add_argument('--environment', required=True, type=Path)
    parser.add_argument('--output', required=True, type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    executable = args.executable.resolve()
    output = args.output.resolve()
    if not executable.is_relative_to(root / 'build/bundles') or not output.is_relative_to(root / 'build/results'):
        parser.error('use an isolated bundle and an owned results root')
    output.mkdir(parents=True, exist_ok=True)
    env = json.loads(args.environment.read_text())
    env.update(LIMEN_BACKGROUND_WINDOW='1', LIMEN_INPUT_TRACE='1',
               LIMEN_GFXSTREAM_SCANOUT='1', LIMEN_NATIVE_PROBE_DIRECTORY=str(output))
    for key in ('LIMEN_GFXSTREAM_SCANOUT_CANCEL', 'LIMEN_PRESENTATION_DIAGNOSTIC_GPU_READ_DELAY_MS'):
        if key in os.environ:
            env[key] = os.environ[key]
    if ':' in env['VK_DRIVER_FILES']:
        parser.error('select exactly one ICD')
    (output / 'environment.json').write_text(json.dumps(env, indent=2) + '\n')
    log_path = output / 'run.log'
    observations = []
    captured = False
    with log_path.open('w') as log:
        child = subprocess.Popen([str(executable), '--scanout'], env=os.environ | env,
                                 stdout=log, stderr=log, start_new_session=True)
        backend = MacOSInteractionBackend(child.pid, output, log_path, capture_only=True)
        backend.allow_capture_focus = False
        deadline = time.monotonic() + 60
        try:
            while child.poll() is None:
                if time.monotonic() > deadline:
                    raise RuntimeError('native scanout correctness timeout')
                observations.append(backend._appkit_script('$.NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier'))
                if not captured and 'GPU source read complete' in log_path.read_text():
                    backend._capture_exact_window(output / 'window.png')
                    captured = True
                time.sleep(.1)
        finally:
            if child.poll() is None:
                os.killpg(child.pid, signal.SIGTERM)
                child.wait(timeout=10)
            (output / 'focus.json').write_text(json.dumps(observations) + '\n')
    text = log_path.read_text()
    # Concurrent workers can interleave stderr writes. Match overlapping dyld
    # records without assigning a combined line to the first process.
    loaded = [(int(pid), path) for pid, path in re.findall(
        r'(?=dyld\[(\d+)\]: <[A-Fa-f0-9-]+> (/[^\s]+))', text)]
    driver = json.loads(Path(env['VK_DRIVER_FILES']).read_text())['ICD']['library_path']
    workers = sorted({pid for pid, path in loaded if path == driver})
    hashes = {path: hashlib.sha256(Path(path).read_bytes()).hexdigest()
              for _, path in loaded if Path(path).is_relative_to(root / 'build') and Path(path).is_file()}
    (output / 'loaded-components.json').write_text(json.dumps(dict(
        driver=driver, workers=workers, loaded_hashes=hashes), indent=2) + '\n')
    result = dict(exit=child.returncode, captured=captured,
                  focus_stolen=str(child.pid) in observations, driver_workers=workers)
    (output / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result))
    if child.returncode or not captured or result['focus_stolen'] or len(workers) < 2:
        raise RuntimeError(f'background scanout failed; inspect {log_path}')


if __name__ == '__main__':
    main()
