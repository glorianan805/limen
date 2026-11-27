#!/usr/bin/env python3
"""Compile/test the pinned native Linux selector in an ephemeral ARM64 container.

Uses the existing kernel builder's toolchain; builds no runtime/package and
boots no Limen VM. Supply the checksum-locked v1.9.0 source archive.
"""
import argparse
import hashlib
from pathlib import Path
import runpy
import shutil
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[2]
SHA256 = 'b2fe5e1e071a5a000b22fb9602c068fd69d09c057f0ba972dfc5d85daf464b2a'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archive', type=Path)
    args = parser.parse_args()
    if hashlib.sha256(args.archive.read_bytes()).hexdigest() != SHA256:
        parser.error('earlyoom 1.9.0 source checksum mismatch')
    guard = runpy.run_path(str(ROOT / 'guest/runtime/limen-memory-guard'))
    with tempfile.TemporaryDirectory(prefix='earlyoom-test-', dir=ROOT / 'build') as directory:
        temporary = Path(directory)
        with tarfile.open(args.archive) as archive:
            archive.extractall(temporary, filter='data')
        source = temporary / 'earlyoom-1.9.0'
        shutil.copy(ROOT / 'tools/earlyoom/limen-pressure.h', source)
        shutil.copy(ROOT / 'tools/earlyoom/limen-pressure.patch', source)
        shutil.copy(ROOT / 'tools/tests/earlyoom_selection.c', temporary)
        proc = temporary / 'proc'
        cases = [(1, 'init', 20000000, 0), (10, 'CrRendererMain', 280000, 300),
                 (11, 'Launcher.exe', 100000, 300), (12, 'CrRendererMain', 10000000, -900),
                 (13, 'Xwayland', 5000000, -900), (14, 'limen-agent', 5000000, 0),
                 (15, 'game.exe', 15000000, -1000), (16, 'root-worker', 25000000, 0)]
        for pid, name, rss, score in cases:
            entry = proc / str(pid)
            entry.mkdir(parents=True)
            fields = ['S', '1', *(['0'] * 15), '1', '0', '0', '0', str(rss)]
            (entry / 'stat').write_text(f'{pid} ({name}) ' + ' '.join(fields) + '\n')
            (entry / 'comm').write_text(name + '\n')
            (entry / 'oom_score').write_text('900\n')
            (entry / 'oom_score_adj').write_text(str(score) + '\n')
        # A native Steam CEF worker and a Wine CEF worker share the same comm.
        (proc / '12/exe').symlink_to('/home/limen/.local/share/Steam/steamwebhelper')
        (proc / '10/exe').symlink_to('/opt/limen/proton/files/bin-arm64/wine')
        command = ['docker', 'run', '--rm', '--network', 'none',
                   '--volume', f'{temporary}:/test:ro', '--entrypoint', '/bin/sh',
                   'limen-linux-kernel-builder:bookworm-arm64', '-ec', '''
cp -R /test/earlyoom-1.9.0 /tmp/source
cp -R /test/proc /tmp/proc
chown -R 1000:1000 /tmp/proc
chown -R 0:0 /tmp/proc/16
mkfifo /tmp/proc/10/cmdline
cd /tmp/source
patch --fuzz=0 -p1 < limen-pressure.patch
make VERSION=1.9.0-limen earlyoom
gcc -Wall -Wextra -I . -o selector-test /test/earlyoom_selection.c globals.c kill.c meminfo.c msg.c proc_pid.c
timeout 5 ./selector-test /tmp/proc "$1" "$2"
./earlyoom -v
''', 'earlyoom-test', guard['PROTECTED'].pattern, guard['PREFERRED'].pattern]
        subprocess.run(command, check=True)
        print('PASS: largest preferred victim; desktop/root/immunity exclusions; no cmdline read')


if __name__ == '__main__':
    main()
