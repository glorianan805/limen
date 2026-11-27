"""Add the guest acceptance workload to an owned, stopped smoke disk."""
import hashlib
import os
import shlex
from pathlib import Path
import subprocess
import sys
import tarfile
import json
import re

from disk_lease import DiskLease
from ext4_image import require_verified_clean
from ext4_tools import development_tool_path

ROOT = Path(__file__).resolve().parents[1]


def owned_paths(disk, output):
    disk, output = disk.resolve(strict=True), output.resolve(strict=True)
    results = ROOT / 'build/results'
    protected = (output != results and output.is_relative_to(results) and
                 re.fullmatch(r'prerelease-\d{8}(?:-rc\d+)?', output.relative_to(results).parts[0]))
    if (not output.is_relative_to(results) or protected
            or not disk.is_relative_to(output) or not disk.is_file()):
        raise ValueError('requires this smoke arm\'s disposable disk, excluding user test data')
    return disk, output


def stage(disk, output):
    disk, output = owned_paths(disk, output)
    debugfs = development_tool_path('debugfs')
    with DiskLease(disk):
        require_verified_clean(disk, output / 'workflow-before-fsck.log')
        autostart = output / 'workflow-autostart.sh'
        subprocess.run([str(debugfs), '-R', f'dump /etc/xdg/labwc/autostart {autostart}',
                        str(disk)], check=True, capture_output=True)
        original = autostart.read_text()
        selected = os.environ.get('LIMEN_SMOKE_GUEST_CHECKS', '').split(',')
        arguments = ''.join(' --only ' + shlex.quote(item) for item in selected if item)
        autostart.write_text(original + '\npython3 /usr/local/bin/prerelease-guest-workflows.py '
                             + arguments + ' > "$log_dir/prerelease-workflows.log" 2>&1 &\n')
        x11 = output / 'workflow-x11-session.sh'
        subprocess.run([str(debugfs), '-R', f'dump /usr/local/bin/limen-desktop-session {x11}',
                        str(disk)], check=True, capture_output=True)
        x11_source = x11.read_text()
        anchor = 'wm_restart_window=$(date +%s)'
        if x11_source.count(anchor) != 1:
            raise ValueError('unexpected X11 session entry point')
        x11.write_text(x11_source.replace(anchor,
            'python3 /usr/local/bin/prerelease-guest-workflows.py '
            + arguments + ' > "$log_dir/prerelease-workflows.log" 2>&1 &\n' + anchor))
        source = ROOT / 'tools/prerelease_guest_workflows.py'
        records = [(source, '/usr/local/bin/prerelease-guest-workflows.py'),
                   (ROOT / 'guest/runtime/proton-run', '/usr/local/bin/proton-run'),
                   (ROOT / 'guest/runtime/limen-open-exe', '/usr/local/bin/limen-open-exe'),
                   (ROOT / 'guest/runtime/limen-run-logged', '/usr/local/bin/limen-run-logged'),
                   (ROOT / 'guest/runtime/proton-loader-watch', '/usr/local/bin/proton-loader-watch'),
                   (ROOT / 'guest/runtime/limen-steam', '/usr/local/bin/limen-steam'),
                   (ROOT / 'build/runtime/legacy-compat/d3d11-window-i386.exe', '/usr/local/lib/limen/d3d11-close.exe'),
                   (ROOT / 'build/runtime/legacy-compat/wine-loader-deadlock-i386.exe', '/usr/local/lib/limen/loader-deadlock/LoaderExitProbe.exe'),
                   (ROOT / 'tools/tests/gl_heaven_shader.py', '/usr/local/bin/gl-heaven-shader.py'),
                   (ROOT / 'tools/tests/gbm_steam_export.py', '/usr/local/bin/gbm-steam-export.py'),
                   (ROOT / 'guest/zink-qualification/glx-capability-probe.py', '/usr/local/bin/glx-capability-probe.py'),
                   (autostart, '/etc/xdg/labwc/autostart'),
                   (x11, '/usr/local/bin/limen-desktop-session')]
        if 'disk-growth-reclaim' in selected:
            init = output / 'workflow-init.sh'
            subprocess.run([str(debugfs), '-R', f'dump /usr/sbin/limen-runtime-init {init}',
                           str(disk)], check=True, capture_output=True)
            anchor = '# Hand space Linux has freed back to the Mac:'
            content = init.read_text()
            if content.count(anchor) != 1:
                raise ValueError('unexpected root trim entry point')
            # Root-only exercise, confined to the disposable filesystem. The
            # regular user reads its result; no permission changes are shipped.
            exercise = '''python3 - <<'STORAGE_PROBE'
import json, os, pathlib, subprocess, time
path = pathlib.Path('/.limen-acceptance-reclaim')
with path.open('wb') as stream:
    for _ in range(64):
        stream.write(os.urandom(1024 * 1024))
    stream.flush()
    os.fsync(stream.fileno())
os.sync()
print('LIMEN_ACCEPTANCE_STORAGE:allocated', flush=True)
time.sleep(4)
path.unlink()
os.sync()
trim = subprocess.run(['fstrim', '-v', '/'], capture_output=True, text=True)
stat = os.statvfs('/')
pathlib.Path('/tmp/limen-acceptance-storage.json').write_text(json.dumps({
    'device_bytes': int(pathlib.Path('/sys/block/vda/size').read_text()) * 512,
    'filesystem_bytes': stat.f_blocks * stat.f_frsize,
    'trim_exit': trim.returncode, 'trim_output': trim.stdout + trim.stderr,
    'deleted_bytes': 64 * 1024 * 1024}))
print('LIMEN_ACCEPTANCE_STORAGE:reclaimed', flush=True)
time.sleep(4)
STORAGE_PROBE
'''
            init.write_text(content.replace(anchor, exercise + anchor))
            records.append((init, '/usr/sbin/limen-runtime-init'))
        directories = {'/usr/local/lib/limen/loader-deadlock'}
        native_tools = os.environ.get('LIMEN_SMOKE_NATIVE_TOOLS')
        if native_tools:
            archive = Path(native_tools).resolve(strict=True)
            if not archive.is_relative_to(ROOT / 'build/results') or archive.is_relative_to(ROOT / 'build/results/prerelease-20261011'):
                raise ValueError('native diagnostics must come from owned results')
            with tarfile.open(archive) as stream:
                for member in stream:
                    name = Path(member.name)
                    if name.is_absolute() or '..' in name.parts or not (member.isfile() or member.isdir()):
                        raise ValueError('unsafe native diagnostics archive')
                    if not member.isfile():
                        continue
                    local = output / 'native-tools' / name
                    local.parent.mkdir(parents=True, exist_ok=True)
                    local.write_bytes(stream.extractfile(member).read())
                    target = Path('/usr/local/lib/limen/acceptance-tools') / name
                    directories.update(str(parent) for parent in target.parents if str(parent) != '/')
                    records.append((local, str(target)))
            (output / 'native-tools.json').write_text(json.dumps({
                'archive': str(archive), 'sha256': hashlib.sha256(archive.read_bytes()).hexdigest(),
                'scope': 'private debugger libraries; game loader path unchanged'}, indent=2))
        commands = output / 'workflow-debugfs.commands'
        commands.write_text(''.join(f'mkdir {directory}\n' for directory in sorted(directories, key=lambda p: (p.count('/'), p))) + ''.join(
            f'rm {target}\nwrite {local} {target}\nset_inode_field {target} mode 0100755\n'
            for local, target in records))
        with (output / 'workflow-debugfs.log').open('w') as log:
            subprocess.run([str(debugfs), '-w', '-f', str(commands), str(disk)],
                           check=True, stdout=log, stderr=subprocess.STDOUT)
        for index, (local, target) in enumerate(records):
            dumped = output / f'workflow-verified-{index}'
            subprocess.run([str(debugfs), '-R', f'dump {target} {dumped}', str(disk)],
                           check=True, capture_output=True)
            if dumped.read_bytes() != local.read_bytes():
                raise ValueError(f'guest staging bytes differ: {target}')
            dumped.unlink()
        (output / 'workflow-source.sha256').write_text(
            hashlib.sha256(source.read_bytes()).hexdigest() + '\n')
        require_verified_clean(disk, output / 'workflow-after-fsck.log')


if __name__ == '__main__':
    stage(Path(sys.argv[1]), Path(sys.argv[2]))
