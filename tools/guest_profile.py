"""Install/collect diagnostics on an owned stopped build/results guest only."""
from __future__ import annotations
import json
import hashlib
from pathlib import Path
import re
import shlex
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
DEBUGFS = Path('/opt/homebrew/opt/e2fsprogs/sbin/debugfs')


def process_target(executable: Path, requested: str | None = None) -> str:
    """A launcher may spawn a different engine whose mappings we need to prove."""
    target = requested if requested is not None else executable.name
    if not target or '/' in target or '\\' in target or any(c in target for c in '\0\n\r'):
        raise ValueError('guest process target must be a process basename')
    return target


def mapped_graphics_libraries(directory: Path) -> list[str]:
    """Select mapped graphics binaries, including FEX's non-executable PE maps.

    FEX translates guest x86 instructions instead of executing the PE pages
    directly. Requiring the host execute permission loses those DLL identities.
    A PE header mapping at file offset zero supplies the mapped file identity;
    Wine's loaddll trace should also be retained to establish module loading.
    """
    paths = set()
    names = ('libgallium', 'libGL', 'libvulkan', 'libwow64fex',
             'libarm64ecfex', 'winevulkan', 'opengl32', 'd3d11', 'dxgi', 'nptunix')
    prefixes = ('/opt/limen/', '/usr/lib/',
                '/var/lib/limen/proton-prefix/')
    for mapping in directory.glob('maps-*.txt'):
        for line in mapping.read_text(errors='replace').splitlines():
            fields = line.split(None, 5)
            if len(fields) != 6:
                continue
            path = fields[5]
            pe_header = path.endswith('.dll') and fields[2] == '00000000'
            if 'x' not in fields[1] and not pe_header:
                continue
            if (path.startswith(prefixes) and
                    Path(path).name.startswith(names) and
                    re.fullmatch(r'/[A-Za-z0-9_./+:-]+', path)):
                paths.add(path)
    return sorted(paths)


def collect_loaded_libraries(disk: Path, evidence: Path) -> dict:
    """Hash mapped binaries from a stopped owned image; never copy them to evidence.

    The caller must first establish that the VM exited, as for collect().
    Builder metadata can describe a newer build than the seed actually contains.
    """
    if not disk.resolve().is_relative_to(ROOT / 'build/results'):
        raise ValueError('library collection requires disposable disk')
    result = dict(source='saved process maps plus offline guest image',
                  libraries=[], errors=[])
    with tempfile.TemporaryDirectory(prefix='loaded-libraries-', dir=disk.parent) as temporary:
        for index, path in enumerate(mapped_graphics_libraries(evidence / 'guest-profile')):
            output = Path(temporary) / str(index)
            subprocess.run([str(DEBUGFS), '-R', f'dump {path} {output}', str(disk)],
                           check=True, capture_output=True)
            if not output.is_file():
                result['errors'].append(dict(path=path, error='dump missing'))
                continue
            data = output.read_bytes()
            if not data.startswith((b'\x7fELF', b'MZ')):
                result['errors'].append(dict(path=path, error='not an ELF/PE binary'))
                continue
            result['libraries'].append(dict(path=path, bytes=len(data),
                                             sha256=hashlib.sha256(data).hexdigest()))
    (evidence / 'guest-loaded-libraries.json').write_text(json.dumps(result, indent=2)+'\n')
    return result


def instrument_init(text: str, target: str, *, reuse_existing: bool = False) -> str:
    if not target or Path(target).name != target or any(c in target for c in '\n\r\0'):
        raise ValueError('unsupported profile target basename')
    if text.count('hostname limen\n') != 1:
        raise ValueError('guest init profiling insertion point changed')
    if 'pathway_profile_collector=' in text:
        expected = f'python3 /root/profile-processes.py --output /var/log/limen/pathway-profile --target {shlex.quote(target)} &\npathway_profile_collector=$!\n'
        if reuse_existing and text.count(expected) == 1:
            return text
        if reuse_existing:
            pattern = re.compile(r'(?m)^python3 /root/profile-processes\.py --output /var/log/limen/pathway-profile --target [^\n]+ &\npathway_profile_collector=\$!\n')
            matches = list(pattern.finditer(text))
            if len(matches) == 1:
                words = shlex.split(matches[0][0].splitlines()[0])
                if len(words) == 7 and words[-1] == '&':
                    return text[:matches[0].start()] + expected + text[matches[0].end():]
        raise ValueError('guest init already instrumented')
    start = f'hostname limen\npython3 /root/profile-processes.py --output /var/log/limen/pathway-profile --target {shlex.quote(target)} &\npathway_profile_collector=$!\n'
    text = text.replace('hostname limen\n', start)
    return re.sub(r'(?m)^(\s*)sync[ \t]*$', lambda m:m[1]+'if test -n "${pathway_profile_collector:-}"; then\n'+m[1]+'    kill "$pathway_profile_collector" 2>/dev/null || true\n'+m[1]+'    wait "$pathway_profile_collector" 2>/dev/null || true\n'+m[1]+'    pathway_profile_collector=\n'+m[1]+'fi\n'+m[1]+'sync',text)


def install(disk: Path, target: str, lease=None) -> dict:
    if not disk.resolve().is_relative_to(ROOT / 'build/results'):
        raise ValueError('profiling injection requires a disposable build/results disk')
    if lease is not None:
        lease.assert_owns(disk)
    with tempfile.TemporaryDirectory(prefix='limen-profile-') as directory:
        init = Path(directory) / 'init'
        subprocess.run([str(DEBUGFS),'-R',f'dump /usr/sbin/limen-runtime-init {init}',str(disk)],check=True,capture_output=True)
        init.write_text(instrument_init(init.read_text(),target,reuse_existing=True))
        script = ROOT / 'guest/diagnostics/profile-processes.py'
        commands = Path(directory) / 'commands'
        listing = subprocess.run(
            [str(DEBUGFS), '-R', 'ls -p /var/log/limen/pathway-profile', str(disk)],
            capture_output=True, text=True, check=True,
        ).stdout
        stale = stale_profile_names(listing)
        cleanup = ''.join(f'rm /var/log/limen/pathway-profile/{name}\n' for name in stale)
        commands.write_text(cleanup + f'rm /usr/sbin/limen-runtime-init\nwrite "{init}" /usr/sbin/limen-runtime-init\nset_inode_field /usr/sbin/limen-runtime-init mode 0100755\nrm /root/profile-processes.py\nwrite "{script}" /root/profile-processes.py\n')
        result = subprocess.run([str(DEBUGFS),'-w','-f',str(commands),str(disk)],capture_output=True,text=True,check=True)
        if result.stdout.count('Allocated inode:') != 2:
            raise ValueError('guest profile injection did not write both files')
        import hashlib
        return dict(collector_sha256=hashlib.sha256(script.read_bytes()).hexdigest(),init_sha256=hashlib.sha256(init.read_bytes()).hexdigest(),target=target,
                    removed_stale_diagnostics=stale,
                    mutation='owned stopped clone: /root/profile-processes.py and init; collector stopped before sync/remount')


def stale_profile_names(listing: str) -> list[str]:
    """Old PID maps/perf files must not prove libraries loaded in a warm VM."""
    names = []
    for line in listing.splitlines():
        fields = line.split('/')
        if len(fields) >= 6 and re.fullmatch(r'(maps-\d+\.txt|perf-\d+\.(csv|stderr))', fields[5]):
            names.append(fields[5])
    return names


def collect(disk: Path, evidence: Path) -> None:
    if not disk.resolve().is_relative_to(ROOT / 'build/results'):
        raise ValueError('profiling collection requires disposable disk')
    destination = evidence / 'guest-profile'
    destination.mkdir(exist_ok=True)
    listing = subprocess.run([str(DEBUGFS),'-R','ls -p /var/log/limen/pathway-profile',str(disk)],capture_output=True,text=True,check=True).stdout
    for line in listing.splitlines():
        fields = line.split('/')
        if len(fields) < 6:
            continue
        filename = fields[5]
        if not re.fullmatch(r'(processes\.jsonl|fex-stats\.jsonl|x11-focus\.jsonl|availability\.json|maps-\d+\.txt|perf-\d+\.(csv|stderr))',filename):
            continue
        subprocess.run([str(DEBUGFS),'-R',f'dump /var/log/limen/pathway-profile/{filename} {destination/filename}',str(disk)],check=True,capture_output=True)
    collect_loaded_libraries(disk, evidence)


def collect_superposition_results(disk: Path, evidence: Path) -> None:
    """Collect engine automation reports from an owned, stopped guest.

    As with collect(), the caller must establish that the VM has exited.
    Preserve text reports; never interpret missing files as a completed score.
    """
    if not disk.resolve().is_relative_to(ROOT / 'build/results'):
        raise ValueError('result collection requires disposable disk')
    guest = '/var/lib/limen/proton-prefix/pfx/drive_c/users/steamuser/Superposition/automation'
    listing = subprocess.run(
        [str(DEBUGFS), '-R', f'ls -p {guest}', str(disk)],
        capture_output=True, text=True, check=True,
    ).stdout
    for line in listing.splitlines():
        fields = line.split('/')
        if len(fields) < 6 or not re.fullmatch(r'[A-Za-z0-9_.-]+\.(txt|csv|html)', fields[5]):
            continue
        destination = evidence / 'superposition-automation'
        destination.mkdir(exist_ok=True)
        subprocess.run(
            [str(DEBUGFS), '-R', f'dump {guest}/{fields[5]} {destination/fields[5]}', str(disk)],
            capture_output=True, text=True, check=True,
        )
