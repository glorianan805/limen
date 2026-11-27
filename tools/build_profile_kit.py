#!/usr/bin/env python3
"""Pack the live-session profiler into a zip that runs on a Mac without a checkout.

The kit holds limen_profile.py, its gpu_clients.py helper, a `limen-profile`
wrapper and a README. Both modules use only the Python standard library, so
the macOS python3 runs them as they are. Results go to
./limen-profile-results in the directory the kit is run from.

The zip is reproducible: fixed timestamps and order, and a MANIFEST.txt with
each file's SHA-256 and the source commit. As in the public export, the
checkout's build-directory name is written as build/ in the kit copy; the
kit itself never uses it (it writes ./limen-profile-results).
"""
from __future__ import annotations

import argparse
import hashlib
from pathlib import Path
import subprocess
import sys
import zipfile

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
FOLDER = 'limen-profile-kit'
MODULES = ('limen_profile.py', 'gpu_clients.py')
STAMP = (1980, 1, 1, 0, 0, 0)

WRAPPER = '''#!/bin/sh
# Run the Limen profiler from this folder: ./limen-profile status
set -eu
exec python3 "$(CDPATH="" cd -- "$(dirname -- "$0")" && pwd)/limen_profile.py" "$@"
'''

README = '''Limen profiler kit
==================

Measures a game that is already running in Limen on this Mac. Every command
only reads: none of them starts, stops or signals Limen, the Linux desktop or
a game, changes a game's settings, or writes inside Linux.

Requirements
- Python 3. macOS installs it with the Command Line Tools; if `python3` asks
  to install them, accept or run `xcode-select --install`.
- SSH access turned on in Limen (Developer tools) for the Linux part of
  `memory`, and for `frame` and `guest`. Without it, `memory` reports the
  Mac side only.
- Xcode for `gpu-trace` only. The other commands do not need it.

Run from this folder:

  ./limen-profile status
  ./limen-profile memory --seconds 60 --json memory.json
  ./limen-profile frame --count 3 --interval 2
  ./limen-profile pipelines --json pipelines.json
  ./limen-profile sample --wait-settled --repeat 3 --json sample.json
  ./limen-profile report limen-profile-results

(or `python3 limen_profile.py memory ...`). Output folders are created in
./limen-profile-results. `report <folder>` collects the JSON files in a
folder into report.md. `compare A.json B.json` compares two `sample` or two
`memory` results and refuses runs that are set up differently.

The full guide is "Profiling Limen" in the Limen documentation.
Review results for personal information before sharing them: they contain
process names, the Limen data folder path and Steam launch options.
'''


def source_commit() -> str:
    """HEAD of the checkout, marked when the packed files have local changes."""
    try:
        head = subprocess.run(['git', '-C', str(ROOT), 'rev-parse', 'HEAD'], capture_output=True, text=True,
                              check=True).stdout.strip()
        dirty = subprocess.run(['git', '-C', str(ROOT), 'status', '--porcelain', '--',
                                *[f'tools/{name}' for name in MODULES]],
                               capture_output=True, text=True, check=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return 'unknown'
    return head + (' (with local changes)' if dirty else '')


def public_layout(data: bytes) -> bytes:
    """The public tree's build-directory naming."""
    text = data.decode('utf-8')
    return text.replace('build/', 'build/').replace('"build"', '"build"').replace("'build'", "'build'").encode()


def kit_files() -> dict:
    """{name in the kit: (bytes, executable)}"""
    files = {name: (public_layout((TOOLS / name).read_bytes()), name == 'limen_profile.py') for name in MODULES}
    files['limen-profile'] = (WRAPPER.encode(), True)
    files['README.txt'] = (README.encode(), False)
    manifest = [f'source commit: {source_commit()}', '']
    manifest += [f'{hashlib.sha256(data).hexdigest()}  {name}' for name, (data, _) in sorted(files.items())]
    files['MANIFEST.txt'] = ('\n'.join(manifest).encode() + b'\n', False)
    return files


def build(out: Path) -> Path:
    out.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out, 'w', zipfile.ZIP_DEFLATED) as archive:
        for name, (data, executable) in sorted(kit_files().items()):
            info = zipfile.ZipInfo(f'{FOLDER}/{name}', STAMP)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = ((0o755 if executable else 0o644) | 0o100000) << 16
            archive.writestr(info, data)
    return out


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--out', default=str(ROOT / 'build/limen-profile-kit.zip'), help='zip to write')
    args = parser.parse_args(argv)
    out = build(Path(args.out))
    print(f'wrote {out}: unzip it on the Mac to profile and run ./{FOLDER}/limen-profile status')
    return 0


if __name__ == '__main__':
    sys.exit(main())
