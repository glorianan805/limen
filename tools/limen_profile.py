#!/usr/bin/env python3
"""Find bottlenecks in a running Limen session from the host.

Subcommands: status, sample, memory, frame, pipelines, gpu-trace, guest,
compare, capture, report. See docs/PROFILING_GUIDE.md ("Profiling Limen").

Every subcommand only reads the session: the session log, process tables,
ioreg, caches and (for `guest`, `memory` and `frame`) the guest's /proc and
X display over developer SSH. None of them starts, stops or signals a VM,
game or app, and nothing is written inside the guest. `capture` writes one
trigger file into the renderer's Metal cache, and `gpu-trace`/`capture`/
`frame` write their own output directory under the results directory.

Standard library only: `tools/build_profile_kit.py` packs this file and
gpu_clients.py into a zip that runs on a Mac without a source checkout.
"""
from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import statistics
import struct
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET
import zlib

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
# A source checkout keeps results in build/results; the standalone kit (no
# checkout) writes them next to where it is run.
IN_CHECKOUT = (ROOT / 'scripts/limen-profile').is_file()
RESULTS_ROOT = ROOT / 'build/results' if IN_CHECKOUT else Path.cwd() / 'limen-profile-results'
sys.path.insert(0, str(TOOLS))
from gpu_clients import busy_clients, sample as gpu_client_sample  # noqa: E402

DEFAULT_APP_STATE = Path.home() / 'Library/Application Support/Limen'
LOG_PARTS = ('output.3.log', 'output.2.log', 'output.1.log', 'output.log')  # oldest first
JSON_EVENTS = ('LIMEN_DISPLAY_REPORT', 'LIMEN_KK_ENCODERS', 'LIMEN_SHADER_COMPILE',
               'LIMEN_PIPELINE_FUTURE', 'LIMEN_KK_MSC_ADDRESS_TOTAL')
EVENT_RE = re.compile(r'(' + '|'.join(JSON_EVENTS) + r'):(\{.*\})\s*$')
CAPTURE_MARK = 'LIMEN_GPU_CAPTURE:'
COMPILERS = ('MTLCompilerService', 'limen-msc-compile-worker')
COMPILE_BUSY_PERCENT = 20.0
DRIVER_LIBRARIES = re.compile(
    r'^(libvulkan_kosmickrisp|libMoltenVK|libvulkan(\.\d+)*|libmetalirconverter|libSPIRV-Tools[.\d]*)\.dylib$')
ENCODER_RATES = ('cmd_buffers', 'render_encoders', 'compute_encoders', 'compute_interrupts',
                 'render_one_draw', 'render_empty', 'draws', 'dispatches', 'draw_tess',
                 'tess_batches', 'tess_batched_draws', 'count_vertex', 'pass_load_all',
                 'pass_clear', 'barriers_in_compute')
# Per-session values (sockets, ids, descriptors) that differ on every launch.
VOLATILE_ENV = re.compile(r'SOCKET|SESSION|_PID$|_FD$|RELAY_SLOT|CONFIGURATION$')
COUNTER_WRAP = 2 ** 32
GAP_MS = 1500
RETENTION_NOTE = ('Recordings are large. Keep the JSON results, summaries and report.md as evidence, '
                  'and delete the .trace/.gputrace when you no longer need it.')
if (ROOT / 'tools/results_retention.py').is_file():  # checkouts that prune their results directory
    RETENTION_NOTE += (' tools/results_retention.py deletes unclaimed recordings; claim one in '
                       'retention.json (path, until <= 7 days, reason) to keep it.')


# ---------------------------------------------------------------- utilities

def run(command, timeout=30, check=False):
    """Run a host command and return stdout ('' on failure unless check)."""
    try:
        result = subprocess.run(command, capture_output=True, text=True, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired):
        if check:
            raise
        return ''
    if check and result.returncode:
        raise subprocess.CalledProcessError(result.returncode, command, result.stdout, result.stderr)
    return result.stdout


def union(intervals: list) -> int:
    """Total length covered by (begin, end) intervals; overlaps count once."""
    end = total = 0
    for begin, stop in sorted(intervals):
        total += max(0, stop - max(begin, end))
        end = max(end, stop)
    return total


def write_json(path: Path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + '\n')


def now_stamp():
    return time.strftime('%Y%m%d-%H%M%S')


def free_gib(path='/System/Volumes/Data'):
    usage = shutil.disk_usage(path)
    return usage.free / 1024 ** 3


def cpu_seconds(text: str) -> float:
    """ps TIME: [[dd-]hh:]mm:ss.cc, minutes may exceed 59."""
    days = 0
    if '-' in text:
        head, text = text.split('-', 1)
        days = int(head)
    total = 0.0
    for part in text.split(':'):
        total = total * 60 + float(part)
    return days * 86400 + total


def processes() -> dict:
    """pid -> {pid, ppid, nice, cpu_s, rss_kb, comm, name} from one ps call."""
    table = {}
    for line in run(['/bin/ps', '-axo', 'pid=,ppid=,nice=,time=,rss=,comm=']).splitlines():
        fields = line.split(None, 5)
        if len(fields) < 6:
            continue
        try:
            pid, ppid, nice = int(fields[0]), int(fields[1]), int(fields[2])
            cpu, rss = cpu_seconds(fields[3]), int(fields[4])
        except ValueError:
            continue
        table[pid] = dict(pid=pid, ppid=ppid, nice=nice, cpu_s=cpu, rss_kb=rss,
                          comm=fields[5], name=os.path.basename(fields[5]))
    return table


def cpu_percent(before: dict, after: dict, elapsed: float) -> dict:
    """pid -> CPU % over the interval (100 = one core); only processes seen twice."""
    result = {}
    for pid, row in after.items():
        old = before.get(pid)
        if old and old['comm'] == row['comm'] and elapsed > 0:
            result[pid] = max(0.0, (row['cpu_s'] - old['cpu_s']) / elapsed * 100.0)
    return result


def compile_percent(table: dict, percent: dict) -> float:
    return sum(value for pid, value in percent.items()
               if pid in table and table[pid]['name'] in COMPILERS)


def descendants(table: dict, root: int) -> list:
    children = {}
    for row in table.values():
        children.setdefault(row['ppid'], []).append(row['pid'])
    found, stack = [], [root]
    while stack:
        for child in children.get(stack.pop(), []):
            found.append(child)
            stack.append(child)
    return found


def proc_args_env(pid: int):
    """argv and environment of a same-user process (sysctl KERN_PROCARGS2).

    ps prints argv joined by spaces, which breaks paths such as
    "Application Support"; the kernel copy keeps each argument separate.
    """
    libc = ctypes.CDLL(None, use_errno=True)
    mib = (ctypes.c_int * 3)(1, 49, pid)  # CTL_KERN, KERN_PROCARGS2
    size = ctypes.c_size_t(0)
    if libc.sysctl(mib, 3, None, ctypes.byref(size), None, 0) != 0 or not size.value:
        raise OSError(ctypes.get_errno(), f'cannot read arguments of pid {pid}')
    buffer = ctypes.create_string_buffer(size.value)
    if libc.sysctl(mib, 3, buffer, ctypes.byref(size), None, 0) != 0:
        raise OSError(ctypes.get_errno(), f'cannot read arguments of pid {pid}')
    return parse_procargs(buffer.raw[:size.value])


def parse_procargs(data: bytes):
    argc = struct.unpack_from('i', data, 0)[0]
    rest = data[4:]
    position = rest.index(b'\0')  # end of exec path
    while position < len(rest) and rest[position] == 0:
        position += 1
    strings = rest[position:].split(b'\0')
    argv = [s.decode(errors='replace') for s in strings[:argc]]
    env = {}
    for raw in strings[argc:]:
        if not raw:
            break
        key, _, value = raw.decode(errors='replace').partition('=')
        env[key] = value
    return argv, env


def option(argv: list, name: str):
    for index, value in enumerate(argv):
        if value == name and index + 1 < len(argv):
            return argv[index + 1]
        if value.startswith(name + '='):
            return value.split('=', 1)[1]
    return None


def loaded_driver_libraries(pids: list) -> dict:
    """pid -> sorted loaded Vulkan/Metal driver dylib paths, from lsof (the loader's view)."""
    result = {pid: [] for pid in pids}
    if not pids:
        return result
    current = None
    for line in run(['/usr/sbin/lsof', '-n', '-P', '-p', ','.join(map(str, pids)), '-Fpn'], timeout=30).splitlines():
        if line.startswith('p'):
            current = int(line[1:])
        elif line.startswith('n') and current in result:
            path = line[1:]
            if DRIVER_LIBRARIES.match(os.path.basename(path)) and path not in result[current]:
                result[current].append(path)
    return {pid: sorted(paths) for pid, paths in result.items()}


def frontmost():
    """(pid, name) of the frontmost host app, or (None, None)."""
    asn = run(['/usr/bin/lsappinfo', 'front']).strip()
    if not asn:
        return None, None
    name = re.search(r'"([^"]*)"', run(['/usr/bin/lsappinfo', 'info', '-only', 'name', asn]))
    pid = re.search(r'pid\s*=\s*(\d+)', run(['/usr/bin/lsappinfo', 'info', '-only', 'pid', asn]))
    return (int(pid.group(1)) if pid else None), (name.group(1) if name else None)


def gpu_utilization():
    text = run(['/usr/sbin/ioreg', '-r', '-d', '1', '-c', 'IOAccelerator'])
    values = [int(v) for v in re.findall(r'"Device Utilization %"\s*=\s*(\d+)', text)]
    return max(values) if values else None


def power_state():
    batt = run(['/usr/bin/pmset', '-g', 'batt'])
    source = re.search(r"drawing from '([^']+)'", batt)
    settings = run(['/usr/bin/pmset', '-g'])
    low = re.findall(r'lowpowermode\s+(\d)', settings)
    mode = re.findall(r'powermode\s+(\d)', settings)  # 0 automatic, 1 low power, 2 high power
    low_power = (any(v == '1' for v in low) or any(v == '1' for v in mode)) if (low or mode) else None
    return dict(source=source.group(1) if source else None, powermode=mode[0] if mode else None,
                low_power_mode=low_power)


def host_identity():
    return dict(model=run(['/usr/sbin/sysctl', '-n', 'hw.model']).strip(),
                chip=run(['/usr/sbin/sysctl', '-n', 'machdep.cpu.brand_string']).strip(),
                macos=run(['/usr/bin/sw_vers', '-productVersion']).strip(),
                macos_build=run(['/usr/bin/sw_vers', '-buildVersion']).strip())


# ---------------------------------------------------------------- session log

def parse_event(line: str):
    """(kind, payload) for a LIMEN_* JSON event line, else None. Tolerates prefixes."""
    match = EVENT_RE.search(line)
    if not match:
        return None
    try:
        return match.group(1), json.loads(match.group(2))
    except json.JSONDecodeError:
        return None


def parse_capture(line: str):
    """LIMEN_GPU_CAPTURE:worker=N:started=1:path=/x -> dict; path keeps any ':'."""
    index = line.find(CAPTURE_MARK)
    if index < 0:
        return None
    rest, result = line[index + len(CAPTURE_MARK):].strip(), {}
    while rest:
        key, _, rest = rest.partition('=')
        if key == 'path' or key == 'trigger':
            result[key] = rest
            break
        value, _, rest = rest.partition(':')
        result[key] = int(value) if value.isdigit() else value
    return result


def events(lines, kinds=JSON_EVENTS):
    out = {kind: [] for kind in kinds}
    for line in lines:
        parsed = parse_event(line)
        if parsed and parsed[0] in out:
            out[parsed[0]].append(parsed[1])
    return out


def recent_lines(session: Path, max_bytes=6 * 1024 ** 2) -> list:
    """Tail of the rotated session log, oldest line first."""
    chunks, budget = [], max_bytes
    for name in reversed(LOG_PARTS):
        path = session / name
        if not path.is_file() or budget <= 0:
            continue
        size = path.stat().st_size
        with path.open('rb') as handle:
            if size > budget:
                handle.seek(size - budget)
                data = handle.read()
                data = data[data.find(b'\n') + 1:]
            else:
                data = handle.read()
        budget -= size
        chunks.append(data)
    return b''.join(reversed(chunks)).decode(errors='replace').splitlines()


class LogCursor:
    """Read exactly the lines written after construction, across log rotation.

    The app renames output.log to output.1.log (and so on) when it rotates, so
    the inode recorded at start still identifies where reading must resume.
    """

    def __init__(self, session: Path):
        self.session = session
        stat = (session / 'output.log').stat()
        self.inode, self.offset = stat.st_ino, stat.st_size
        self.truncated = False

    def read_new(self) -> list:
        chunks, found = [], False
        for name in LOG_PARTS:
            path = self.session / name
            if not path.is_file():
                continue
            stat = path.stat()
            if not found and stat.st_ino == self.inode:
                found = True
                with path.open('rb') as handle:
                    handle.seek(self.offset)
                    chunks.append(handle.read())
            elif found:
                chunks.append(path.read_bytes())
        if not found:  # rotated out of all parts: return what is left, flagged
            self.truncated = True
            chunks = [(self.session / n).read_bytes() for n in LOG_PARTS if (self.session / n).is_file()]
        text = b''.join(chunks).decode(errors='replace')
        last = (self.session / 'output.log').stat()
        self.inode, self.offset = last.st_ino, last.st_size
        return text.splitlines()


def window_reports(baseline: list, new: list, gap_ms=GAP_MS) -> list:
    """Reports for one window, keeping the carried-over baseline only if recent.

    The baseline is the last report seen before the window. After a settle
    wait or a long pause it can be minutes old, and its interval would mix
    loading or menu frames into the window (132 s and 206 s on 2026-11-12).
    """
    if baseline and new:
        first = next((r for r in new if isinstance(r.get('sample_ms'), (int, float))), None)
        last = baseline[-1].get('sample_ms')
        if first is not None and isinstance(last, (int, float)) and first['sample_ms'] - last > 2 * gap_ms:
            return list(new)
    return list(baseline) + list(new)


def fps_from_reports(reports: list, wrap=COUNTER_WRAP, gap_ms=GAP_MS) -> dict:
    """Frames per second from consecutive LIMEN_DISPLAY_REPORT samples.

    buffer_commits is cumulative, so a missing report only lengthens one
    interval. A decrease is a wrap when the old value was in the top half of
    the counter range; otherwise (compositor restart, new guest clock) the
    interval is dropped and counted as a reset.
    """
    commits = elapsed = 0
    intervals = gaps = resets = wraps = malformed = app_changes = 0
    apps, refresh, sizes = [], set(), set()
    previous = None
    for report in reports:
        c, ms = report.get('buffer_commits'), report.get('sample_ms')
        if not isinstance(c, int) or not isinstance(ms, (int, float)):
            malformed += 1
            continue
        name = report.get('app_name')
        if name not in apps:
            apps.append(name)
        if report.get('refresh_millihz') is not None:
            refresh.add(report['refresh_millihz'])
        if report.get('width') is not None:
            sizes.add(f"{report['width']}x{report.get('height')}")
        if previous is not None:
            if report.get('compositor_pid') != previous.get('compositor_pid'):
                resets += 1
            else:
                dms, dc = ms - previous['sample_ms'], c - previous['buffer_commits']
                if dms <= 0:
                    resets += 1
                elif dc < 0 and previous['buffer_commits'] >= wrap // 2 and c < wrap // 2:
                    dc += wrap
                    wraps += 1
                elif dc < 0:
                    resets += 1
                    dms = 0
                if dms > 0:
                    if dms > gap_ms:
                        gaps += 1
                    if name != previous.get('app_name'):
                        app_changes += 1
                    commits += dc
                    elapsed += dms
                    intervals += 1
        previous = report
    return dict(fps=round(commits * 1000.0 / elapsed, 2) if elapsed else None,
                frames=commits, measured_ms=elapsed, intervals=intervals, gaps=gaps,
                resets=resets, wraps=wraps, malformed=malformed, app_changes=app_changes,
                app_names=apps, refresh_millihz=sorted(refresh), sizes=sorted(sizes))


def latest_per_worker(reports: list) -> dict:
    latest = {}
    for report in reports:
        if isinstance(report.get('worker'), int):
            latest[report['worker']] = report
    return latest


def select_game_worker(reports: list, alive=None):
    """The game's renderer worker: the one whose latest ENCODERS report has the most draws."""
    candidates = [r for pid, r in latest_per_worker(reports).items() if alive is None or pid in alive]
    if not candidates:
        return None
    best = max(candidates, key=lambda r: (r.get('draws', 0), r.get('cmd_buffers', 0)))
    return best['worker'] if best.get('draws', 0) or best.get('cmd_buffers', 0) else None


def encoder_summary(reports: list, worker) -> dict | None:
    """Per-second rates over the window's ENCODERS reports for one worker."""
    mine = [r for r in reports if r.get('worker') == worker]
    if not mine:
        return None
    seconds = sum(float(r.get('seconds', 0) or 0) for r in mine)
    rates = {key: round(sum(r.get(key, 0) for r in mine) / seconds, 1) if seconds else None
             for key in ENCODER_RATES}
    latest = mine[-1]
    sites = sorted((latest.get('sites') or {}).items(), key=lambda kv: -sum(kv[1]) if isinstance(kv[1], list) else 0)

    def per_cb(key):
        if rates.get('cmd_buffers') and rates.get(key) is not None:
            return round(rates[key] / rates['cmd_buffers'], 2)
        return None
    return dict(worker=worker, reports=len(mine), seconds=round(seconds, 2), per_second=rates,
                draws_per_render_encoder=round(rates['draws'] / rates['render_encoders'], 1)
                if rates.get('render_encoders') else None,
                render_encoders_per_cmd_buffer=per_cb('render_encoders'),
                heap_peak_kb=max(r.get('heap_peak_kb', 0) for r in mine),
                top_sites=sites[:6], latest={k: v for k, v in latest.items() if k != 'sites'})


def compile_events(lines: list, worker=None) -> dict:
    found = events(lines, ('LIMEN_SHADER_COMPILE', 'LIMEN_PIPELINE_FUTURE'))
    compiles = [e for e in found['LIMEN_SHADER_COMPILE'] if worker is None or e.get('worker') == worker]
    futures = [e for e in found['LIMEN_PIPELINE_FUTURE']
               if (worker is None or e.get('worker') == worker) and e.get('phase') == 'end']
    paths = {}
    for event in compiles:
        paths[event.get('path')] = paths.get(event.get('path'), 0) + 1
    elapsed = [e.get('elapsed_ns', 0) / 1e6 for e in futures]
    return dict(shader_compiles=len(compiles), by_path=paths, pipeline_futures_ended=len(futures),
                pipeline_future_ms_max=round(max(elapsed), 2) if elapsed else None)


def session_stack(session: Path) -> dict:
    """Selected stack and renderer options from session.txt (identity for A/B)."""
    result = {}
    path = session / 'session.txt'
    if not path.is_file():
        return result
    for line in path.read_text(errors='replace').splitlines():
        if ': ' in line and not line.startswith(('VIRGL_', 'RENDER_')):
            key, value = line.split(': ', 1)
            if key in ('Desktop', 'Selected stack') or key.startswith(('D3d', 'Vulkan', 'OpenGl')):
                result[key] = value
        elif line.startswith('LIMEN_') and '=' in line:
            key, value = line.split('=', 1)
            result[key] = value
    return result


# ---------------------------------------------------------------- discovery

def bundle_of(path) -> str | None:
    """The .app bundle that contains an executable path, or None."""
    match = re.match(r'^(.*?\.app)/Contents/', str(path or ''))
    return match.group(1) if match else None


def started_epoch(pid):
    """Process start time (epoch seconds) from ps lstart, or None."""
    text = run(['/bin/ps', '-o', 'lstart=', '-p', str(pid)]).strip()
    try:
        return time.mktime(time.strptime(text, '%a %b %d %H:%M:%S %Y'))
    except ValueError:
        return None


def find_vmm():
    out = run(['/usr/bin/pgrep', '-f', 'limen-vmm hvf-boot']).split()
    pids = [int(p) for p in out if p.isdigit() and int(p) != os.getpid()]
    return pids


def app_state_from(vmm_argv, app_argv):
    disk = option(vmm_argv, '--disk')
    if disk and '/machines/' in disk:
        return Path(disk.split('/machines/', 1)[0])
    root = option(app_argv, '--application-support-root')
    return Path(root) if root else DEFAULT_APP_STATE


def newest_session(app_state: Path, app_pid=None):
    logs = app_state / 'Logs'
    sessions = [p for p in logs.glob('session-*') if p.is_dir()]
    if app_pid is not None:
        mine = [p for p in sessions if p.name.endswith(f'-{app_pid}')]
        sessions = mine or sessions

    def key(path):
        files = [path / n for n in LOG_PARTS if (path / n).is_file()]
        size = sum(f.stat().st_size for f in files)
        return (size > 0, max((f.stat().st_mtime for f in files), default=0))
    return max(sessions, key=key) if sessions else None


class Session:
    """Everything `status` reports; other subcommands build on it."""

    def __init__(self, args, table=None):
        self.errors, self.warnings = [], []
        self.table = table or processes()
        vmms = find_vmm()
        if len(vmms) > 1:
            self.warnings.append(f'several VMMs running ({vmms}); using the newest; pass --vmm-pid')
        self.vmm = getattr(args, 'vmm_pid', None) or (max(vmms) if vmms else None)
        if self.vmm is None or self.vmm not in self.table:
            raise SystemExit('No running Limen VMM (limen-vmm hvf-boot). Start a session in the app first.')
        self.vmm_argv, self.vmm_env = self._args(self.vmm)
        self.app = self.table[self.vmm]['ppid']
        self.app_argv, _ = self._args(self.app)
        self.app_state = Path(args.application_support_root) if args.application_support_root \
            else app_state_from(self.vmm_argv, self.app_argv)
        self.session = Path(args.session) if getattr(args, 'session', None) else newest_session(self.app_state, self.app)
        if self.session is None or not (self.session / 'output.log').is_file():
            raise SystemExit(f'No session log under {self.app_state}/Logs')
        self.ssh_port = option(self.vmm_argv, '--ssh-port')
        self.ssh_key = getattr(args, 'ssh_key', None)
        running = self.app_state / 'DeveloperAccess/running.json'
        try:
            data = json.loads(running.read_text())
            if data.get('pid') == self.vmm and data.get('port'):
                self.ssh_port = str(data['port'])
        except (OSError, ValueError):
            pass
        self.workers = [pid for pid in descendants(self.table, self.vmm)
                        if self.table[pid]['name'] == 'virgl_render_server'
                        and self.table.get(self.table[pid]['ppid'], {}).get('name') == 'virgl_render_server']
        self.bundle = bundle_of(self.table.get(self.app, {}).get('comm')) \
            or bundle_of(self.table[self.vmm]['comm'])
        if not bundle_of(self.table.get(self.app, {}).get('comm')):
            self.warnings.append(f'the VMM ({self.vmm}) was not started by the Limen app (developer run?); '
                                 f'check that {self.session} is its log or pass --session')
        started = started_epoch(self.vmm)
        log_mtime = (self.session / 'output.log').stat().st_mtime
        if started and log_mtime < started - 5:
            self.warnings.append(f'{self.session.name} was last written before the VMM started: it is not '
                                 'this VM\'s log; pass --session')
        self.lines = recent_lines(self.session)
        found = events(self.lines, ('LIMEN_DISPLAY_REPORT', 'LIMEN_KK_ENCODERS'))
        self.display = found['LIMEN_DISPLAY_REPORT']
        self.encoders = found['LIMEN_KK_ENCODERS']
        self.game_worker = getattr(args, 'worker', None) or select_game_worker(self.encoders, set(self.workers))
        self.libraries = loaded_driver_libraries(self.workers)
        self.stack = session_stack(self.session)

    def _args(self, pid):
        try:
            return proc_args_env(pid)
        except (OSError, ValueError):
            return run(['/bin/ps', '-ww', '-o', 'args=', '-p', str(pid)]).split(), {}

    def disk(self):
        disk = option(self.vmm_argv, '--disk')
        return Path(disk) if disk else None

    def worker_env(self, pid) -> dict:
        """Renderer options of a worker from its real environment (not the app's settings)."""
        if pid is None:
            return {}
        try:
            _, env = proc_args_env(pid)
        except (OSError, ValueError):
            return {}
        return {k: v for k, v in sorted(env.items())
                if k.startswith(('LIMEN_', 'VK_', 'MTL_', 'MVK_', 'VIRGL_', 'VN_', 'DYLD_'))
                and not VOLATILE_ENV.search(k)}

    def nice(self) -> dict:
        pids = {'app': [self.app], 'vmm': [self.vmm], 'workers': self.workers}
        return {role: {str(pid): self.table[pid]['nice'] for pid in group if pid in self.table}
                for role, group in pids.items()}

    def identity(self, front_fraction=None) -> dict:
        nice = self.nice()
        latest = self.display[-1] if self.display else {}
        game_libs = self.libraries.get(self.game_worker, [])
        app_binary = self.table[self.app]['comm'] if bundle_of(self.table.get(self.app, {}).get('comm')) \
            else self.table[self.vmm]['comm']
        return dict(host=host_identity(), power=power_state(),
                    app_bundle=self.bundle,
                    runtime=os.path.basename(str(Path(option(self.vmm_argv, '--kernel') or '').parents[1]))
                    if option(self.vmm_argv, '--kernel') else None,
                    guest_app=latest.get('app_name'), refresh_millihz=latest.get('refresh_millihz'),
                    display_size=f"{latest.get('width')}x{latest.get('height')}" if latest else None,
                    game_worker=self.game_worker, game_worker_driver=game_libs,
                    game_worker_driver_sha256=content_identity(game_libs),
                    app_binary_sha256=file_sha256(app_binary),
                    game_worker_env=self.worker_env(self.game_worker),
                    nice=nice, nice_all_zero=all(v == 0 for group in nice.values() for v in group.values()),
                    frontmost_fraction=front_fraction, stack=self.stack)

    def problems(self, identity) -> list:
        issues = list(self.warnings)
        for role, group in identity['nice'].items():
            for pid, value in group.items():
                if value:
                    issues.append(f'{role} {pid} runs at nice {value}: timings are invalid '
                                  '(zsh `cmd &` gives nice 5; launch from the app or `setopt no_bg_nice`)')
        for pid, paths in self.libraries.items():
            if any(p.startswith('/opt/homebrew') for p in paths):
                issues.append(f'worker {pid} loaded a Homebrew driver library: {paths}')
        if self.game_worker is None:
            issues.append('no renderer worker with draws in LIMEN_KK_ENCODERS yet (pass --worker PID)')
        elif not any('kosmickrisp' in p or 'MoltenVK' in p for p in identity['game_worker_driver']):
            issues.append(f'game worker {self.game_worker} has no Vulkan driver dylib mapped')
        if identity['power'].get('source') not in (None, 'AC Power') or identity['power'].get('low_power_mode'):
            issues.append(f"power: {identity['power']} (battery/Low Power Mode results are exploratory)")
        if free_gib() < 100:
            issues.append(f'only {free_gib():.0f} GiB free on /System/Volumes/Data')
        return issues


# ---------------------------------------------------------------- status

def cmd_status(args):
    session = Session(args)
    front_pid, front_name = frontmost()
    identity = session.identity(1.0 if front_pid == session.app else 0.0)
    latest_encoders = latest_per_worker(session.encoders)
    workers = []
    for pid in session.workers:
        row = session.table[pid]
        enc = latest_encoders.get(pid, {})
        workers.append(dict(pid=pid, nice=row['nice'], rss_mib=round(row['rss_kb'] / 1024),
                            draws=enc.get('draws'), cmd_buffers=enc.get('cmd_buffers'),
                            seconds=enc.get('seconds'), game=pid == session.game_worker,
                            libraries=session.libraries.get(pid, [])))
    log = session.session / 'output.log'
    result = dict(kind='status', time=time.strftime('%Y-%m-%dT%H:%M:%S%z'), app_pid=session.app,
                  vmm_pid=session.vmm, app_state=str(session.app_state), session=str(session.session),
                  log_age_s=round(time.time() - log.stat().st_mtime, 1), ssh_port=session.ssh_port,
                  frontmost=dict(pid=front_pid, name=front_name, limen=front_pid == session.app),
                  free_gib=round(free_gib(), 1), workers=workers, identity=identity,
                  problems=session.problems(identity))
    if not result['frontmost']['limen']:
        result['problems'].append(f'Limen is not frontmost ({front_name}); occluded or background '
                                  'windows change frame pacing and GPU load')
    if args.json:
        write_json(Path(args.json), result)
    print_status(result)
    return 0


def print_status(r):
    i = r['identity']
    print(f"Limen session  (app {r['app_pid']}, VMM {r['vmm_pid']})")
    print(f"  app-state   {r['app_state']}")
    print(f"  session log {r['session']}  (written {r['log_age_s']} s ago)")
    print(f"  bundle      {i['app_bundle']}")
    print(f"  runtime     {i['runtime']}")
    stack = i['stack']
    print(f"  stack       {stack.get('Selected stack')} (desktop {stack.get('Desktop')}); "
          + ' '.join(f'{k}={v}' for k, v in stack.items() if k.startswith('LIMEN_')))
    hz = i['refresh_millihz'] / 1000 if i['refresh_millihz'] else None
    print(f"  guest app   {i['guest_app']}  {i['display_size']} @ {hz} Hz")
    print(f"  frontmost   {r['frontmost']['name']} (pid {r['frontmost']['pid']})"
          + ('' if r['frontmost']['limen'] else '  <- Limen is NOT frontmost'))
    print("  nice        " + ', '.join(f'{role} ' + '/'.join(f'{v}' for v in g.values()) for role, g in i['nice'].items()))
    print(f"  power       {i['power']}")
    print(f"  ssh port    {r['ssh_port']}")
    print(f"  free disk   {r['free_gib']} GiB")
    print('  renderer workers (draws/cmd buffers in the latest 5 s report):')
    for w in r['workers']:
        drivers = [p for p in w['libraries'] if 'kosmickrisp' in p or 'MoltenVK' in p]
        libs = ', '.join(drivers if w['game'] else [os.path.basename(p) for p in drivers]) or 'no driver mapped'
        mark = '  <- game' if w['game'] else ''
        print(f"    {w['pid']:>6} nice {w['nice']} rss {w['rss_mib']:>5} MiB draws {w['draws']} "
              f"cb {w['cmd_buffers']}  {libs}{mark}")
    for problem in r['problems']:
        print(f'  ! {problem}')


# ---------------------------------------------------------------- sample

def wait_settled(cap_s: float, quiet_s=20.0, step=2.0) -> dict:
    """Wait until compiler processes stay under 20% CPU for quiet_s seconds."""
    start = time.monotonic()
    calm_since = None
    before, t0 = processes(), time.monotonic()
    while True:
        time.sleep(step)
        after, t1 = processes(), time.monotonic()
        busy = compile_percent(after, cpu_percent(before, after, t1 - t0))
        before, t0 = after, t1
        if busy < COMPILE_BUSY_PERCENT:
            calm_since = calm_since or t1
            if t1 - calm_since >= quiet_s:
                return dict(settled=True, waited_s=round(t1 - start, 1))
        else:
            calm_since = None
        if t1 - start >= cap_s:
            return dict(settled=False, waited_s=round(t1 - start, 1), last_compile_cpu=round(busy, 1))
        print(f'  waiting for shader compiles to settle: compiler CPU {busy:.0f}%', file=sys.stderr)


def measure_window(session: Session, seconds: float) -> dict:
    """One measurement window: fps, GPU, host CPU, encoders, frontmost."""
    baseline = session.display[-1:] if session.display else []
    cursor = LogCursor(session.session)
    before, gpu_before = processes(), gpu_client_sample()
    t0 = time.monotonic()
    util, front = [], []
    deadline = t0 + seconds
    while True:
        pid, name = frontmost()
        front.append(pid == session.app)
        value = gpu_utilization()
        if value is not None:
            util.append(value)
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        time.sleep(min(1.0, remaining))
    after, gpu_after = processes(), gpu_client_sample()
    elapsed = time.monotonic() - t0
    lines = cursor.read_new()
    found = events(lines, ('LIMEN_DISPLAY_REPORT', 'LIMEN_KK_ENCODERS'))
    session.display.extend(found['LIMEN_DISPLAY_REPORT'])
    session.encoders.extend(found['LIMEN_KK_ENCODERS'])
    fps = fps_from_reports(window_reports(baseline, found['LIMEN_DISPLAY_REPORT']))
    worker = session.game_worker or select_game_worker(found['LIMEN_KK_ENCODERS'], set(session.workers))
    percent = cpu_percent(before, after, elapsed)
    top = sorted(percent.items(), key=lambda kv: -kv[1])[:12]
    limen_pids = {session.app, session.vmm, *session.workers}
    clients = busy_clients(gpu_before[0], gpu_after[0], gpu_after[1] - gpu_before[1])
    contention = [c for c in clients if c['pid'] not in limen_pids and c['name'] != 'WindowServer'
                  and c['gpu_percent'] >= 2.0]
    compile_cpu = compile_percent(after, percent)
    return dict(seconds=round(elapsed, 2), fps=fps,
                gpu_util=dict(mean=round(statistics.mean(util), 1) if util else None,
                              min=min(util, default=None), max=max(util, default=None), samples=len(util)),
                gpu_clients=clients, gpu_contention=contention,
                frontmost_fraction=round(sum(front) / len(front), 2) if front else None,
                cpu=dict(app=round(percent.get(session.app, 0), 1), vmm=round(percent.get(session.vmm, 0), 1),
                         game_worker=round(percent.get(worker, 0), 1) if worker else None,
                         compilers=round(compile_cpu, 1),
                         top=[dict(pid=p, name=after[p]['name'], nice=after[p]['nice'], cpu=round(v, 1))
                              for p, v in top]),
                compile_active=compile_cpu > COMPILE_BUSY_PERCENT,
                compile_log=compile_events(lines, worker),
                game_worker=worker, encoders=encoder_summary(found['LIMEN_KK_ENCODERS'], worker),
                log_truncated=cursor.truncated)


def cmd_sample(args):
    session = Session(args)
    settle = wait_settled(args.settle_cap) if args.wait_settled else None
    windows = []
    for index in range(args.repeat):
        window = measure_window(session, args.seconds)
        windows.append(window)
        print_window(window, index + 1, args.repeat)
    fronts = [w['frontmost_fraction'] for w in windows if w['frontmost_fraction'] is not None]
    identity = session.identity(round(statistics.mean(fronts), 2) if fronts else None)
    session.game_worker = session.game_worker or next((w['game_worker'] for w in windows if w['game_worker']), None)
    identity['game_worker'] = session.game_worker
    identity['game_worker_driver'] = session.libraries.get(session.game_worker, [])
    identity['game_worker_driver_sha256'] = content_identity(identity['game_worker_driver'])
    identity['game_worker_env'] = session.worker_env(session.game_worker)
    fps_values = [w['fps']['fps'] for w in windows if w['fps']['fps'] is not None]
    result = dict(kind='sample', label=args.label, time=time.strftime('%Y-%m-%dT%H:%M:%S%z'),
                  session=str(session.session), settle=settle, identity=identity, windows=windows,
                  aggregate=dict(fps_median=round(statistics.median(fps_values), 2) if fps_values else None,
                                 fps_min=min(fps_values, default=None), fps_max=max(fps_values, default=None),
                                 gpu_util_mean=round(statistics.mean([w['gpu_util']['mean'] for w in windows
                                                                      if w['gpu_util']['mean'] is not None]), 1)
                                 if any(w['gpu_util']['mean'] is not None for w in windows) else None,
                                 compile_active_windows=sum(w['compile_active'] for w in windows)),
                  problems=session.problems(identity))
    if identity['frontmost_fraction'] is not None and identity['frontmost_fraction'] < 1.0:
        result['problems'].append(f"Limen was frontmost for {identity['frontmost_fraction']:.0%} of the samples")
    if result['aggregate']['compile_active_windows']:
        result['problems'].append('shader compilation was active (compiler CPU > 20%); use --wait-settled')
    if settle and not settle['settled']:
        result['problems'].append(f"compiles did not settle within {args.settle_cap:.0f} s")
    for window in windows:
        for client in window['gpu_contention']:
            result['problems'].append(f"GPU contention: {client['name']} ({client['pid']}) used "
                                      f"{client['gpu_percent']}% of the GPU")
    result['problems'] = list(dict.fromkeys(result['problems']))
    if args.repeat > 1:
        a = result['aggregate']
        print(f"fps median {a['fps_median']} (min {a['fps_min']}, max {a['fps_max']}), "
              f"GPU util mean {a['gpu_util_mean']}%")
    for problem in result['problems']:
        print(f'  ! {problem}')
    if args.json:
        write_json(Path(args.json), result)
        print(f'wrote {args.json}')
    return 0


def print_window(w, index, count):
    f, g, c = w['fps'], w['gpu_util'], w['cpu']
    head = f'[{index}/{count}] ' if count > 1 else ''
    front = f"{w['frontmost_fraction']:.0%}" if w['frontmost_fraction'] is not None else '?'
    print(f"{head}{w['seconds']} s: {f['fps']} fps ({f['frames']} frames over {f['measured_ms']} ms; "
          f"{f['app_names']}), GPU util {g['mean']}% (min {g['min']}, max {g['max']}), "
          f"Limen frontmost {front}")
    print(f"  host CPU: VMM {c['vmm']}%, game worker {c['game_worker']}%, app {c['app']}%, "
          f"compilers {c['compilers']}%{'  <- compiling' if w['compile_active'] else ''}")
    print('  top: ' + ', '.join(f"{t['name']}({t['pid']}) {t['cpu']}%" for t in c['top'][:6]))
    e = w['encoders']
    if e:
        r = e['per_second']
        print(f"  worker {e['worker']} per s: draws {r['draws']}, cmd buffers {r['cmd_buffers']}, "
              f"render enc {r['render_encoders']}, compute interrupts {r['compute_interrupts']}, "
              f"one-draw passes {r['render_one_draw']}, dispatches {r['dispatches']}, "
              f"tess batches {r['tess_batches']}; heap peak {e['heap_peak_kb']} KiB")
    else:
        print('  no LIMEN_KK_ENCODERS report for the game worker in this window (reports come every 5 s)')
    if f['gaps'] or f['resets'] or f['app_changes']:
        print(f"  display reports: {f['gaps']} gaps, {f['resets']} resets, {f['app_changes']} app changes")


# ---------------------------------------------------------------- GPU intervals

def iter_xctrace_rows(path: Path):
    """Yield {column: (fmt, text) | None} rows from an xctrace table export.

    xctrace writes each distinct value once with an id and refers back to it
    with ref=, so values are remembered by id while the file streams past.
    """
    columns, ids = None, {}
    with open(path, 'rb') as source:
        yield from _xctrace_rows(source, columns, ids)


def _xctrace_rows(source, columns, ids):
    for _, element in ET.iterparse(source, events=('end',)):
        if element.tag == 'schema':
            columns = [c.findtext('mnemonic') for c in element.findall('col')]
        elif element.tag == 'row' and columns:
            for node in element.iter():
                if node.get('id'):
                    ids[node.get('id')] = (node.get('fmt'), node.text)
            row = {}
            for column, child in zip(columns, list(element)):
                if child.tag == 'sentinel':
                    row[column] = None
                elif child.get('ref'):
                    row[column] = ids.get(child.get('ref'))
                else:
                    row[column] = (child.get('fmt'), child.text)
            element.clear()
            yield row


def _number(value):
    text = value[1] if value else None
    return int(text) if text and text.lstrip('-').isdigit() else 0


def _fmt(value):
    return value[0] if value else None


BUCKETS = ((20e3, '<20us'), (100e3, '<100us'), (1e6, '<1ms'), (5e6, '<5ms'), (float('inf'), '>=5ms'))


def summarize_intervals(path: Path, worker=None, fps=None, top=10) -> dict:
    """Per-channel GPU time for the game worker from a metal-gpu-intervals export.

    Only depth-0 rows count (nested rows overlap their parent). Rows without a
    process are mostly the attached worker's but are not attributed by
    Instruments, so they are counted with it and reported separately.
    """
    owners, others = {'worker': 0, 'unattributed': 0}, {}
    intervals, longest = {}, []
    first, last, rows, nested = None, None, 0, 0
    for row in iter_xctrace_rows(path):
        rows += 1
        depth = _fmt(row.get('event-depth'))
        if depth not in (None, '0'):
            nested += 1
            continue
        start, duration = _number(row.get('start')), _number(row.get('duration'))
        first = start if first is None else min(first, start)
        last = start + duration if last is None else max(last, start + duration)
        process = _fmt(row.get('process'))
        match = re.search(r'\((\d+)\)\s*$', process or '')
        if process is None:
            owner = 'unattributed'
        elif worker is None or (match and int(match.group(1)) == worker):
            owner = 'worker'
        else:
            others[process] = others.get(process, 0) + duration
            continue
        owners[owner] += 1
        channel = _fmt(row.get('channel-name')) or '?'
        intervals.setdefault(channel, []).append((start, start + duration))
        longest.append((duration, start, channel, _fmt(row.get('encoder-id')),
                        _fmt(row.get('cmdbuffer-id')), owner, (_fmt(row.get('event-label')) or '')[:60]))
        if len(longest) > top * 20:
            longest = sorted(longest, reverse=True)[:top]
    window_ms = (last - first) / 1e6 if first is not None else 0
    frames = fps * window_ms / 1000 if fps and window_ms else None
    channels = {}
    for channel, spans in sorted(intervals.items()):
        accumulated = sum(b - a for a, b in spans)
        buckets = {}
        for a, b in spans:
            label = next(name for limit, name in BUCKETS if b - a < limit)
            count, total = buckets.get(label, (0, 0.0))
            buckets[label] = (count + 1, total + (b - a) / 1e6)
        channels[channel] = dict(count=len(spans), accumulated_ms=round(accumulated / 1e6, 2),
                                 union_ms=round(union(spans) / 1e6, 2),
                                 avg_us=round(accumulated / len(spans) / 1e3, 1),
                                 ms_per_frame=round(accumulated / 1e6 / frames, 3) if frames else None,
                                 buckets={name: [buckets[name][0], round(buckets[name][1], 2)]
                                          for _, name in BUCKETS if name in buckets})
    busy = union([s for spans in intervals.values() for s in spans]) / 1e6
    busy_percent = round(100 * busy / window_ms, 1) if window_ms else None
    hint = None
    if busy_percent is not None:
        if busy_percent >= 90:
            hint = 'GPU busy >= 90% of the window: likely GPU-bound; look at the longest channel and passes'
        elif busy_percent < 60:
            hint = ('GPU idle for much of the window: likely CPU/submission-bound (guest, transport or '
                    'driver encoding); sample host/guest CPU next')
    return dict(rows=rows, nested_rows=nested, owners=owners,
                other_processes_ms={k: round(v / 1e6, 2) for k, v in sorted(others.items(), key=lambda kv: -kv[1])},
                window_ms=round(window_ms, 2), fps=fps, frames=round(frames, 1) if frames else None,
                channels=channels, busy_union_ms=round(busy, 2), busy_percent=busy_percent,
                busy_ms_per_frame=round(busy / frames, 3) if frames else None,
                longest=[dict(duration_ms=round(d / 1e6, 3), at_ms=round((s - first) / 1e6, 2), channel=c,
                              encoder=e, cmdbuffer=cb, owner=o, label=lbl)
                         for d, s, c, e, cb, o, lbl in sorted(longest, reverse=True)[:top]],
                hint=hint,
                semantics='depth-0 metal-gpu-intervals of the attached worker plus unattributed rows; '
                          'channels overlap, so per-channel union can exceed busy share')


def format_intervals(s: dict) -> str:
    lines = [f"window {s['window_ms']} ms, fps {s['fps']}, frames {s['frames']}; "
             f"busy union {s['busy_union_ms']} ms = {s['busy_percent']}% "
             f"({s['busy_ms_per_frame']} ms/frame)",
             f"rows {s['rows']} (nested {s['nested_rows']}); worker {s['owners']['worker']}, "
             f"unattributed {s['owners']['unattributed']}"]
    for channel, c in s['channels'].items():
        buckets = ', '.join(f'{name} {c["buckets"][name][0]}/{c["buckets"][name][1]}ms'
                            for _, name in BUCKETS if name in c['buckets'])
        lines.append(f"  {channel:<9} n {c['count']:>6}  sum {c['accumulated_ms']:>8} ms  union {c['union_ms']:>8} ms"
                     f"  {c['ms_per_frame']} ms/frame  avg {c['avg_us']} us  [{buckets}]")
    if s['other_processes_ms']:
        others = sorted(s['other_processes_ms'].items(), key=lambda kv: -kv[1])
        lines.append('  other processes: ' + ', '.join(f'{k} {v} ms' for k, v in others))
    lines.append('  longest intervals:')
    for item in s['longest']:
        lines.append(f"    {item['duration_ms']:>8} ms at {item['at_ms']:>8} ms  {item['channel']:<9} "
                     f"enc {item['encoder']} cb {item['cmdbuffer']} {item['owner']} {item['label']}")
    if s['hint']:
        lines.append(f"  hint: {s['hint']}")
    return '\n'.join(lines)


def temp_dirs():
    dirs = {Path(tempfile.gettempdir()).resolve()}
    user = run(['/usr/bin/getconf', 'DARWIN_USER_TEMP_DIR']).strip()
    if user:
        dirs.add(Path(user).resolve())
    return dirs


def spill_entries() -> set:
    """xctrace spill files (instruments*, *.ktrace) in the per-user temporary directories."""
    found = set()
    for directory in temp_dirs():
        for pattern in ('instruments*', '*.ktrace', '*/*.ktrace'):
            found.update(directory.glob(pattern))
    return found


def path_size(path: Path) -> int:
    if path.is_dir() and not path.is_symlink():
        return sum(p.stat().st_size for p in path.rglob('*') if p.is_file() and not p.is_symlink())
    return path.lstat().st_size if path.exists() else 0


def remove_new_spill(before: set) -> dict:
    """Delete spill files created since `before` that no process holds open."""
    removed, kept, freed = [], [], 0
    for path in sorted(spill_entries() - before):
        if run(['/usr/sbin/lsof', '-t', '+D' if path.is_dir() else '--', str(path)]).strip():
            kept.append(str(path))
            continue
        size = path_size(path)
        try:
            shutil.rmtree(path) if path.is_dir() and not path.is_symlink() else path.unlink()
            removed.append(str(path))
            freed += size
        except OSError:
            kept.append(str(path))
    return dict(removed=removed, kept_open=kept, freed_gib=round(freed / 1024 ** 3, 2))


def export_intervals(trace: Path, output: Path) -> int:
    with output.with_suffix('.export.log').open('w') as log:
        return subprocess.run(['xcrun', 'xctrace', 'export', '--input', str(trace), '--xpath',
                               '/trace-toc/run[@number="1"]/data/table[@schema="metal-gpu-intervals"]',
                               '--output', str(output)], stdout=log, stderr=subprocess.STDOUT,
                              timeout=600).returncode


def results_dir(args, prefix) -> Path:
    if args.out:
        return Path(args.out)
    return RESULTS_ROOT / (args.name or f'{prefix}-{now_stamp()}')


def xctrace_available() -> bool:
    """True when an Xcode with xctrace is selected (never triggers the CLT install prompt)."""
    developer = run(['/usr/bin/xcode-select', '-p']).strip()
    if not developer or not Path(developer).is_dir():
        return False
    return bool(run(['/usr/bin/xcrun', '--find', 'xctrace']).strip())


def cmd_gpu_trace(args):
    if args.from_xml:
        summary = summarize_intervals(Path(args.from_xml), args.worker, args.fps, args.top)
        print(format_intervals(summary))
        if args.json:
            write_json(Path(args.json), dict(kind='gpu-trace', source=args.from_xml, summary=summary))
        return 0
    if not xctrace_available():
        raise SystemExit('gpu-trace needs Xcode (it runs `xcrun xctrace`); the Command Line Tools alone '
                         'do not include it. The other commands work without Xcode.')
    session = Session(args)
    worker = session.game_worker
    if worker is None:
        raise SystemExit('No game worker found; pass --worker PID')
    if free_gib() < args.min_free_gib:
        raise SystemExit(f'Only {free_gib():.0f} GiB free; xctrace spills several GiB. Need {args.min_free_gib}.')
    out = results_dir(args, 'live-gpu-trace')
    out.mkdir(parents=True, exist_ok=True)
    trace = out / 'gpu.trace'
    if trace.exists():
        raise SystemExit(f'{trace} exists; choose another --out/--name')
    front_pid, _ = frontmost()
    spill_before = spill_entries()
    cursor = LogCursor(session.session)
    baseline = session.display[-1:]
    print(f'recording {args.seconds} s of Metal Application + GPU on worker {worker} ...')
    result = dict(kind='gpu-trace', label=args.label, time=time.strftime('%Y-%m-%dT%H:%M:%S%z'),
                  worker=worker, seconds=args.seconds, trace=str(trace),
                  frontmost_at_start=front_pid == session.app,
                  identity=session.identity(1.0 if front_pid == session.app else 0.0))
    xml = out / 'metal-gpu-intervals.xml'
    fps = dict(fps=None)
    try:  # spill files are removed even when recording fails or is interrupted
        try:
            with (out / 'record.log').open('w') as log:
                code = subprocess.run(['xcrun', 'xctrace', 'record', '--instrument', 'Metal Application',
                                       '--instrument', 'GPU', '--attach', str(worker),
                                       '--time-limit', f'{args.seconds:g}s', '--output', str(trace)],
                                      stdout=log, stderr=subprocess.STDOUT,
                                      timeout=args.seconds + 180).returncode
        except subprocess.TimeoutExpired:
            code = 'timeout'
        lines = cursor.read_new()
        fps = fps_from_reports(window_reports(baseline, events(lines, ('LIMEN_DISPLAY_REPORT',))['LIMEN_DISPLAY_REPORT']))
        result.update(record_exit=code, fps_during_record=fps)
        if code or not trace.exists():
            result['error'] = f'xctrace record failed ({code}); see {out / "record.log"}'
        elif export_intervals(trace, xml):
            result['error'] = f'xctrace export failed; see {xml.with_suffix(".export.log")}'
        else:
            result['summary'] = summarize_intervals(xml, worker, fps['fps'], args.top)
    finally:
        result['spill_cleanup'] = remove_new_spill(spill_before)
        if not args.keep_xml and xml.exists():
            xml.unlink()
        if args.delete_trace and trace.exists():
            shutil.rmtree(trace)
            result['trace'] = None
        write_json(out / 'gpu-trace.json', result)
    if 'summary' in result:
        text = format_intervals(result['summary'])
        (out / 'gpu-trace-summary.txt').write_text(text + '\n')
        print(text)
    print(f"fps during the record command (includes attach/stop): {fps['fps']}")
    print(f"spill cleanup: removed {len(result['spill_cleanup']['removed'])} "
          f"({result['spill_cleanup']['freed_gib']} GiB), still open {result['spill_cleanup']['kept_open']}")
    if result.get('error'):
        print(f"! {result['error']}")
    print(f'wrote {out}')
    if result['trace']:
        print(RETENTION_NOTE)
    return 1 if result.get('error') else 0


# ---------------------------------------------------------------- guest

GUEST_SCRIPT = r'''
snap() { for d in /proc/[0-9]*; do read -r line 2>/dev/null < "$d/stat" && printf '%s\n' "$line"; done; }
echo "@@meta"; getconf CLK_TCK 2>/dev/null || echo 100; getconf _NPROCESSORS_ONLN 2>/dev/null || echo 0
cat /proc/loadavg; grep -E '^(MemTotal|MemAvailable|SwapTotal|SwapFree):' /proc/meminfo
echo "@@up0"; cat /proc/uptime; echo "@@stat0"; snap
sleep 2
echo "@@up1"; cat /proc/uptime; echo "@@stat1"; snap
echo "@@cmd"
for d in /proc/[0-9]*; do c=$(tr '\000' ' ' < "$d/cmdline" 2>/dev/null | cut -c1-240); [ -n "$c" ] && printf '%s %s\n' "${d#/proc/}" "$c"; done
echo "@@env"
for d in /proc/[0-9]*; do
  e=$(tr '\000' '\n' < "$d/environ" 2>/dev/null | grep -E '^(SteamAppId|STEAM_COMPAT_APP_ID|SteamGameId)=') || continue
  printf '@pid %s\n' "${d#/proc/}"
  tr '\000' '\n' < "$d/environ" 2>/dev/null | grep -E '^(SteamAppId|STEAM_COMPAT_APP_ID|SteamGameId|VKD3D_[A-Z_]*|PROTON_[A-Z_]*|WINEDEBUG|WINEDLLOVERRIDES|DXVK_[A-Z_]*|VK_[A-Z_]*|MESA_[A-Z_]*|ZINK_[A-Z_]*|VN_[A-Z_]*|GALLIUM_[A-Z_]*|LIBGL_[A-Z_]*|LD_PRELOAD|FEX_[A-Z_]*|NPT_[A-Z_]*|LIMEN_[A-Z_]*)=' | cut -c1-300
done
echo "@@vdf"
for f in "$HOME"/.local/share/Steam/userdata/*/config/localconfig.vdf; do
  [ -f "$f" ] || continue; printf '@file %s\n' "$f"
  grep -E '^[[:space:]]*"[0-9]+"[[:space:]]*$|"LaunchOptions"' "$f"
done
echo "@@end"
'''

WINE_SYSTEM = {'wineserver', 'services.exe', 'winedevice.exe', 'explorer.exe', 'plugplay.exe',
               'svchost.exe', 'rpcss.exe', 'tabtip.exe', 'conhost.exe', 'steam.exe', 'rundll32.exe',
               'wineboot.exe', 'start.exe', 'steamwebhelper.exe', 'winedbg.exe', 'cmd.exe',
               'crashpad_handler.exe', 'steamerrorreporter.exe', 'iexplore.exe'}

# Limen's own launch environment sets PROTON_LOG=-fex (Proton log without FEX's
# per-exception log), WINEDEBUG with +loaddll (one line per DLL load) and the
# fossilize/MSC capture layers. Those are product behaviour, not debug runs.
WINE_BENIGN_CHANNELS = {'loaddll', 'timestamp', 'pid', 'tid', 'threadname', 'fex'}
PRODUCT_LAYERS = {'VK_LAYER_fossilize', 'VK_LAYER_LIMEN_msc_device_capture'}


def wine_debug_active(value: str) -> bool:
    """True when WINEDEBUG enables trace/warn/fixme output beyond Limen's defaults."""
    for token in value.split(','):
        if '+' not in token:
            continue
        cls, _, channel = token.partition('+')
        if cls in ('', 'trace', 'warn', 'fixme') and channel not in WINE_BENIGN_CHANNELS:
            return True
    return False


# Variable -> predicate saying whether the value turns on costly logging/overlays.
DEBUG_RULES = {
    'WINEDEBUG': wine_debug_active,
    'PROTON_LOG': lambda v: v not in ('', '0', '-fex'),
    'VKD3D_DEBUG': lambda v: v.lower() not in ('', 'none', 'err', 'error', 'fixme', 'warn'),
    'VKD3D_SHADER_DEBUG': lambda v: v.lower() not in ('', 'none', 'err', 'error', 'fixme', 'warn'),
    'DXVK_LOG_LEVEL': lambda v: v.lower() in ('debug', 'trace'),
    'DXVK_HUD': lambda v: v not in ('', '0'),
    'DXVK_NVAPI_LOG_LEVEL': lambda v: v.lower() in ('trace', 'debug'),
    'GALLIUM_HUD': lambda v: v not in ('', '0'),
    'MESA_DEBUG': lambda v: v not in ('', '0', 'silent'),
    'VK_LOADER_DEBUG': lambda v: v not in ('', '0', 'none'),
    'VK_INSTANCE_LAYERS': lambda v: any(layer and layer not in PRODUCT_LAYERS for layer in v.split(':')),
    'VK_LOADER_LAYERS_ENABLE': lambda v: bool(v),
    'ZINK_DEBUG': lambda v: v not in ('', '0'),
    'VN_DEBUG': lambda v: v not in ('', '0'),
    'MESA_VK_TRACE': lambda v: bool(v),
    'FEX_SILENTLOG': lambda v: v == '0',
    'NPT_DEBUG': lambda v: v not in ('', '0'),
    'LD_PRELOAD': lambda v: bool(v.strip()),
}


def debug_findings(env: dict) -> list:
    return [f'{key}={env[key]}' for key, active in DEBUG_RULES.items() if key in env and active(env[key])]


def launch_option_findings(options: str) -> list:
    """Debug variables assigned in a Steam LaunchOptions string (VAR=value ... %command%)."""
    assigned = dict(m.groups() for m in re.finditer(r'(?:^|\s)([A-Z][A-Z0-9_]*)=(\S*)', options))
    return debug_findings(assigned)


def launch_options(text: str) -> dict:
    """appid -> non-empty LaunchOptions from grep output of localconfig.vdf."""
    result, app = {}, None
    for line in text.splitlines():
        key = re.fullmatch(r'\s*"(\d+)"\s*', line)
        if key:
            app = key.group(1)
            continue
        value = re.search(r'"LaunchOptions"\s+"((?:[^"\\]|\\.)*)"', line)
        if value and value.group(1).strip() and app:
            result[app] = value.group(1).replace('\\"', '"').replace('\\\\', '\\')
    return result


def parse_stat(line: str):
    """pid, comm, utime+stime ticks from /proc/<pid>/stat (comm may contain ')' or spaces)."""
    head, _, tail = line.rpartition(')')
    pid, _, comm = head.partition(' (')
    fields = tail.split()
    return int(pid), comm, int(fields[11]) + int(fields[12])


def parse_guest_output(text: str) -> dict:
    sections, current = {}, None
    for line in text.splitlines():
        if line.startswith('@@'):
            current = line[2:].strip()
            sections[current] = []
        elif current:
            sections[current].append(line)
    meta = sections.get('meta', [])
    hz = int(meta[0]) if meta and meta[0].isdigit() else 100
    cpus = int(meta[1]) if len(meta) > 1 and meta[1].isdigit() else None
    memory = {m.group(1): int(m.group(2)) // 1024 for m in
              (re.match(r'(\w+):\s+(\d+)', line) for line in meta[3:]) if m}
    up0 = float(sections.get('up0', ['0'])[0].split()[0])
    up1 = float(sections.get('up1', ['0'])[0].split()[0])
    elapsed = max(up1 - up0, 1e-6)
    t0 = {}
    for line in sections.get('stat0', []):
        try:
            pid, comm, ticks = parse_stat(line)
            t0[pid] = ticks
        except (ValueError, IndexError):
            pass
    names, cpu = {}, {}
    for line in sections.get('stat1', []):
        try:
            pid, comm, ticks = parse_stat(line)
        except (ValueError, IndexError):
            continue
        names[pid] = comm
        if pid in t0:
            cpu[pid] = round((ticks - t0[pid]) / hz / elapsed * 100, 1)
    commands = {}
    for line in sections.get('cmd', []):
        pid, _, command = line.partition(' ')
        if pid.isdigit():
            commands[int(pid)] = command.strip()
    envs, pid = {}, None
    for line in sections.get('env', []):
        if line.startswith('@pid '):
            pid = int(line.split()[1])
            envs[pid] = {}
        elif pid is not None and '=' in line:
            key, value = line.split('=', 1)
            envs[pid][key] = value
    vdf = '\n'.join(line for line in sections.get('vdf', []) if not line.startswith('@file '))
    return dict(hz=hz, cpus=cpus, loadavg=meta[2] if len(meta) > 2 else None, memory_mib=memory,
                elapsed_s=round(elapsed, 2), cpu=cpu, names=names, commands=commands, envs=envs,
                launch_options=launch_options(vdf), complete='end' in sections)


def exe_name(command: str):
    match = re.search(r'([^\\/ ]+\.exe)\b', command, re.I)
    return match.group(1) if match else None


def select_game_process(parsed: dict, app_id=None):
    """Highest-CPU non-system .exe whose environment names the running Steam app."""
    candidates = []
    for pid, env in parsed['envs'].items():
        name = exe_name(parsed['commands'].get(pid, '')) or parsed['names'].get(pid, '')
        if not name or name.lower() in WINE_SYSTEM or not name.lower().endswith('.exe'):
            continue
        ids = {env.get('SteamAppId'), env.get('STEAM_COMPAT_APP_ID'), env.get('SteamGameId')}
        if app_id and app_id not in ids:
            continue
        candidates.append((parsed['cpu'].get(pid, 0), pid))
    return max(candidates)[1] if candidates else None


class GuestUnavailable(Exception):
    """Developer SSH is off, its key is missing or the connection failed."""


def guest_run(session, remote: list, script, timeout=60):
    """Run `remote` in the guest over developer SSH with `script` on stdin; stdout (bytes or text).

    The commands only read /proc, sysfs and the X display; the script is
    streamed on stdin, so nothing is written inside the guest.
    """
    if not session.ssh_port:
        raise GuestUnavailable('Developer SSH is off for this session (no --ssh-port); turn on SSH access '
                               'under Developer tools')
    key = Path(getattr(session, 'ssh_key', None) or session.app_state / 'DeveloperAccess/id_ed25519')
    if not key.is_file():
        raise GuestUnavailable(f'No developer key at {key} (pass --ssh-key for a developer run)')
    command = ['/usr/bin/ssh', '-p', str(session.ssh_port), '-i', str(key), '-o', 'IdentitiesOnly=yes',
               '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-o', 'StrictHostKeyChecking=no',
               '-o', 'UserKnownHostsFile=/dev/null', '-o', 'LogLevel=ERROR', 'limen@127.0.0.1', *remote]
    binary = isinstance(script, bytes)
    try:
        completed = subprocess.run(command, input=script, capture_output=True, text=not binary, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise GuestUnavailable(f'ssh failed: {error}') from None
    if completed.returncode:
        stderr = completed.stderr.decode(errors='replace') if binary else completed.stderr
        raise GuestUnavailable(f'ssh failed ({completed.returncode}): {stderr.strip()[-400:]}')
    return completed.stdout


def cmd_guest(args):
    session = Session(args)
    latest = session.display[-1] if session.display else {}
    app_id = (latest.get('app_name') or '').removeprefix('steam_app_') or None
    try:
        stdout = guest_run(session, ['sh', '-s'], GUEST_SCRIPT)
    except GuestUnavailable as error:
        raise SystemExit(str(error)) from None
    parsed = parse_guest_output(stdout)
    game = select_game_process(parsed, app_id) or select_game_process(parsed)
    env = parsed['envs'].get(game, {})
    top = sorted(parsed['cpu'].items(), key=lambda kv: -kv[1])[:15]
    wineserver = [dict(pid=p, cpu=parsed['cpu'].get(p, 0)) for p, n in parsed['names'].items() if n == 'wineserver']
    findings = debug_findings(env)
    result = dict(kind='guest', label=args.label, time=time.strftime('%Y-%m-%dT%H:%M:%S%z'),
                  guest_app=latest.get('app_name'), cpus=parsed['cpus'], loadavg=parsed['loadavg'],
                  memory_mib=parsed['memory_mib'], window_s=parsed['elapsed_s'],
                  top=[dict(pid=p, name=parsed['names'].get(p), cpu=c,
                            command=parsed['commands'].get(p, '')[:120]) for p, c in top],
                  wineserver=wineserver,
                  game=dict(pid=game, name=exe_name(parsed['commands'].get(game, '')) if game else None,
                            cpu=parsed['cpu'].get(game)) if game else None,
                  game_env=env, debug_active=findings, launch_options=parsed['launch_options'],
                  complete=parsed['complete'])
    for app, options in parsed['launch_options'].items():
        hits = launch_option_findings(options)
        if hits:
            where = 'the running game' if app == app_id else f'app {app}'
            findings.append(f'Steam LaunchOptions for {where} set {", ".join(hits)}')
    print_guest(result)
    if args.json:
        write_json(Path(args.json), result)
    return 0


def print_guest(r):
    print(f"guest: {r['cpus']} CPUs, load {r['loadavg']}, memory {r['memory_mib']} MiB, window {r['window_s']} s")
    print('  top CPU (100% = one guest core):')
    for row in r['top']:
        print(f"    {row['cpu']:>6}%  {row['pid']:>6}  {row['name']:<16} {row['command'][:80]}")
    print(f"  wineserver: {r['wineserver']}")
    print(f"  game: {r['game']}")
    for key, value in sorted(r['game_env'].items()):
        if not key.startswith('LIMEN_'):
            print(f'    {key}={value}')
    if r['launch_options']:
        print('  Steam LaunchOptions (non-empty):')
        for app, value in r['launch_options'].items():
            print(f'    {app}: {value}')
    if r['debug_active']:
        print('  !!! DEBUG LOGGING/OVERLAY ACTIVE - timings are not product behaviour:')
        for item in r['debug_active']:
            print(f'  !!!   {item}')
    if not r['complete']:
        print('  ! guest output was incomplete')


# ---------------------------------------------------------------- host memory

PRESSURE_NAMES = {1: 'normal', 2: 'warn', 4: 'critical'}
MIB = 1024 ** 2
SWAP_GROWTH_MIB = 256        # swap growth in one window worth flagging
SWAPIN_PAGES_PER_S = 100     # sustained swap reads: expect stutter
LOW_DISK_GIB = 10.0          # macOS swap files live on the data volume
RUSAGE_INFO_V4 = 4


def sysctl_int(name):
    text = run(['/usr/sbin/sysctl', '-n', name]).strip()
    return int(text) if text.lstrip('-').isdigit() else None


def parse_vm_stat(text: str):
    """(page size, {counter: value}) from `vm_stat` output."""
    page = re.search(r'page size of (\d+) bytes', text)
    values = {}
    for line in text.splitlines()[1:]:
        key, _, value = line.rpartition(':')
        value = value.strip().rstrip('.')
        if key and value.isdigit():
            values[key.strip().strip('"')] = int(value)
    return (int(page.group(1)) if page else 16384), values


def parse_swapusage(text: str) -> dict:
    """vm.swapusage 'total = 2048.00M  used = 1234.44M  free = 813.56M' -> MiB."""
    scale = {'K': 1 / 1024, 'M': 1, 'G': 1024, 'T': 1024 ** 2}
    result = {}
    for key, number, unit in re.findall(r'(total|used|free)\s*=\s*([\d.]+)([KMGT])', text):
        result[key + '_mib'] = round(float(number) * scale[unit], 1)
    return result


def gpu_accelerator():
    """IOAccelerator properties of the first GPU (plist), or {}."""
    import plistlib
    raw = subprocess.run(['/usr/sbin/ioreg', '-r', '-d', '1', '-c', 'IOAccelerator', '-a'],
                         capture_output=True).stdout if Path('/usr/sbin/ioreg').exists() else b''
    try:
        entries = plistlib.loads(raw) if raw else []
    except Exception:  # plistlib raises several types on malformed input
        return {}
    return entries[0] if entries else {}


def gpu_identity(accelerator=None) -> dict:
    """GPU family and driver of this Mac, so frames and memory from M2/M5 compare."""
    entry = gpu_accelerator() if accelerator is None else accelerator
    return dict(model=entry.get('model'), family=entry.get('IOClass'), cores=entry.get('gpu-core-count'),
                metal_plugin=entry.get('MetalPluginName'), driver_version=entry.get('IOSourceVersion'))


def gpu_memory(accelerator) -> dict:
    stats = accelerator.get('PerformanceStatistics', {}) if accelerator else {}

    def mib(key):
        return round(stats[key] / MIB, 1) if isinstance(stats.get(key), int) else None
    return dict(in_use_mib=mib('In use system memory'), allocated_mib=mib('Alloc system memory'),
                driver_mib=mib('In use system memory (driver)'))


def host_memory_snapshot() -> dict:
    page, counters = parse_vm_stat(run(['/usr/bin/vm_stat']))
    return dict(t=time.monotonic(), page_size=page, vm=counters,
                pressure_level=sysctl_int('kern.memorystatus_vm_pressure_level'),
                free_percent=sysctl_int('kern.memorystatus_level'),
                swap=parse_swapusage(run(['/usr/sbin/sysctl', '-n', 'vm.swapusage'])),
                disk_free_gib=round(free_gib(), 2), gpu=gpu_memory(gpu_accelerator()))


VM_RATES = (('Swapins', 'swapins'), ('Swapouts', 'swapouts'), ('Decompressions', 'decompressions'),
            ('Compressions', 'compressions'), ('Pageins', 'pageins'), ('Pageouts', 'pageouts'))


def vm_pages_mib(snapshot, key):
    value = snapshot['vm'].get(key)
    return round(value * snapshot['page_size'] / MIB, 1) if value is not None else None


def summarize_host_memory(snapshots: list, memsize=None) -> dict:
    """Window summary: swap growth and rates, compressor, free memory, pressure, disk."""
    first, last = snapshots[0], snapshots[-1]
    elapsed = max(last['t'] - first['t'], 1e-6)
    rates = {}
    for key, name in VM_RATES:
        a, b = first['vm'].get(key), last['vm'].get(key)
        rates[name + '_per_s'] = round((b - a) / elapsed, 1) if a is not None and b is not None else None

    def series(get):
        values = [v for v in (get(s) for s in snapshots) if v is not None]
        return values

    def span(get):
        values = series(get)
        if not values:
            return dict(start=None, end=None, min=None, max=None)
        return dict(start=values[0], end=values[-1], min=min(values), max=max(values))
    swap = span(lambda s: s['swap'].get('used_mib'))
    swap['delta'] = round(swap['end'] - swap['start'], 1) if swap['start'] is not None else None
    swap['total_mib'] = last['swap'].get('total_mib')
    levels = series(lambda s: s['pressure_level'])
    worst = max(levels) if levels else None
    free = span(lambda s: vm_pages_mib(s, 'Pages free'))
    disk = span(lambda s: s['disk_free_gib'])
    disk['delta'] = round(disk['end'] - disk['start'], 2) if disk['start'] is not None else None
    return dict(seconds=round(elapsed, 1), samples=len(snapshots),
                memsize_gib=round(memsize / 1024 ** 3, 1) if memsize else None,
                pressure=dict(start=PRESSURE_NAMES.get(first['pressure_level'], first['pressure_level']),
                              end=PRESSURE_NAMES.get(last['pressure_level'], last['pressure_level']),
                              worst=PRESSURE_NAMES.get(worst, worst)),
                free_percent=span(lambda s: s['free_percent']),
                swap_used_mib=swap, rates=rates,
                compressor_mib=span(lambda s: vm_pages_mib(s, 'Pages occupied by compressor')),
                stored_in_compressor_mib=vm_pages_mib(last, 'Pages stored in compressor'),
                free_mib=free,
                end_mib={name: vm_pages_mib(last, key) for name, key in (
                    ('active', 'Pages active'), ('inactive', 'Pages inactive'),
                    ('speculative', 'Pages speculative'), ('wired', 'Pages wired down'),
                    ('purgeable', 'Pages purgeable'), ('file_backed', 'File-backed pages'),
                    ('anonymous', 'Anonymous pages'))},
                disk_free_gib=disk, gpu_memory=last.get('gpu') or {})


def host_memory_problems(host: dict) -> list:
    issues = []
    swap, rates, disk = host['swap_used_mib'], host['rates'], host['disk_free_gib']
    if swap.get('delta') is not None and swap['delta'] >= SWAP_GROWTH_MIB:
        issues.append(f"macOS swap grew by {swap['delta']:.0f} MiB in {host['seconds']:.0f} s "
                      f"(now {swap['end']:.0f} MiB): memory is overcommitted; lower Linux memory or "
                      'Graphics memory, or close other apps')
    if (rates.get('swapins_per_s') or 0) >= SWAPIN_PAGES_PER_S:
        issues.append(f"macOS reads {rates['swapins_per_s']:.0f} pages/s back from swap: expect stutter")
    if host['pressure']['worst'] in ('warn', 'critical'):
        issues.append(f"macOS memory pressure reached {host['pressure']['worst']}")
    if disk.get('min') is not None and disk['min'] < LOW_DISK_GIB:
        issues.append(f"only {disk['min']:.1f} GiB free disk: macOS swap files grow on this disk "
                      '(an 8 GB Mac fell from 7.5 to 1.3 GB free while a game ran)')
    if disk.get('delta') is not None and disk['delta'] <= -0.5:
        issues.append(f"free disk fell by {-disk['delta']:.1f} GiB during the window")
    return issues


# ---------------------------------------------------------------- Limen processes

def rusage(pid):
    """Resident size, physical footprint and its lifetime peak (bytes) from proc_pid_rusage."""
    try:
        libproc = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True)
    except OSError:
        return None
    buffer = ctypes.create_string_buffer(1024)
    if libproc.proc_pid_rusage(int(pid), RUSAGE_INFO_V4, buffer) != 0:
        return None
    return parse_rusage_v4(buffer.raw)


def parse_rusage_v4(raw: bytes) -> dict:
    """rusage_info_v4: uuid[16] then u64s; resident is index 6, footprint 7, lifetime max 28."""
    values = struct.unpack_from('<16x29Q', raw)
    return dict(resident=values[6], footprint=values[7], lifetime_max_footprint=values[28])


def limen_processes(session) -> list:
    """[{pid, role, label}] for the app, VMM, XPC service, renderer server/workers and MSC compilers."""
    table, rows, seen = session.table, [], set()

    def add(pid, role, label):
        if pid in table and pid not in seen:
            seen.add(pid)
            rows.append(dict(pid=pid, role=role, label=label))
    if bundle_of(table.get(session.app, {}).get('comm')):
        add(session.app, 'app', 'Limen app')
    add(session.vmm, 'vmm', 'VMM (Linux memory)')
    for pid in descendants(table, session.vmm):
        name = table[pid]['name']
        if name == 'virgl_render_server':
            argv, _ = session._args(pid)
            context = option(argv, '--worker-context-name')
            if context:
                add(pid, 'renderer', f'renderer {context}')
            else:
                add(pid, 'renderer-server', 'render server')
        elif name == 'limen-msc-compile-worker':
            add(pid, 'compiler', 'shader converter worker')
        else:
            add(pid, 'other', name)
    if session.bundle:
        for pid, row in table.items():
            if row['comm'].startswith(session.bundle + '/') and pid not in seen:
                add(pid, 'xpc' if '.xpc/' in row['comm'] else 'other', row['name'])
    return rows


def sample_footprints(rows: list) -> dict:
    """pid -> rusage dict, for live processes only."""
    result = {}
    for row in rows:
        usage = rusage(row['pid'])
        if usage:
            result[row['pid']] = usage
    return result


def summarize_footprints(rows: list, samples: list) -> dict:
    """Per-process end and peak footprint over the window, and totals by role."""
    processes_out, totals = [], {}
    for row in rows:
        values = [s[row['pid']] for s in samples if row['pid'] in s]
        if not values:
            continue
        end = values[-1]
        item = dict(row, footprint_mib=round(end['footprint'] / MIB, 1), resident_mib=round(end['resident'] / MIB, 1),
                    window_max_footprint_mib=round(max(v['footprint'] for v in values) / MIB, 1),
                    lifetime_max_footprint_mib=round(end['lifetime_max_footprint'] / MIB, 1),
                    footprint_delta_mib=round((end['footprint'] - values[0]['footprint']) / MIB, 1))
        processes_out.append(item)
        total = totals.setdefault(row['role'], dict(footprint_mib=0.0, resident_mib=0.0, count=0))
        total['footprint_mib'] = round(total['footprint_mib'] + item['footprint_mib'], 1)
        total['resident_mib'] = round(total['resident_mib'] + item['resident_mib'], 1)
        total['count'] += 1
    all_footprint = round(sum(p['footprint_mib'] for p in processes_out), 1)
    return dict(processes=sorted(processes_out, key=lambda p: -p['footprint_mib']), by_role=totals,
                total_footprint_mib=all_footprint)


FPR_RE = re.compile(r'LIMEN_FREE_PAGE_REPORTING:reports=(\d+):reported_bytes=(\d+):'
                    r'returned_bytes=(\d+):refused_bytes=(\d+)')


def free_page_reporting(lines: list, new_lines=()) -> dict | None:
    """Latest free-page-reporting totals from the VMM's log lines, and growth during the window.

    The VMM logs a line each time another GiB has been returned, so the
    latest line can be older than the window.
    """
    def parse(source):
        found, refused = [], []
        for line in source:
            match = FPR_RE.search(line)
            if match:
                found.append(dict(zip(('reports', 'reported_bytes', 'returned_bytes', 'refused_bytes'),
                                      map(int, match.groups()))))
            elif 'LIMEN_FREE_PAGE_REPORTING:refused:' in line:
                refused.append(line.split('LIMEN_FREE_PAGE_REPORTING:refused:', 1)[1].strip()[:200])
        return found, refused
    before, refused = parse(lines)
    during, refused_new = parse(new_lines)
    latest = (during or before or [None])[-1]
    if latest is None and not refused and not refused_new:
        return None
    result = dict(latest=latest, refused_messages=refused + refused_new,
                  returned_gib=round(latest['returned_bytes'] / 1024 ** 3, 2) if latest else None)
    if during:
        base = before[-1]['returned_bytes'] if before else 0
        result['returned_during_window_gib'] = round((during[-1]['returned_bytes'] - base) / 1024 ** 3, 2)
    return result


def configured_memory(vmm_argv: list) -> dict:
    """Guest RAM, CPUs and graphics memory from the VMM command line."""
    joined = ' '.join(vmm_argv)
    kernel = option(vmm_argv, '--command-line') or ''
    graphics = re.search(r'\blimen\.graphics_memory_mib=(\d+)', kernel) \
        or re.search(r'\blimen\.graphics_memory_mib=(\d+)', joined)  # ps fallback splits the kernel line
    memory = option(vmm_argv, '--memory-mib')
    cpus = option(vmm_argv, '--cpus')
    return dict(guest_memory_mib=int(memory) if memory and memory.isdigit() else None,
                graphics_memory_mib=int(graphics.group(1)) if graphics else None,
                cpus=int(cpus) if cpus and cpus.isdigit() else None)


# ---------------------------------------------------------------- guest memory

GUEST_MEMORY_SCRIPT = r'''
echo "@@meminfo"; cat /proc/meminfo
echo "@@vmstat"; grep -E '^(pswpin|pswpout|pgmajfault|oom_kill|workingset_refault_anon|workingset_refault_file) ' /proc/vmstat
echo "@@zram"
for z in /sys/block/zram*; do [ -r "$z/mm_stat" ] && echo "${z##*/} $(cat "$z/disksize" 2>/dev/null || echo 0) $(cat "$z/mm_stat")"; done
echo "@@swaps"; cat /proc/swaps 2>/dev/null
echo "@@psi"; cat /proc/pressure/memory 2>/dev/null
echo "@@cmdline"; cat /proc/cmdline
echo "@@rollup"; grep -H -E '^(Rss|Pss|Pss_Anon|Pss_File|Pss_Shmem|SwapPss):' /proc/[0-9]*/smaps_rollup 2>/dev/null
echo "@@cmd"
for d in /proc/[0-9]*; do
  c=$(tr '\000' ' ' < "$d/cmdline" 2>/dev/null | cut -c1-200); [ -n "$c" ] || continue
  printf '%s\t%s\t%s\n' "${d#/proc/}" "$(cat "$d/comm" 2>/dev/null)" "$c"
done
echo "@@end"
'''

DESKTOP_PROCESSES = {'labwc', 'xwayland', 'waybar', 'sfwbar', 'swaybg', 'xdg-desktop-portal', 'xdg-desktop-portal-wlr',
                     'xdg-desktop-portal-gtk', 'dbus-daemon', 'dbus-broker', 'foot', 'mako', 'xterm',
                     'at-spi-bus-launcher', 'at-spi2-registryd', 'gvfsd', 'dconf-service', 'wl-paste', 'xsettingsd',
                     'pcmanfm-qt', 'pcmanfm', 'lxqt-panel', 'lxqt-policykit-agent', 'swaync', 'xdg-document-portal',
                     'xdg-permission-store', 'tumblerd', 'gvfsd-fuse'}
AUDIO_PROCESSES = ('pipewire', 'wireplumber', 'pulse')
WINE_PROCESSES = {'wineserver', 'wine', 'wine64', 'wine-preloader', 'wine64-preloader', 'fexserver',
                  'fexinterpreter', 'fexloader', 'proton', 'pressure-vessel', 'pv-bwrap', 'reaper'}


def guest_component(comm: str, command: str) -> str:
    """Which part of the guest a process belongs to (for the memory breakdown)."""
    comm_l, command_l = comm.lower(), command.lower()
    args = command_l.split()
    names = {comm_l} | {os.path.basename(a.replace('\\', '/')) for a in args[:2]}
    if any('steamwebhelper' in n for n in names) or 'steamwebhelper' in command_l:
        return 'Steam web UI'
    if names & {'steam', 'steam.sh', 'steam-runtime-launcher-service', 'steam-runtime-supervisor',
                'srt-logger', 'steamerrorreporter'} or '/ubuntu12_32/steam' in command_l:
        return 'Steam client'
    exe = next((n for n in names if n.endswith('.exe')), None) or exe_name(command)
    if exe:
        return 'Wine/Proton' if exe.lower() in WINE_SYSTEM else 'game'
    if names & WINE_PROCESSES or 'wine' in comm_l:
        return 'Wine/Proton'
    if names & DESKTOP_PROCESSES:
        return 'desktop'
    if any(a in n for n in names for a in AUDIO_PROCESSES):
        return 'audio'
    if any(n.startswith('limen') and '@' not in n for n in names) or '/opt/limen/' in command_l \
            or 'limen-' in command_l:
        return 'Limen services'
    return 'other'


def parse_guest_memory(text: str) -> dict:
    sections, current = {}, None
    for line in text.splitlines():
        if line.startswith('@@'):
            current = line[2:].strip()
            sections[current] = []
        elif current:
            sections[current].append(line)
    meminfo = {}
    for line in sections.get('meminfo', []):
        match = re.match(r'(\w+(?:\(\w+\))?):\s+(\d+)', line)
        if match:
            meminfo[match.group(1)] = int(match.group(2)) // 1024  # MiB
    vmstat = {}
    for line in sections.get('vmstat', []):
        key, _, value = line.partition(' ')
        if value.strip().isdigit():
            vmstat[key] = int(value)
    zram = []
    for line in sections.get('zram', []):
        fields = line.split()
        if len(fields) >= 5 and all(f.isdigit() for f in fields[1:5]):
            zram.append(dict(device=fields[0], disksize_mib=int(fields[1]) // MIB,
                             stored_mib=int(fields[2]) // MIB, compressed_mib=int(fields[3]) // MIB,
                             ram_used_mib=int(fields[4]) // MIB))
    psi = {}
    for line in sections.get('psi', []):
        kind, _, rest = line.partition(' ')
        psi[kind] = {k: float(v) for k, v in re.findall(r'(avg10|avg60|total)=([\d.]+)', rest)}
    cmdline = ' '.join(sections.get('cmdline', []))
    rollup = {}
    for line in sections.get('rollup', []):
        match = re.match(r'/proc/(\d+)/smaps_rollup:(\w+):\s+(\d+)', line)
        if match:
            rollup.setdefault(int(match.group(1)), {})[match.group(2)] = int(match.group(3))
    commands = {}
    for line in sections.get('cmd', []):
        fields = line.split('\t', 2)
        if len(fields) == 3 and fields[0].isdigit():
            commands[int(fields[0])] = (fields[1], fields[2].strip())
    return dict(meminfo=meminfo, vmstat=vmstat, zram=zram, psi=psi, cmdline=cmdline, rollup=rollup,
                commands=commands, complete='end' in sections)


def guest_memory_breakdown(parsed: dict) -> dict:
    """Guest RAM by component (PSS, so shared pages are split between processes) plus meminfo rows."""
    components = {}
    top = []
    for pid, values in parsed['rollup'].items():
        comm, command = parsed['commands'].get(pid, ('?', ''))
        name = guest_component(comm, command)
        item = components.setdefault(name, dict(pss_mib=0.0, swap_pss_mib=0.0, processes=0))
        item['pss_mib'] += values.get('Pss', 0) / 1024
        item['swap_pss_mib'] += values.get('SwapPss', 0) / 1024
        item['processes'] += 1
        top.append(dict(pid=pid, comm=comm, component=name, pss_mib=round(values.get('Pss', 0) / 1024, 1),
                        swap_pss_mib=round(values.get('SwapPss', 0) / 1024, 1), command=command[:120]))
    for item in components.values():
        item['pss_mib'] = round(item['pss_mib'], 1)
        item['swap_pss_mib'] = round(item['swap_pss_mib'], 1)
    m = parsed['meminfo']
    zram_used = sum(z['ram_used_mib'] for z in parsed['zram'])
    rows = dict(total=m.get('MemTotal'), available=m.get('MemAvailable'), free=m.get('MemFree'),
                page_cache=(m.get('Cached', 0) - m.get('Shmem', 0) + m.get('Buffers', 0)) if 'Cached' in m else None,
                shmem=m.get('Shmem'), anon=m.get('AnonPages'),
                kernel=sum(m.get(k, 0) for k in ('Slab', 'KernelStack', 'PageTables')) if m else None,
                zram_ram=zram_used, swap_total=m.get('SwapTotal'),
                swap_used=(m['SwapTotal'] - m['SwapFree']) if 'SwapTotal' in m and 'SwapFree' in m else None)
    graphics = re.search(r'\blimen\.graphics_memory_mib=(\d+)', parsed['cmdline'])
    return dict(components=dict(sorted(components.items(), key=lambda kv: -kv[1]['pss_mib'])),
                top=sorted(top, key=lambda t: -(t['pss_mib'] + t['swap_pss_mib']))[:12],
                meminfo_mib=rows, zram=parsed['zram'], psi=parsed['psi'],
                vmstat={k: v for k, v in parsed['vmstat'].items()},
                graphics_memory_mib=int(graphics.group(1)) if graphics else None,
                readable_processes=len(parsed['rollup']), complete=parsed['complete'])


def guest_memory_problems(guest: dict) -> list:
    issues, rows = [], guest['meminfo_mib']
    if rows.get('total') and rows.get('available') is not None and rows['available'] < 0.1 * rows['total']:
        issues.append(f"Linux has only {rows['available']} MiB of {rows['total']} MiB available")
    stored = sum(z['stored_mib'] for z in guest['zram'])
    if stored >= 512:
        issues.append(f'Linux has compressed {stored} MiB into zram (holding {guest["meminfo_mib"]["zram_ram"]} MiB of RAM)')
    some = guest['psi'].get('some', {}).get('avg10')
    if some is not None and some >= 10:
        issues.append(f'Linux memory pressure: tasks stalled on memory {some:.0f}% of the last 10 s')
    if guest['vmstat'].get('oom_kill'):
        issues.append(f"the Linux OOM killer has run {guest['vmstat']['oom_kill']} times this boot")
    return issues


# ---------------------------------------------------------------- memory

def optional_session(args):
    """(Session, None) or (None, reason) when no Limen VM is running."""
    try:
        return Session(args), None
    except SystemExit as error:
        return None, str(error)


def cmd_memory(args):
    session, missing = optional_session(args)
    rows = limen_processes(session) if session else []
    cursor = LogCursor(session.session) if session else None
    snapshots, footprints = [], []
    deadline = time.monotonic() + max(args.seconds, 0)
    while True:
        snapshots.append(host_memory_snapshot())
        footprints.append(sample_footprints(rows))
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        time.sleep(min(args.interval, remaining))
    memsize = sysctl_int('hw.memsize')
    host = summarize_host_memory(snapshots, memsize)
    problems = list(session.warnings) if session else [f'{missing} Host figures only.']
    problems += host_memory_problems(host)
    result = dict(kind='memory', label=args.label, time=time.strftime('%Y-%m-%dT%H:%M:%S%z'),
                  host=host, gpu=gpu_identity(),
                  samples=[dict(t=round(s['t'] - snapshots[0]['t'], 1), swap_used_mib=s['swap'].get('used_mib'),
                                free_mib=vm_pages_mib(s, 'Pages free'),
                                compressor_mib=vm_pages_mib(s, 'Pages occupied by compressor'),
                                pressure=s['pressure_level'], disk_free_gib=s['disk_free_gib'],
                                limen_footprint_mib=round(sum(f['footprint'] for f in fp.values()) / MIB, 1))
                           for s, fp in zip(snapshots, footprints)])
    if session:
        new_lines = cursor.read_new()
        result.update(session=str(session.session), identity=session.identity(),
                      configured=configured_memory(session.vmm_argv),
                      limen=summarize_footprints(rows, footprints),
                      free_page_reporting=free_page_reporting(session.lines, new_lines))
        if result['free_page_reporting'] and result['free_page_reporting']['refused_messages']:
            problems.append('free-page reporting refused ranges: '
                            + result['free_page_reporting']['refused_messages'][0])
        result['guest'] = None
        if not args.no_guest:
            try:
                guest = guest_memory_breakdown(parse_guest_memory(guest_run(session, ['sh', '-s'], GUEST_MEMORY_SCRIPT)))
                result['guest'] = guest
                problems += guest_memory_problems(guest)
                if result['configured']['graphics_memory_mib'] is None:
                    result['configured']['graphics_memory_mib'] = guest['graphics_memory_mib']
            except GuestUnavailable as error:
                result['guest_error'] = str(error)
    result['problems'] = list(dict.fromkeys(problems))
    print_memory(result)
    if args.json:
        write_json(Path(args.json), result)
        print(f'wrote {args.json}')
    return 0


def print_memory(r):
    h = r['host']
    swap, rates = h['swap_used_mib'], h['rates']
    print(f"Mac memory over {h['seconds']} s ({h['samples']} samples), {h['memsize_gib']} GiB; GPU {r['gpu'].get('model')}")
    print(f"  pressure     {h['pressure']['end']} (worst {h['pressure']['worst']}), free {h['free_percent']['end']}%")
    print(f"  swap used    {swap['start']} -> {swap['end']} MiB (delta {swap['delta']}, max {swap['max']}) "
          f"of {swap.get('total_mib')} MiB")
    print(f"  per second   swapins {rates['swapins_per_s']}, swapouts {rates['swapouts_per_s']}, "
          f"decompressions {rates['decompressions_per_s']}, compressions {rates['compressions_per_s']} (pages)")
    print(f"  compressor   {h['compressor_mib']['end']} MiB holding {h['stored_in_compressor_mib']} MiB; "
          f"free {h['free_mib']['end']} MiB (min {h['free_mib']['min']})")
    print(f"  free disk    {h['disk_free_gib']['start']} -> {h['disk_free_gib']['end']} GiB")
    gm = h.get('gpu_memory') or {}
    print(f"  GPU memory   in use {gm.get('in_use_mib')} MiB, allocated {gm.get('allocated_mib')} MiB")
    if r.get('configured'):
        c = r['configured']
        print(f"  configured   Linux {c['guest_memory_mib']} MiB, graphics {c['graphics_memory_mib']} MiB, {c['cpus']} CPUs")
    if r.get('limen'):
        print(f"  Limen processes (physical footprint; total {r['limen']['total_footprint_mib']} MiB):")
        for p in r['limen']['processes'][:12]:
            print(f"    {p['footprint_mib']:>8} MiB  resident {p['resident_mib']:>8}  peak {p['window_max_footprint_mib']:>8}"
                  f"  {p['pid']:>6}  {p['label']}")
    fpr = r.get('free_page_reporting')
    if fpr:
        print(f"  free-page reporting: {fpr['returned_gib']} GiB returned to macOS this boot"
              + (f", {fpr['returned_during_window_gib']} GiB during the window" if 'returned_during_window_gib' in fpr else ''))
    g = r.get('guest')
    if g:
        m = g['meminfo_mib']
        print(f"  Linux: total {m['total']} MiB, available {m['available']}, free {m['free']}, page cache "
              f"{m['page_cache']}, kernel {m['kernel']}, zram RAM {m['zram_ram']}, swap used {m['swap_used']}")
        for name, item in g['components'].items():
            print(f"    {item['pss_mib']:>8} MiB  (+{item['swap_pss_mib']} swapped)  {item['processes']:>3} processes  {name}")
    elif r.get('guest_error'):
        print(f"  Linux breakdown unavailable: {r['guest_error']}")
    for problem in r['problems']:
        print(f'  ! {problem}')


# ---------------------------------------------------------------- frame

FRAME_SCRIPT = r'''
import ctypes, json, os, subprocess, sys, time, zlib

def display_env():
    env = dict(os.environ)
    for pid in os.listdir('/proc'):
        try:
            if not pid.isdigit() or open('/proc/%s/comm' % pid).read().strip() != 'labwc':
                continue
            raw = open('/proc/%s/environ' % pid, 'rb').read()
        except OSError:
            continue
        for item in raw.split(b'\0'):
            key, _, value = item.decode(errors='replace').partition('=')
            if key in ('DISPLAY', 'XAUTHORITY', 'WAYLAND_DISPLAY', 'XDG_RUNTIME_DIR'):
                env[key] = value
        break
    env.setdefault('DISPLAY', ':0')
    return env

ENV = display_env()
out = sys.stdout.buffer
if sys.argv[1] == 'list':
    done = subprocess.run(['xwininfo', '-root', '-tree'], env=ENV, capture_output=True)
    out.write(done.stdout)
    sys.exit(done.returncode)

class Attributes(ctypes.Structure):
    _fields_ = [('x', ctypes.c_int), ('y', ctypes.c_int), ('width', ctypes.c_int), ('height', ctypes.c_int),
                ('border_width', ctypes.c_int), ('depth', ctypes.c_int), ('visual', ctypes.c_void_p),
                ('root', ctypes.c_ulong), ('klass', ctypes.c_int), ('bit_gravity', ctypes.c_int),
                ('win_gravity', ctypes.c_int), ('backing_store', ctypes.c_int), ('backing_planes', ctypes.c_ulong),
                ('backing_pixel', ctypes.c_ulong), ('save_under', ctypes.c_int), ('colormap', ctypes.c_ulong),
                ('map_installed', ctypes.c_int), ('map_state', ctypes.c_int), ('all_event_masks', ctypes.c_long),
                ('your_event_mask', ctypes.c_long), ('do_not_propagate_mask', ctypes.c_long),
                ('override_redirect', ctypes.c_int), ('screen', ctypes.c_void_p)]

class Funcs(ctypes.Structure):
    _fields_ = [(n, ctypes.c_void_p) for n in ('create_image', 'destroy_image', 'get_pixel', 'put_pixel',
                                               'sub_image', 'add_pixel')]

class Image(ctypes.Structure):
    _fields_ = [('width', ctypes.c_int), ('height', ctypes.c_int), ('xoffset', ctypes.c_int), ('format', ctypes.c_int),
                ('data', ctypes.c_void_p), ('byte_order', ctypes.c_int), ('bitmap_unit', ctypes.c_int),
                ('bitmap_bit_order', ctypes.c_int), ('bitmap_pad', ctypes.c_int), ('depth', ctypes.c_int),
                ('bytes_per_line', ctypes.c_int), ('bits_per_pixel', ctypes.c_int), ('red_mask', ctypes.c_ulong),
                ('green_mask', ctypes.c_ulong), ('blue_mask', ctypes.c_ulong), ('obdata', ctypes.c_void_p),
                ('f', Funcs)]

x = ctypes.CDLL('libX11.so.6')
x.XOpenDisplay.restype = ctypes.c_void_p
x.XOpenDisplay.argtypes = [ctypes.c_char_p]
x.XGetWindowAttributes.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(Attributes)]
x.XGetImage.restype = ctypes.c_void_p
x.XGetImage.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int, ctypes.c_uint,
                        ctypes.c_uint, ctypes.c_ulong, ctypes.c_int]
HANDLER = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)
errors = []
def on_error(display, event):
    errors.append(1)
    return 0
handler = HANDLER(on_error)
x.XSetErrorHandler(handler)
display = x.XOpenDisplay(ENV['DISPLAY'].encode())
if not display:
    out.write(json.dumps(dict(error='cannot open X display ' + ENV['DISPLAY'])).encode() + b'\n')
    sys.exit(0)
count, interval, windows = int(sys.argv[2]), float(sys.argv[3]), [int(w, 0) for w in sys.argv[4:]]
for index in range(count):
    if index:
        time.sleep(interval)
    header = dict(error='no viewable candidate window', tried=[hex(w) for w in windows])
    payload = b''
    for window in windows:
        attributes = Attributes()
        if not x.XGetWindowAttributes(display, window, ctypes.byref(attributes)) or attributes.map_state != 2:
            continue
        pointer = x.XGetImage(display, window, 0, 0, attributes.width, attributes.height, 0xffffffff, 2)
        if not pointer:
            continue
        image = ctypes.cast(pointer, ctypes.POINTER(Image)).contents
        data = ctypes.string_at(image.data, image.bytes_per_line * image.height)
        header = dict(window=hex(window), width=image.width, height=image.height,
                      bytes_per_line=image.bytes_per_line, bits_per_pixel=image.bits_per_pixel,
                      depth=image.depth, red_mask=image.red_mask, green_mask=image.green_mask,
                      blue_mask=image.blue_mask, time=time.time())
        ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p)(image.f.destroy_image)(pointer)
        payload = zlib.compress(data, 1)
        break
    header['length'] = len(payload)
    out.write(json.dumps(header).encode() + b'\n' + payload)
    out.flush()
'''

WINDOW_RE = re.compile(r'^\s*(0x[0-9a-fA-F]+) (?:"(.*)"|\(has no name\)): \((?:"([^"]*)" "([^"]*)")?\)'
                       r'\s+(\d+)x(\d+)\+(-?\d+)\+(-?\d+)')


def parse_window_tree(text: str) -> list:
    """Windows from `xwininfo -root -tree`: id, name, instance, class, size."""
    found = []
    for line in text.splitlines():
        match = WINDOW_RE.match(line)
        if match:
            wid, name, instance, klass, width, height = match.groups()[:6]
            found.append(dict(id=wid, name=name, instance=instance, klass=klass,
                              width=int(width), height=int(height)))
    return found


def game_window_candidates(windows: list, target=None) -> list:
    """Window ids to try, largest first: those whose class names the guest app (steam_app_<id>)."""
    def matches(window, name):
        name = name.lower()
        return name in ((window['instance'] or '').lower(), (window['klass'] or '').lower())
    big = [w for w in windows if w['width'] * w['height'] > 64]
    chosen = [w for w in big if target and matches(w, target)]
    if not chosen and not target:
        chosen = [w for w in big if any((w[k] or '').lower().startswith('steam_app_') for k in ('instance', 'klass'))]
    return sorted(chosen, key=lambda w: -w['width'] * w['height'])


def split_grabs(data: bytes) -> list:
    """[(header, raw pixels)] from the guest helper's stream of JSON line + zlib payload records."""
    grabs, position = [], 0
    while position < len(data):
        end = data.index(b'\n', position)
        header = json.loads(data[position:end])
        length = header.get('length', 0)
        payload = data[end + 1:end + 1 + length]
        position = end + 1 + length
        grabs.append((header, zlib.decompress(payload) if length else b''))
    return grabs


def channel_offset(mask: int) -> int:
    return (mask.bit_length() - 8) // 8 if mask else 0


def unpack_pixels(header: dict, data: bytes):
    """(width, height, r, g, b) planes from a 32-bit ZPixmap XImage (row padding removed)."""
    width, height, stride = header['width'], header['height'], header['bytes_per_line']
    if header.get('bits_per_pixel') != 32:
        raise ValueError(f"unsupported {header.get('bits_per_pixel')} bits per pixel")
    if stride != width * 4:
        data = b''.join(data[y * stride:y * stride + width * 4] for y in range(height))
    r = data[channel_offset(header.get('red_mask', 0xff0000))::4]
    g = data[channel_offset(header.get('green_mask', 0xff00))::4]
    b = data[channel_offset(header.get('blue_mask', 0xff))::4]
    return width, height, r, g, b


def interleave(r: bytes, g: bytes, b: bytes) -> bytearray:
    rgb = bytearray(len(r) * 3)
    rgb[0::3], rgb[1::3], rgb[2::3] = r, g, b
    return rgb


def png_chunk(kind: bytes, body: bytes) -> bytes:
    return struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body) & 0xffffffff)


def write_png(path: Path, width: int, height: int, rgb) -> None:
    """8-bit RGB PNG without filters (stdlib only)."""
    row = width * 3
    raw = b''.join(b'\0' + bytes(rgb[y * row:(y + 1) * row]) for y in range(height))
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b'\x89PNG\r\n\x1a\n' + png_chunk(b'IHDR', struct.pack('>IIBBBBB', width, height, 8, 2, 0, 0, 0))
                     + png_chunk(b'IDAT', zlib.compress(raw, 6)) + png_chunk(b'IEND', b''))


def read_png(path: Path):
    """(width, height, r, g, b) from an 8-bit, non-interlaced grey/RGB/RGBA PNG."""
    data = Path(path).read_bytes()
    if data[:8] != b'\x89PNG\r\n\x1a\n':
        raise ValueError(f'{path} is not a PNG')
    position, idat, header = 8, [], None
    while position < len(data):
        length, kind = struct.unpack_from('>I4s', data, position)
        body = data[position + 8:position + 8 + length]
        position += 12 + length
        if kind == b'IHDR':
            header = struct.unpack('>IIBBBBB', body)
        elif kind == b'IDAT':
            idat.append(body)
        elif kind == b'IEND':
            break
    width, height, depth, color, _, _, interlace = header
    channels = {0: 1, 2: 3, 4: 2, 6: 4}.get(color)
    if depth != 8 or channels is None or interlace:
        raise ValueError(f'{path}: only 8-bit non-interlaced grey/RGB/RGBA PNGs are supported')
    raw = zlib.decompress(b''.join(idat))
    stride = width * channels
    pixels = bytearray(stride * height)
    previous = bytearray(stride)
    for y in range(height):
        kind = raw[y * (stride + 1)]
        line = bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        if kind == 1:
            for i in range(channels, stride):
                line[i] = (line[i] + line[i - channels]) & 0xff
        elif kind == 2:
            for i in range(stride):
                line[i] = (line[i] + previous[i]) & 0xff
        elif kind == 3:
            for i in range(stride):
                left = line[i - channels] if i >= channels else 0
                line[i] = (line[i] + ((left + previous[i]) >> 1)) & 0xff
        elif kind == 4:
            for i in range(stride):
                a = line[i - channels] if i >= channels else 0
                b, c = previous[i], previous[i - channels] if i >= channels else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 0xff
        pixels[y * stride:(y + 1) * stride] = line
        previous = line
    if channels in (1, 2):
        grey = bytes(pixels[0::channels])
        return width, height, grey, grey, grey
    return width, height, bytes(pixels[0::channels]), bytes(pixels[1::channels]), bytes(pixels[2::channels])


def or_planes(*planes) -> bytes:
    """Byte-wise OR of equal-length planes (big-integer arithmetic, no per-pixel loop)."""
    n = len(planes[0])
    value = 0
    for plane in planes:
        value |= int.from_bytes(plane, 'little')
    return value.to_bytes(n, 'little')


def xor_planes(a: bytes, b: bytes) -> bytes:
    return (int.from_bytes(a, 'little') ^ int.from_bytes(b, 'little')).to_bytes(len(a), 'little')


ISOLATED_FLAG_SHARE = 0.0005  # 0.05% of pixels: 460 at 1280x720 (TrackMania showed ~14,000)


def frame_stats(width: int, height: int, r: bytes, g: bytes, b: bytes) -> dict:
    """Exact-black pixels, isolated (NaN-like) black pixels, uniform/black frame detection."""
    n = width * height
    mask = or_planes(r, g, b)  # 0 where the pixel is exactly (0,0,0)
    black = mask.count(0)
    isolated, examples = 0, []
    for match in re.finditer(b'\x00', mask):
        i = match.start()
        y, x = divmod(i, width)
        if x == 0 or y == 0 or x == width - 1 or y == height - 1:
            continue
        up, down = i - width, i + width
        if (mask[i - 1] and mask[i + 1] and mask[up - 1] and mask[up] and mask[up + 1]
                and mask[down - 1] and mask[down] and mask[down + 1]):
            isolated += 1
            if len(examples) < 10:
                examples.append([x, y])
    uniform = r.count(r[:1]) == n and g.count(g[:1]) == n and b.count(b[:1]) == n
    step = max(1, n // 65536)
    colours = {}
    for i in range(0, n, step):
        key = (r[i], g[i], b[i])
        colours[key] = colours.get(key, 0) + 1
    dominant, dominant_count = max(colours.items(), key=lambda kv: kv[1])
    sampled = sum(colours.values())
    luma = (sum(r) * 2126 + sum(g) * 7152 + sum(b) * 722) / 10000 / n
    findings = []
    if black == n:
        findings.append('fully black frame')
    elif uniform:
        findings.append(f'uniform frame: every pixel is {list(dominant)}')
    elif dominant_count / sampled >= 0.98:
        findings.append(f'nearly uniform frame: {dominant_count / sampled:.1%} of sampled pixels are {list(dominant)}')
    if isolated >= ISOLATED_FLAG_SHARE * n:
        findings.append(f'{isolated} isolated exact-black pixels ({isolated / n:.2%}): NaN-like shader output')
    return dict(width=width, height=height, pixels=n, black=black, black_share=round(black / n, 5),
                isolated_black=isolated, isolated_share=round(isolated / n, 6), isolated_examples=examples,
                fully_black=black == n, uniform=uniform, dominant_color=list(dominant),
                dominant_share=round(dominant_count / sampled, 4), distinct_colors_sampled=len(colours),
                mean_luma=round(luma, 2), findings=findings)


DIM = bytes(v // 3 for v in range(256))


def diff_frames(a, b, tolerance=0):
    """(stats, diff RGB or None): share of pixels differing by more than `tolerance` in any channel."""
    wa, ha, ra, ga, ba = a
    wb, hb, rb, gb, bb = b
    if (wa, ha) != (wb, hb):
        return dict(comparable=False, reason=f'resolution differs: {wa}x{ha} vs {wb}x{hb}'), None
    n = wa * ha
    mask = or_planes(xor_planes(ra, rb), xor_planes(ga, gb), xor_planes(ba, bb))
    image = bytearray(interleave(ra, ga, ba).translate(DIM))
    differing, largest = 0, 0
    box = [wa, ha, -1, -1]
    for match in re.finditer(b'[^\x00]', mask):
        i = match.start()
        delta = max(abs(ra[i] - rb[i]), abs(ga[i] - gb[i]), abs(ba[i] - bb[i]))
        largest = max(largest, delta)
        if delta <= tolerance:
            continue
        differing += 1
        y, x = divmod(i, wa)
        box = [min(box[0], x), min(box[1], y), max(box[2], x), max(box[3], y)]
        image[i * 3:i * 3 + 3] = b'\xff\x00\xff'
    return dict(comparable=True, tolerance=tolerance, differing=differing, differing_share=round(differing / n, 6),
                max_channel_delta=largest, identical=differing == 0,
                bounding_box=box if differing else None), image


def analyze_frame_file(path: Path, reference=None, tolerance=0, diff_path=None) -> dict:
    frame = read_png(path)
    result = dict(png=str(path), stats=frame_stats(*frame))
    if reference:
        add_reference(result, frame, reference, tolerance, diff_path)
    return result


def add_reference(result: dict, frame, reference, tolerance, diff_path):
    ref = read_png(reference)
    stats, image = diff_frames(frame, ref, tolerance)
    stats['reference'] = str(reference)
    stats['reference_stats'] = {k: v for k, v in frame_stats(*ref).items() if k != 'isolated_examples'}
    if image is not None and diff_path:
        write_png(Path(diff_path), frame[0], frame[1], image)
        stats['diff_png'] = str(diff_path)
    result['reference'] = stats


def cmd_frame(args):
    if args.from_png:
        results = []
        out = results_dir(args, 'frame') if args.reference else None
        for path in args.from_png:
            diff = out / f'diff-{Path(path).stem}.png' if out else None
            results.append(analyze_frame_file(Path(path), args.reference, args.tolerance, diff))
        result = dict(kind='frame', label=args.label, time=time.strftime('%Y-%m-%dT%H:%M:%S%z'),
                      source='png', frames=results)
        result['problems'] = frame_problems(results)
        print_frame(result)
        if args.json:
            write_json(Path(args.json), result)
        return 0
    session = Session(args)
    latest = session.display[-1] if session.display else {}
    target = args.window_class or latest.get('app_name') or None
    try:
        if args.window:
            candidates, windows = [dict(id=args.window, name=None, instance=None, klass=None)], []
        else:
            windows = parse_window_tree(guest_run(session, ['python3', '-', 'list'], FRAME_SCRIPT.encode()).decode(errors='replace'))
            candidates = game_window_candidates(windows, target)
        if not candidates:
            classes = sorted({w['klass'] for w in windows if w['klass'] and w['width'] * w['height'] > 64})
            wanted = f'with class {target!r}' if target else 'of a Steam game (class steam_app_<id>)'
            raise SystemExit(f'No guest window {wanted}; pass --window ID or --window-class '
                             f'(classes seen: {", ".join(classes[:20]) or "none"})')
        stream = guest_run(session, ['python3', '-', 'grab', str(args.count), f'{args.interval:g}',
                                     *[c['id'] for c in candidates[:4]]], FRAME_SCRIPT.encode(),
                           timeout=60 + args.count * (args.interval + 10))
    except GuestUnavailable as error:
        raise SystemExit(str(error)) from None
    out = results_dir(args, 'frame')
    out.mkdir(parents=True, exist_ok=True)
    frames = []
    for index, (header, data) in enumerate(split_grabs(stream), 1):
        if header.get('error'):
            frames.append(dict(index=index, error=header['error']))
            continue
        pixels = unpack_pixels(header, data)
        png = out / f'frame-{index}.png'
        write_png(png, pixels[0], pixels[1], interleave(*pixels[2:]))
        window = next((c for c in candidates if int(c['id'], 0) == int(header['window'], 0)), {})
        item = dict(index=index, png=str(png), window=header['window'], window_class=window.get('klass'),
                    window_name=window.get('name'), grabbed_epoch=header.get('time'),
                    stats=frame_stats(*pixels))
        if args.reference:
            add_reference(item, pixels, args.reference, args.tolerance, out / f'diff-{index}.png')
        frames.append(item)
    identity = session.identity()
    result = dict(kind='frame', label=args.label, time=time.strftime('%Y-%m-%dT%H:%M:%S%z'), source='guest-x11',
                  session=str(session.session), target=target, out=str(out), identity=identity,
                  gpu=gpu_identity(), frames=frames,
                  semantics='XGetImage of the game window inside the guest: the rendered image before host '
                            'presentation; exact (0,0,0) pixels; isolated = all 8 neighbours non-black')
    result['problems'] = list(session.warnings) + frame_problems(frames)
    write_json(out / 'frame.json', result)
    if args.json:
        write_json(Path(args.json), result)
    print_frame(result)
    print(f'wrote {out}')
    return 0


def frame_problems(frames: list) -> list:
    issues = []
    for frame in frames:
        name = frame.get('png') or f"grab {frame.get('index')}"
        if frame.get('error'):
            issues.append(f"{name}: {frame['error']}")
            continue
        issues += [f'{Path(name).name}: {finding}' for finding in frame['stats']['findings']]
        ref = frame.get('reference')
        if ref and not ref['comparable']:
            issues.append(f"{Path(name).name}: {ref['reason']}")
    return issues


def print_frame(r):
    gpu = r.get('gpu') or {}
    if gpu:
        print(f"frames from {r.get('target')} on {gpu.get('model')} ({gpu.get('family')})")
    for frame in r['frames']:
        if frame.get('error'):
            print(f"  ! grab {frame.get('index')}: {frame['error']}")
            continue
        s = frame['stats']
        print(f"  {frame['png']}: {s['width']}x{s['height']}, black {s['black']} ({s['black_share']:.2%}), "
              f"isolated black {s['isolated_black']}, luma {s['mean_luma']}, "
              f"dominant {s['dominant_color']} {s['dominant_share']:.1%}")
        ref = frame.get('reference')
        if ref:
            if ref['comparable']:
                print(f"    vs {ref['reference']}: {ref['differing']} pixels differ ({ref['differing_share']:.2%}, "
                      f"max channel delta {ref['max_channel_delta']}); reference black {ref['reference_stats']['black']}, "
                      f"isolated {ref['reference_stats']['isolated_black']}"
                      + (f"; diff {ref['diff_png']}" if ref.get('diff_png') else ''))
            else:
                print(f"    vs {ref['reference']}: {ref['reason']}")
    for problem in r.get('problems', []):
        print(f'  ! {problem}')


# ---------------------------------------------------------------- pipelines

KK_COMPILER_RE = re.compile(r'LIMEN_KK_SHADER_COMPILER path=(\S+) stages=(\d+)(?: reason=(.*))?')
KK_MSC_RE = re.compile(r'LIMEN_KK_MSC ([A-Za-z_-]+)')
MSC_REQUEST_RE = re.compile(r'LIMEN_KK_MSC worker_request pid=(\d+) bytes=(\d+)')
MSC_CONVERTER_RE = re.compile(r'LIMEN_KK_MSC converter=(\S+) sha256=([0-9a-f]+)')
FUTURE_MSL_RE = re.compile(r'LIMEN_KK_FUTURE_MSL_CACHE:result=(\w+) stages=(\d+)(?: bytes=(\d+))?')
MSC_CACHE_RE = re.compile(r'LIMEN_KK_MSC_CACHE kind=(\S+) result=(\S+)')
MSC_TIMING_RE = re.compile(r'LIMEN_KK_MSC_(CACHE_TIMING|CONVERSION) .*?elapsed_ns=(\d+)')
QOS_RE = re.compile(r'LIMEN_COMPILE_QOS:phase=(\S+)')
METAL_CACHE_RE = re.compile(r'LIMEN_METAL_CACHE:(loaded|store)[=:](\S*)')
PIPELINE_CACHE_RE = re.compile(r'LIMEN_PIPELINE_CACHE:(load|incompatible-or-invalid-header|store)\S*')
GPL_RE = re.compile(r'LIMEN_GPL:fallback=1:stage=(\d+):reason=(\S+)')
PIPELINE_EVENT_RE = re.compile(r'LIMEN_PIPELINE_EVENT:(\{.*?\})')
CACHE_ENV = ('LIMEN_KK_METAL_CACHE_DIR', 'MESA_SHADER_CACHE_DIR', 'LIMEN_VKR_CACHE_DIR', 'XDG_CACHE_HOME')


def clean_reason(text):
    """A reason from the text compiler line; interleaved stderr from another thread is cut off."""
    if text is None:
        return 'none'
    return re.split(r'\s*(?:LIMEN_|\[stderr\])', text, maxsplit=1)[0].strip() or 'none'


def duration_stats(values_ms: list) -> dict | None:
    if not values_ms:
        return None
    ordered = sorted(values_ms)
    return dict(count=len(ordered), total_ms=round(sum(ordered), 1), median_ms=round(statistics.median(ordered), 2),
                p95_ms=round(ordered[min(len(ordered) - 1, int(0.95 * len(ordered)))], 2),
                max_ms=round(ordered[-1], 2))


def count(mapping, key, amount=1):
    mapping[key] = mapping.get(key, 0) + amount


def summarize_pipelines(lines: list, worker=None) -> dict:
    """Shader/pipeline compilation from the session log: compile paths, MSC worker, caches, timings."""
    paths, reasons, json_paths, json_reasons, by_worker = {}, {}, {}, {}, {}
    msc_events, future_msl, msc_cache, qos, metal_cache, pipeline_cache, gpl = {}, {}, {}, {}, [], {}, {}
    conversions, cache_timing, futures, creates = [], [], [], []
    converters, requests, request_bytes = {}, 0, 0
    found = events(lines, ('LIMEN_SHADER_COMPILE', 'LIMEN_PIPELINE_FUTURE'))
    for event in found['LIMEN_SHADER_COMPILE']:
        if worker is not None and event.get('worker') != worker:
            continue
        count(json_paths, event.get('path'))
        if event.get('reason') not in (None, 'none'):
            count(json_reasons, f"{event.get('path')}: {event.get('reason')}")
        count(by_worker.setdefault(str(event.get('worker')), {}), event.get('path'))
    for event in found['LIMEN_PIPELINE_FUTURE']:
        if event.get('phase') == 'end' and (worker is None or event.get('worker') == worker):
            futures.append(event.get('elapsed_ns', 0) / 1e6)
    for line in lines:
        if 'LIMEN_' not in line:
            continue
        match = KK_COMPILER_RE.search(line)
        if match:
            count(paths, match.group(1))
            reason = clean_reason(match.group(3))
            if reason != 'none':
                count(reasons, f'{match.group(1)}: {reason}')
            continue
        match = MSC_CONVERTER_RE.search(line)
        if match:
            converters[match.group(2)] = os.path.basename(match.group(1))
            continue
        match = MSC_REQUEST_RE.search(line)
        if match:
            requests += 1
            request_bytes += int(match.group(2))
        match = KK_MSC_RE.search(line)
        if match:
            count(msc_events, match.group(1))
            continue
        match = FUTURE_MSL_RE.search(line)
        if match:
            item = future_msl.setdefault(match.group(1), dict(count=0, bytes=0))
            item['count'] += 1
            item['bytes'] += int(match.group(3) or 0)
            continue
        match = MSC_CACHE_RE.search(line)
        if match:
            count(msc_cache, f'{match.group(1)} {match.group(2)}')
            continue
        match = MSC_TIMING_RE.search(line)
        if match:
            (conversions if match.group(1) == 'CONVERSION' else cache_timing).append(int(match.group(2)) / 1e6)
            continue
        match = QOS_RE.search(line)
        if match:
            count(qos, match.group(1))
            continue
        match = METAL_CACHE_RE.search(line)
        if match:
            text = match.group(2) if match.group(1) == 'store' else 'loaded=' + match.group(2)
            fields = dict(re.findall(r'([\w-]+)=([^:\s]*)', text))
            metal_cache.append(dict(event=match.group(1), **{k: fields[k] for k in
                                                             ('loaded', 'bytes', 'saved', 'misses', 'path')
                                                             if k in fields}))
            continue
        match = PIPELINE_CACHE_RE.search(line)
        if match:
            count(pipeline_cache, match.group(1))
            continue
        match = GPL_RE.search(line)
        if match:
            count(gpl, match.group(2))
            continue
        match = PIPELINE_EVENT_RE.search(line)
        if match:
            try:
                event = json.loads(match.group(1))
            except ValueError:
                continue
            if event.get('begin') is False and (worker is None or event.get('worker') == worker):
                creates.append(event.get('host_ns', 0) / 1e6)
    total = sum(paths.values())
    summary = dict(
        compiler_lines=dict(total=total, by_path=paths, reasons=dict(sorted(reasons.items(), key=lambda kv: -kv[1]))),
        shader_compile_events=dict(total=sum(json_paths.values()), by_path=json_paths, by_worker=by_worker,
                                   reasons=dict(sorted(json_reasons.items(), key=lambda kv: -kv[1]))),
        msl_share=round(paths.get('msl', 0) / total, 3) if total else None,
        msc_worker=dict(events=msc_events, requests=requests, request_bytes=request_bytes,
                        failures=sum(v for k, v in msc_events.items() if 'failed' in k or 'error' in k),
                        fallbacks=sum(v for k, v in msc_events.items() if 'fallback' in k),
                        converters=converters),
        future_msl_cache=future_msl, msc_cache=msc_cache, metal_cache=metal_cache[-6:],
        pipeline_cache=pipeline_cache, gpl_fallbacks=gpl, compile_qos=qos,
        waited_compiles=qos.get('converter-promote', 0),
        timings=dict(pipeline_future=duration_stats(futures), host_pipeline_create=duration_stats(creates),
                     msc_conversion=duration_stats(conversions), msc_cache_lookup=duration_stats(cache_timing)))
    return summary


def cache_dirs(session) -> dict:
    """Shader cache directories for this session: renderer environment, machine folder, log paths."""
    found = {}
    for pid in ([session.game_worker] if session.game_worker else []) + list(session.workers):
        for key, value in session.worker_env(pid).items():
            if key in CACHE_ENV and value:
                found.setdefault(key, value)
        if found:
            break
    disk = session.disk()
    if disk:
        found.setdefault('shader-caches', str(disk.parent / 'shader-caches'))
        found.setdefault('prepared-shaders', str(disk.parent / 'prepared-shaders'))
    return found


def directory_size(path: Path, limit=500000) -> dict:
    files = size = 0
    newest = 0.0
    for root, _, names in os.walk(path):
        for name in names:
            try:
                stat = os.lstat(os.path.join(root, name))
            except OSError:
                continue
            files += 1
            size += stat.st_size
            newest = max(newest, stat.st_mtime)
            if files >= limit:
                return dict(files=files, mib=round(size / MIB, 1), truncated=True)
    return dict(files=files, mib=round(size / MIB, 1),
                newest=time.strftime('%Y-%m-%dT%H:%M:%S', time.localtime(newest)) if newest else None)


ZLIB_HEADERS = (b'\x78\xda', b'\x78\x9c', b'\x78\x01')
MATH_MODES = (b'safe', b'relaxed', b'fast')
STAGE_RE = re.compile(rb'^(vertex|fragment|kernel)\s+\S', re.M)


def decode_cache_entry(data: bytes):
    """(kind, payload): plain MSL, or the zlib stream inside a Mesa/MSC cache entry."""
    if b'metal_stdlib' in data:
        return 'msl', data
    starts = [i for i in (data.find(h) for h in ZLIB_HEADERS) if i >= 0]
    for start in sorted(starts):
        try:
            payload = zlib.decompressobj().decompress(data[start:])
        except zlib.error:
            continue
        if b'metal_stdlib' in payload or b'math_mode' in payload:
            return 'msl', payload
        if payload.startswith(b'MSC1'):
            return 'msc', payload
        if b'\x0b\x17\xc0\xde' in payload[:64] or payload.startswith(b'BC\xc0\xde'):
            return 'air', payload
        return 'other', payload
    return 'undecoded', None


def decode_msl_dir(root: Path, out: Path | None = None, limit=20000) -> dict:
    """Decode cache entries under root (read-only) and count MSL math_mode pragmas."""
    kinds, modes, stages = {}, {m.decode(): 0 for m in MATH_MODES}, {}
    entries_with = {m.decode(): 0 for m in MATH_MODES}
    examples, scanned = [], 0
    for directory, _, names in os.walk(root):
        for name in sorted(names):
            if name in ('index', '.lock') or name.endswith('.json'):
                continue
            path = Path(directory) / name
            scanned += 1
            if scanned > limit:
                break
            try:
                data = path.read_bytes()
            except OSError:
                continue
            kind, payload = decode_cache_entry(data)
            count(kinds, kind)
            if kind != 'msl':
                continue
            for mode in MATH_MODES:
                hits = payload.count(b'math_mode(' + mode + b')')
                modes[mode.decode()] += hits
                if hits:
                    entries_with[mode.decode()] += 1
            for stage in STAGE_RE.findall(payload):
                count(stages, stage.decode())
            if len(examples) < 5:
                examples.append(str(path.relative_to(root)))
            if out:
                target = out / (str(path.relative_to(root)).replace(os.sep, '_') + '.metal')
                target.parent.mkdir(parents=True, exist_ok=True)
                start = payload.find(b'//')
                target.write_bytes(payload[start if 0 <= start < 4096 else 0:])
    return dict(root=str(root), scanned=min(scanned, limit), kinds=kinds, msl_entries=kinds.get('msl', 0),
                math_mode_pragmas=modes, entries_with_math_mode=entries_with, stage_functions=stages,
                examples=examples, decoded_to=str(out) if out else None)


def cmd_pipelines(args):
    session = None
    if args.log:
        lines = []
        for path in args.log:
            lines += Path(path).read_text(errors='replace').splitlines()
        source = dict(logs=list(args.log))
    else:
        session = Session(args)
        if args.seconds:
            cursor = LogCursor(session.session)
            print(f'collecting compile events for {args.seconds:g} s ...', file=sys.stderr)
            time.sleep(args.seconds)
            lines = cursor.read_new()
            source = dict(session=str(session.session), window_s=args.seconds, truncated=cursor.truncated)
        else:
            lines = recent_lines(session.session, max_bytes=64 * 1024 ** 2)
            source = dict(session=str(session.session), note='the session log keeps only its last few MB '
                          '(about a minute of a busy game); use --seconds to collect a window')
    worker = None if args.all_workers else (args.worker or (session.game_worker if session else None))
    summary = summarize_pipelines(lines, worker)
    result = dict(kind='pipelines', label=args.label, time=time.strftime('%Y-%m-%dT%H:%M:%S%z'),
                  source=source, lines=len(lines), worker=worker, summary=summary)
    caches = dict(cache_dirs(session)) if session else {}
    for index, path in enumerate(args.cache_dir or []):
        caches[f'extra-{index + 1}'] = path
    result['caches'] = {key: dict(path=path, **(directory_size(Path(path)) if Path(path).is_dir() else dict(missing=True)))
                        for key, path in caches.items()}
    if session:
        result['identity'] = session.identity()
    if args.decode_msl:
        result['decoded'] = decode_msl_dir(Path(args.decode_msl), Path(args.decode_out) if args.decode_out else None)
    problems = list(session.warnings) if session else []
    if summary['msc_worker']['failures']:
        problems.append(f"{summary['msc_worker']['failures']} shader converter worker failures or errors")
    if summary['gpl_fallbacks']:
        problems.append(f"graphics pipeline library fallbacks: {summary['gpl_fallbacks']}")
    result['problems'] = problems
    print_pipelines(result)
    if args.json:
        write_json(Path(args.json), result)
        print(f'wrote {args.json}')
    return 0


def print_pipelines(r):
    s = r['summary']
    print(f"shader compiles in {r['lines']} log lines:")
    c = s['compiler_lines']
    print(f"  KK compile paths (all renderers): {c['by_path'] or 'none'} (MSL share {s['msl_share']})")
    for reason, number in list(c['reasons'].items())[:8]:
        print(f'    {number:>6}  {reason}')
    e = s['shader_compile_events']
    if e['total']:
        print(f"  compile events of renderer {r['worker'] or 'all'}: {e['by_path']}")
    m = s['msc_worker']
    print(f"  MSC worker: {m['requests']} requests ({m['request_bytes']} bytes), events {m['events'] or 'none'}")
    if s['future_msl_cache']:
        print(f"  future-MSL cache: {s['future_msl_cache']}")
    if s['msc_cache']:
        print(f"  MSC cache: {s['msc_cache']}")
    print(f"  compiles a thread waited for (converter-promote): {s['waited_compiles']}")
    for name, stats in s['timings'].items():
        if stats:
            print(f"  {name}: n {stats['count']}, median {stats['median_ms']} ms, p95 {stats['p95_ms']} ms, "
                  f"max {stats['max_ms']} ms, total {stats['total_ms']} ms")
    if s['pipeline_cache']:
        print(f"  Venus pipeline cache: {s['pipeline_cache']}")
    for item in s['metal_cache'][-3:]:
        print(f"  Metal cache {item}")
    for key, cache in r.get('caches', {}).items():
        print(f"  cache {key}: {cache['path']} " + ('(missing)' if cache.get('missing') else
                                                     f"{cache['files']} files, {cache['mib']} MiB"))
    d = r.get('decoded')
    if d:
        print(f"  decoded {d['scanned']} entries under {d['root']}: {d['kinds']}; math_mode pragmas "
              f"{d['math_mode_pragmas']} in {d['entries_with_math_mode']} entries; stages {d['stage_functions']}")
    for problem in r['problems']:
        print(f'  ! {problem}')


# ---------------------------------------------------------------- compare

FRONT_STATES = ((0.95, 'frontmost'), (0.05, 'mixed'), (-1, 'background'))


def file_sha256(path) -> str | None:
    try:
        digest = hashlib.sha256()
        with open(path, 'rb') as f:
            for chunk in iter(lambda: f.read(1 << 20), b''):
                digest.update(chunk)
        return digest.hexdigest()
    except OSError:
        return None


def content_identity(paths) -> dict:
    """{file name: sha256}, so two app copies with the same files compare equal."""
    return {os.path.basename(p): file_sha256(p) for p in paths or []}


def bundle_relative_env(env, bundle) -> dict | None:
    if env is None:
        return None
    env = {k: v for k, v in env.items() if not VOLATILE_ENV.search(k)}
    return {k: v.replace(bundle, '<app>') for k, v in env.items()} if bundle else env


def front_state(fraction):
    if fraction is None:
        return None
    return next(name for limit, name in FRONT_STATES if fraction >= limit)


def compare_rules(a: dict, b: dict, allow=()) -> tuple:
    """(refusals, warnings) for comparing two sample JSONs."""
    refusals, warnings = [], []
    ia, ib = a['identity'], b['identity']
    for name, sample in (('A', a), ('B', b)):
        if not sample['identity'].get('nice_all_zero', False):
            refusals.append(f'{name}: a Limen process ran at non-zero nice {sample["identity"].get("nice")}')
        if front_state(sample['identity'].get('frontmost_fraction')) == 'mixed':
            refusals.append(f'{name}: Limen was frontmost only part of the time')
        if sample.get('aggregate', {}).get('compile_active_windows'):
            warnings.append(f'{name}: shader compilation was active in some windows')
        if sample.get('settle') and not sample['settle'].get('settled'):
            warnings.append(f'{name}: compiles had not settled')
        if any(w.get('gpu_contention') for w in sample.get('windows', [])):
            warnings.append(f'{name}: another process used the GPU (see gpu_contention)')
        if len(sample.get('windows', [])) < 2:
            warnings.append(f'{name}: one window only; use --repeat 3 or more')
    for name, sample in (('A', a), ('B', b)):
        if front_state(sample['identity'].get('frontmost_fraction')) == 'background':
            warnings.append(f'{name}: Limen was not frontmost; fine for A/B if both match, not a baseline')
    hard = dict(frontmost=(front_state(ia.get('frontmost_fraction')), front_state(ib.get('frontmost_fraction'))),
                guest_app=(ia.get('guest_app'), ib.get('guest_app')),
                refresh_millihz=(ia.get('refresh_millihz'), ib.get('refresh_millihz')),
                display_size=(ia.get('display_size'), ib.get('display_size')),
                host=(ia.get('host'), ib.get('host')), power=(ia.get('power'), ib.get('power')))
    for key, (va, vb) in hard.items():
        if va != vb:
            (warnings if key in allow else refusals).append(f'{key} differs: {va} vs {vb}')
    soft_rules(ia, ib, allow, refusals, warnings)
    return refusals, warnings


def soft_rules(ia: dict, ib: dict, allow, refusals: list, warnings: list) -> None:
    """Build differences (driver, renderer settings, stack, runtime, app) that --allow can accept."""
    # Two app copies differ by path; compare file contents when both results have them.
    hashed = all(i.get('game_worker_driver_sha256') for i in (ia, ib))
    soft = dict(driver=tuple(i.get('game_worker_driver_sha256' if hashed else 'game_worker_driver') for i in (ia, ib)),
                worker_env=tuple(bundle_relative_env(i.get('game_worker_env'), i.get('app_bundle') if hashed else None)
                                 for i in (ia, ib)),
                stack=(ia.get('stack'), ib.get('stack')), runtime=(ia.get('runtime'), ib.get('runtime')),
                app_bundle=tuple(i.get('app_binary_sha256' if hashed else 'app_bundle') for i in (ia, ib)))
    for key, (va, vb) in soft.items():
        if va is None or vb is None:  # older result without this field
            continue
        if va != vb:
            message = f'{key} differs: {describe_difference(va, vb)}'
            (warnings if key in allow else refusals).append(
                message + ('' if key in allow else f' (pass --allow {key} if this is the variable under test)'))


def memory_compare_rules(a: dict, b: dict, allow=()) -> tuple:
    """(refusals, warnings) for comparing two `memory --json` results."""
    refusals, warnings = [], []
    for name, result in (('A', a), ('B', b)):
        if not result.get('identity'):
            refusals.append(f'{name}: no Limen session was running (host figures only)')
        if result.get('guest') is None:
            warnings.append(f'{name}: no Linux breakdown ({result.get("guest_error") or "--no-guest"})')
    if refusals:
        return refusals, warnings
    ia, ib = a['identity'], b['identity']
    ca, cb = a.get('configured') or {}, b.get('configured') or {}
    hard = dict(host=(ia.get('host'), ib.get('host')),
                memsize=(a['host'].get('memsize_gib'), b['host'].get('memsize_gib')),
                guest_app=(ia.get('guest_app'), ib.get('guest_app')),
                guest_memory=(ca.get('guest_memory_mib'), cb.get('guest_memory_mib')),
                graphics_memory=(ca.get('graphics_memory_mib'), cb.get('graphics_memory_mib')),
                cpus=(ca.get('cpus'), cb.get('cpus')),
                display_size=(ia.get('display_size'), ib.get('display_size')))
    for key, (va, vb) in hard.items():
        if va != vb:
            allowed = key in allow or (key == 'memsize' and 'host' in allow)
            (warnings if allowed else refusals).append(
                f'{key} differs: {va} vs {vb}' + ('' if allowed else f' (pass --allow {key} if this is the '
                                                                     'variable under test)'))
    soft_rules(ia, ib, allow, refusals, warnings)
    seconds = (a['host'].get('seconds') or 0, b['host'].get('seconds') or 0)
    if min(seconds) and max(seconds) > 2 * min(seconds):
        warnings.append(f'window lengths differ: {seconds[0]} s vs {seconds[1]} s (rates compare, deltas do not)')
    return refusals, warnings


def memory_rows(result: dict) -> dict:
    h = result['host']
    rows = {'swap used end MiB': h['swap_used_mib'].get('end'), 'swap growth MiB': h['swap_used_mib'].get('delta'),
            'swapins/s': h['rates'].get('swapins_per_s'), 'swapouts/s': h['rates'].get('swapouts_per_s'),
            'decompressions/s': h['rates'].get('decompressions_per_s'),
            'compressions/s': h['rates'].get('compressions_per_s'),
            'compressor MiB': h['compressor_mib'].get('end'), 'free MiB (min)': h['free_mib'].get('min'),
            'free disk GiB (min)': h['disk_free_gib'].get('min'),
            'GPU in use MiB': (h.get('gpu_memory') or {}).get('in_use_mib')}
    limen = result.get('limen') or {}
    rows['Limen footprint MiB'] = limen.get('total_footprint_mib')
    for role in ('vmm', 'renderer', 'app', 'xpc', 'compiler'):
        rows[f'{role} footprint MiB'] = (limen.get('by_role') or {}).get(role, {}).get('footprint_mib')
    fpr = result.get('free_page_reporting') or {}
    rows['free-page returned GiB'] = fpr.get('returned_gib')
    guest = result.get('guest') or {}
    for key in ('available', 'free', 'page_cache', 'kernel', 'zram_ram', 'swap_used'):
        rows[f'Linux {key} MiB'] = (guest.get('meminfo_mib') or {}).get(key)
    for name, item in (guest.get('components') or {}).items():
        rows[f'Linux {name} MiB'] = item.get('pss_mib')
    return rows


def print_table(ra: dict, rb: dict, label_a: str, label_b: str) -> None:
    print(f"{'metric':<26}{'A: ' + label_a:>22}{'B: ' + label_b:>22}{'delta':>12}{'delta %':>10}")
    for key in list(ra) + [k for k in rb if k not in ra]:
        va, vb = ra.get(key), rb.get(key)
        delta = round(vb - va, 2) if isinstance(va, (int, float)) and isinstance(vb, (int, float)) else None
        percent = f'{100 * delta / va:+.1f}' if delta is not None and va else ''
        print(f'{key:<26}{str(va):>22}{str(vb):>22}{str(delta) if delta is not None else "":>12}{percent:>10}')


def describe_difference(a, b) -> str:
    if isinstance(a, dict) and isinstance(b, dict):
        keys = sorted(k for k in set(a) | set(b) if a.get(k) != b.get(k))
        return '; '.join(f'{k}: {a.get(k)!r} -> {b.get(k)!r}' for k in keys)
    return f'{a} vs {b}'


def metric_rows(sample: dict) -> dict:
    windows = sample.get('windows', [])
    rows = {'fps (median)': sample.get('aggregate', {}).get('fps_median'),
            'fps min': sample.get('aggregate', {}).get('fps_min'),
            'fps max': sample.get('aggregate', {}).get('fps_max'),
            'GPU util %': sample.get('aggregate', {}).get('gpu_util_mean')}

    def mean(values):
        values = [v for v in values if v is not None]
        return round(statistics.mean(values), 1) if values else None
    rows['VMM CPU %'] = mean(w['cpu']['vmm'] for w in windows)
    rows['worker CPU %'] = mean(w['cpu']['game_worker'] for w in windows)
    rows['compiler CPU %'] = mean(w['cpu']['compilers'] for w in windows)
    for key in ENCODER_RATES:
        rows[f'{key}/s'] = mean((w.get('encoders') or {}).get('per_second', {}).get(key) for w in windows)
    fps = rows['fps (median)']
    for key in ('draws', 'cmd_buffers', 'render_encoders', 'compute_interrupts', 'dispatches'):
        rate = rows.get(f'{key}/s')
        rows[f'{key}/frame'] = round(rate / fps, 1) if rate is not None and fps else None
    rows['heap_peak_kb'] = max(((w.get('encoders') or {}).get('heap_peak_kb') or 0 for w in windows), default=None)
    return rows


def cmd_compare(args):
    a, b = (json.loads(Path(p).read_text()) for p in (args.a, args.b))
    kinds = (a.get('kind'), b.get('kind'))
    if kinds[0] != kinds[1] or kinds[0] not in ('sample', 'memory'):
        raise SystemExit(f'compare takes two `sample --json` or two `memory --json` results, not {kinds[0]} '
                         f'and {kinds[1]}')
    rules = memory_compare_rules if kinds[0] == 'memory' else compare_rules
    refusals, warnings = rules(a, b, set(args.allow or ()))
    for item in warnings:
        print(f'  warning: {item}')
    if refusals:
        for item in refusals:
            print(f'  REFUSED: {item}')
        if not args.force:
            print('Not comparable. Fix the setup and re-measure, or pass --force to print anyway.')
            return 2
    rows = memory_rows if kinds[0] == 'memory' else metric_rows
    print_table(rows(a), rows(b), a.get('label') or Path(args.a).stem, b.get('label') or Path(args.b).stem)
    return 0 if not refusals else 2


# ---------------------------------------------------------------- capture

CAPTURE_WARNINGS = (
    'Frame capture needs a private KosmicKrisp build with LIMEN_KOSMICKRISP_TEST_GPU_TRIGGER=1.',
    'Capture builds use tessellation batch size 1: their counters and timings are not product behaviour.',
    "Apple's capture can crash the renderer worker in stopCapture on large (multi-GB) captures. "
    'Save the game first; a crashed worker loses the game\'s device.',
    'Each worker captures at most once; it stops after 2 s or 256 command buffers.')


def cmd_capture(args):
    for warning in CAPTURE_WARNINGS:
        print(f'! {warning}')
    session = Session(args)
    worker = session.game_worker
    if worker is None:
        raise SystemExit('No game worker found; pass --worker PID')
    lines = recent_lines(session.session, max_bytes=64 * 1024 ** 2)  # every rotated part
    marks = [m for m in (parse_capture(line) for line in lines) if m and m.get('worker') == worker]
    trigger = args.trigger or next((m['trigger'] for m in marks if 'trigger' in m), None)
    cache = session.worker_env(worker).get('LIMEN_KK_METAL_CACHE_DIR')
    if not trigger and cache and (Path(cache) / 'gpu-capture').is_dir():
        # The trigger line is printed once at worker start and has often rotated out of the log;
        # only capture builds create gpu-capture/ in the worker's Metal cache.
        trigger = str(Path(cache) / 'gpu-capture' / f'capture-next-{worker}')
    if not trigger:
        raise SystemExit(f'Worker {worker} is not a capture build: no LIMEN_GPU_CAPTURE trigger line and no '
                         'gpu-capture/ directory in its LIMEN_KK_METAL_CACHE_DIR.')
    if Path(trigger).exists():
        raise SystemExit(f'{trigger} already exists: another capture request is pending.')
    if any('stopped' in m or 'started' in m for m in marks):
        raise SystemExit(f'Worker {worker} already captured once this session; it will not capture again.')
    if free_gib() < args.min_free_gib:
        raise SystemExit(f'Only {free_gib():.0f} GiB free; captures reach several GiB. Need {args.min_free_gib}.')
    if not args.yes:
        raise SystemExit('Re-run with --yes after reading the warnings above.')
    out = results_dir(args, 'live-capture')
    out.mkdir(parents=True, exist_ok=True)
    identity = session.identity()  # before the trigger: the worker may not survive the capture
    cursor = LogCursor(session.session)
    Path(trigger).touch()
    print(f'triggered {trigger}; waiting for started=1 ...')
    started = stopped = None
    deadline = time.monotonic() + args.start_timeout
    log = []
    while time.monotonic() < deadline:
        time.sleep(0.5)
        for line in cursor.read_new():
            mark = parse_capture(line)
            if mark and mark.get('worker') == worker:
                log.append(mark)
                if 'started' in mark:
                    started = mark
                    deadline = time.monotonic() + args.stop_timeout
                if 'stopped' in mark:
                    stopped = mark
                if 'failed' in mark or 'disabled' in mark:
                    stopped = mark
        if stopped:
            break
        if worker not in processes():
            break
    result = dict(kind='capture', time=time.strftime('%Y-%m-%dT%H:%M:%S%z'), worker=worker,
                  marks=log, identity=identity, warnings=list(CAPTURE_WARNINGS))
    complete = bool(started and stopped and 'stopped' in stopped)
    source = Path(started['path']) if started and started.get('path') else None
    if not started and Path(trigger).exists():
        Path(trigger).unlink()
        result['error'] = 'the worker did not consume the trigger; removed it so it cannot fire later'
    elif not complete and worker not in processes():
        result['error'] = 'the worker exited during capture (Apple capture crash?); the gputrace is incomplete'
    elif not complete:
        result['error'] = f'no stopped=1 line ({stopped}); not moving the gputrace'
    elif source is None or not source.exists():
        result['error'] = f'stopped=1 was logged but {source} does not exist'
    else:
        size, stable, waited = -1, 0, 0
        while stable < 3 and waited < 120:  # let the bundle stop growing after stopCapture returns
            time.sleep(1)
            waited += 1
            current = path_size(source)
            stable = stable + 1 if current == size else 0
            size = current
        destination = out / source.name
        shutil.move(str(source), str(destination))
        result['gputrace'] = str(destination)
        result['gputrace_gib'] = round(size / 1024 ** 3, 2)
    write_json(out / 'capture.json', result)
    print(json.dumps({k: v for k, v in result.items() if k not in ('identity', 'warnings')}, indent=2))
    print(RETENTION_NOTE)
    return 1 if result.get('error') else 0


# ---------------------------------------------------------------- report

REPORT_KINDS = ('status', 'sample', 'gpu-trace', 'guest', 'capture', 'memory', 'frame', 'pipelines')


def cmd_report(args):
    directory = Path(args.dir)
    items = []
    for path in sorted(directory.rglob('*.json')):
        try:
            data = json.loads(path.read_text())
        except (OSError, ValueError):
            continue
        if isinstance(data, dict) and data.get('kind') in REPORT_KINDS:
            items.append((path, data))
    if not items:
        raise SystemExit(f'No limen-profile JSON results under {directory}')
    out = Path(args.out) if args.out else directory / 'report.md'
    out.write_text(render_report(items, directory))
    print(f'wrote {out}')
    return 0


def render_report(items, directory: Path) -> str:
    lines = [f'# Live session profile: {directory.name}', '',
             f'Generated by `scripts/limen-profile report` on {time.strftime("%Y-%m-%d %H:%M %Z")}.', '']
    identity = next((d['identity'] for _, d in items if d.get('identity')), None)
    gpu = next((d['gpu'] for _, d in items if d.get('gpu')), None)
    if identity:
        stack = identity.get('stack', {})
        lines += ['## Setup', '',
                  f"- Host: {identity['host'].get('model')} {identity['host'].get('chip')}, macOS "
                  f"{identity['host'].get('macos')} ({identity['host'].get('macos_build')}); power {identity.get('power')}",
                  f"- App bundle: `{identity.get('app_bundle')}`; runtime `{identity.get('runtime')}`",
                  f"- Stack: {stack.get('Selected stack')} (desktop {stack.get('Desktop')}); "
                  + ', '.join(f'`{k}={v}`' for k, v in stack.items() if k.startswith('LIMEN_')),
                  f"- Guest app {identity.get('guest_app')} at {identity.get('display_size')}, "
                  f"{(identity.get('refresh_millihz') or 0) / 1000} Hz",
                  f"- Game worker {identity.get('game_worker')} loaded: "
                  + ', '.join(f'`{p}`' for p in identity.get('game_worker_driver', []))]
        if gpu:
            lines.append(f"- GPU: {gpu.get('model')} ({gpu.get('family')}, {gpu.get('cores')} cores, "
                         f"driver {gpu.get('driver_version')})")
        lines.append('')
    samples = [(p, d) for p, d in items if d['kind'] == 'sample']
    if samples:
        lines += ['## Samples', '',
                  '| file | label | windows | fps median (min-max) | GPU util % | VMM CPU % | worker CPU % '
                  '| draws/s | cmd buffers/s | frontmost | nice 0 | compiling |',
                  '|---|---|---|---|---|---|---|---|---|---|---|---|']
        for path, d in samples:
            rows, a = metric_rows(d), d['aggregate']
            lines.append(f"| `{path.relative_to(directory)}` | {d.get('label') or ''} | {len(d['windows'])} "
                         f"| {a['fps_median']} ({a['fps_min']}-{a['fps_max']}) | {a['gpu_util_mean']} "
                         f"| {rows['VMM CPU %']} | {rows['worker CPU %']} | {rows['draws/s']} "
                         f"| {rows['cmd_buffers/s']} | {d['identity'].get('frontmost_fraction')} "
                         f"| {d['identity'].get('nice_all_zero')} | {a['compile_active_windows']} |")
        lines.append('')
    for path, d in items:
        if d['kind'] == 'gpu-trace' and d.get('summary'):
            lines += [f'## GPU trace `{path.relative_to(directory)}` {d.get("label") or ""}', '',
                      '```', format_intervals(d['summary']), '```', '']
    for path, d in items:
        if d['kind'] == 'guest':
            lines += [f'## Guest `{path.relative_to(directory)}`', '',
                      f"- Game {d.get('game')}; wineserver {d.get('wineserver')}; load {d.get('loadavg')}",
                      f"- Debug logging active: {d.get('debug_active') or 'none'}",
                      f"- Steam LaunchOptions: {d.get('launch_options') or 'none'}", '',
                      '| CPU % | pid | name |', '|---|---|---|']
            lines += [f"| {t['cpu']} | {t['pid']} | {t['name']} |" for t in d['top'][:10]]
            lines.append('')
        if d['kind'] == 'capture':
            lines += [f'## Frame capture `{path.relative_to(directory)}`', '',
                      f"- Worker {d['worker']}: {d.get('gputrace') or d.get('error')}",
                      '- Capture builds use tessellation batch size 1; not product counters.', '']
    for path, d in items:
        lines += report_section(path.relative_to(directory), d)
    problems = sorted({p for _, d in items for p in d.get('problems', [])})
    lines += ['## Problems recorded', ''] + ([f'- {p}' for p in problems] or ['- none']) + ['']
    return '\n'.join(lines)


def report_section(name, d) -> list:
    """Markdown for the memory, frame and pipelines results."""
    if d['kind'] == 'memory':
        h = d['host']
        lines = [f'## Memory `{name}` {d.get("label") or ""}', '',
                 f"- Mac: pressure {h['pressure']['end']} (worst {h['pressure']['worst']}); swap "
                 f"{h['swap_used_mib']['start']} -> {h['swap_used_mib']['end']} MiB over {h['seconds']} s; "
                 f"swapins {h['rates']['swapins_per_s']}/s, swapouts {h['rates']['swapouts_per_s']}/s, "
                 f"decompressions {h['rates']['decompressions_per_s']}/s; compressor {h['compressor_mib']['end']} MiB; "
                 f"free {h['free_mib']['end']} MiB; free disk {h['disk_free_gib']['end']} GiB"]
        if d.get('configured'):
            c = d['configured']
            lines.append(f"- Configured: Linux {c['guest_memory_mib']} MiB, graphics {c['graphics_memory_mib']} MiB, "
                         f"{c['cpus']} CPUs")
        if d.get('free_page_reporting'):
            lines.append(f"- Free-page reporting returned {d['free_page_reporting']['returned_gib']} GiB this boot")
        if d.get('limen'):
            lines += ['', '| footprint MiB | resident MiB | window peak MiB | process |', '|---|---|---|---|']
            lines += [f"| {p['footprint_mib']} | {p['resident_mib']} | {p['window_max_footprint_mib']} | {p['label']} |"
                      for p in d['limen']['processes'][:12]]
        if d.get('guest'):
            m = d['guest']['meminfo_mib']
            lines += ['', f"Linux: total {m['total']} MiB, available {m['available']}, page cache {m['page_cache']}, "
                      f"kernel {m['kernel']}, zram RAM {m['zram_ram']}, swap used {m['swap_used']}", '',
                      '| PSS MiB | swapped MiB | processes | component |', '|---|---|---|---|']
            lines += [f"| {i['pss_mib']} | {i['swap_pss_mib']} | {i['processes']} | {n} |"
                      for n, i in d['guest']['components'].items()]
        return lines + ['']
    if d['kind'] == 'frame':
        lines = [f'## Frames `{name}` {d.get("label") or ""}', '',
                 '| frame | size | black | isolated black | luma | vs reference |', '|---|---|---|---|---|---|']
        for f in d['frames']:
            if f.get('error'):
                lines.append(f"| {f.get('index')} | error: {f['error']} | | | | |")
                continue
            s, ref = f['stats'], f.get('reference')
            versus = (f"{ref['differing_share']:.2%} differ" if ref and ref['comparable']
                      else ref['reason'] if ref else '')
            lines.append(f"| `{Path(f['png']).name}` | {s['width']}x{s['height']} | {s['black']} | "
                         f"{s['isolated_black']} | {s['mean_luma']} | {versus} |")
        return lines + ['']
    if d['kind'] == 'pipelines':
        s = d['summary']
        lines = [f'## Shader compilation `{name}` {d.get("label") or ""}', '',
                 f"- KK compile paths: {s['compiler_lines']['by_path']} (MSL share {s['msl_share']})",
                 f"- MSL reasons: {dict(list(s['compiler_lines']['reasons'].items())[:5]) or 'none'}",
                 f"- MSC worker: {s['msc_worker']['requests']} requests, events {s['msc_worker']['events']}",
                 f"- Future-MSL cache: {s['future_msl_cache'] or 'none'}; waited compiles {s['waited_compiles']}"]
        for key, stats in s['timings'].items():
            if stats:
                lines.append(f"- {key}: n {stats['count']}, median {stats['median_ms']} ms, p95 {stats['p95_ms']} ms, "
                             f"max {stats['max_ms']} ms")
        for key, cache in d.get('caches', {}).items():
            lines.append(f"- cache {key}: " + ('missing' if cache.get('missing') else f"{cache['files']} files, {cache['mib']} MiB"))
        if d.get('decoded'):
            lines.append(f"- Decoded MSL: {d['decoded']['msl_entries']} entries, math_mode pragmas "
                         f"{d['decoded']['math_mode_pragmas']}")
        return lines + ['']
    return []


# ---------------------------------------------------------------- CLI

def main(argv=None):
    parser = argparse.ArgumentParser(prog='limen-profile', description=__doc__.splitlines()[0])
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument('--application-support-root', help='app-state root (default: from the running VMM)')
    common.add_argument('--session', help='session log directory (default: newest for the running app)')
    common.add_argument('--worker', type=int, help='renderer worker pid (default: most draws)')
    common.add_argument('--vmm-pid', type=int, help='VMM pid when several run')
    common.add_argument('--ssh-key', help='developer SSH key (default: <app-state>/DeveloperAccess/id_ed25519)')
    sub = parser.add_subparsers(dest='command', required=True)

    p = sub.add_parser('status', parents=[common], help='find the session, workers, loaded driver, nice and frontmost app')
    p.add_argument('--json')
    p.set_defaults(func=cmd_status)

    p = sub.add_parser('sample', parents=[common], help='fps, GPU util, host CPU and KK encoder rates over a window')
    p.add_argument('--seconds', type=float, default=10.0)
    p.add_argument('--repeat', type=int, default=1)
    p.add_argument('--wait-settled', action='store_true', help='first wait until compiler CPU < 20%% for 20 s')
    p.add_argument('--settle-cap', type=float, default=300.0, help='maximum settle wait in seconds')
    p.add_argument('--label')
    p.add_argument('--json')
    p.set_defaults(func=cmd_sample)

    p = sub.add_parser('memory', parents=[common],
                       help='Mac memory pressure, swap and compressor; Limen footprints; Linux breakdown')
    p.add_argument('--seconds', type=float, default=10.0, help='window length (default 10)')
    p.add_argument('--interval', type=float, default=2.0, help='seconds between samples (default 2)')
    p.add_argument('--no-guest', action='store_true', help='skip the Linux breakdown over SSH')
    p.add_argument('--label')
    p.add_argument('--json')
    p.set_defaults(func=cmd_memory)

    p = sub.add_parser('frame', parents=[common],
                       help="grab the game's window inside the guest; black/NaN-like pixels; diff to a reference")
    p.add_argument('--count', type=int, default=1)
    p.add_argument('--interval', type=float, default=1.0, help='seconds between grabs')
    p.add_argument('--window', help='X window id (default: the largest window of the running game)')
    p.add_argument('--window-class', help='X class to look for (default: the game, steam_app_<id>)')
    p.add_argument('--reference', help='PNG from another build or Mac to diff against (same size)')
    p.add_argument('--tolerance', type=int, default=0, help='per-channel difference ignored by the diff')
    p.add_argument('--from-png', nargs='+', help='analyze existing PNGs instead of grabbing')
    p.add_argument('--out', help='output directory (default <results>/frame-<time>)')
    p.add_argument('--name', help='directory name in the results directory')
    p.add_argument('--label')
    p.add_argument('--json')
    p.set_defaults(func=cmd_frame)

    p = sub.add_parser('pipelines', parents=[common],
                       help='shader compile paths, converter worker, compile timings and cache sizes')
    p.add_argument('--seconds', type=float, help='collect new log lines for this long instead of the log tail')
    p.add_argument('--all-workers', action='store_true', help='count every renderer, not only the game')
    p.add_argument('--log', nargs='+', help='summarize these log files instead of the running session')
    p.add_argument('--cache-dir', action='append', help='another cache directory to size (repeatable)')
    p.add_argument('--decode-msl', help='decode KosmicKrisp cache entries under DIR and count math_mode pragmas')
    p.add_argument('--decode-out', help='with --decode-msl: write the decoded MSL here')
    p.add_argument('--label')
    p.add_argument('--json')
    p.set_defaults(func=cmd_pipelines)

    p = sub.add_parser('gpu-trace', parents=[common], help='xctrace Metal Application + GPU on the game worker, summarized')
    p.add_argument('--seconds', type=float, default=3.0)
    p.add_argument('--out', help='output directory (default <results>/live-gpu-trace-<time>)')
    p.add_argument('--name', help='directory name in the results directory')
    p.add_argument('--label')
    p.add_argument('--top', type=int, default=10)
    p.add_argument('--keep-xml', action='store_true')
    p.add_argument('--delete-trace', action='store_true', help='delete the .trace after summarizing')
    p.add_argument('--min-free-gib', type=float, default=30.0)
    p.add_argument('--from-xml', help='only summarize an existing metal-gpu-intervals export')
    p.add_argument('--fps', type=float, help='with --from-xml: fps for per-frame figures')
    p.add_argument('--json', help='with --from-xml: write the summary JSON here')
    p.set_defaults(func=cmd_gpu_trace)

    p = sub.add_parser('guest', parents=[common], help='guest CPU, game debug environment and Steam launch options (read-only SSH)')
    p.add_argument('--label')
    p.add_argument('--json')
    p.set_defaults(func=cmd_guest)

    p = sub.add_parser('compare', help='compare two `sample --json` or two `memory --json` results; '
                                       'refuses unlike setups')
    p.add_argument('a')
    p.add_argument('b')
    p.add_argument('--allow', action='append', choices=('driver', 'worker_env', 'stack', 'runtime', 'app_bundle', 'power',
                                                        'host', 'display_size', 'refresh_millihz', 'guest_app',
                                                        'frontmost', 'memsize', 'guest_memory', 'graphics_memory',
                                                        'cpus'),
                   help='a difference that is the variable under test (repeatable)')
    p.add_argument('--force', action='store_true')
    p.set_defaults(func=cmd_compare)

    p = sub.add_parser('capture', parents=[common], help='triggered Metal frame capture (private capture builds only)')
    p.add_argument('--yes', action='store_true')
    p.add_argument('--trigger', help='trigger file path when the trigger line rotated out of the log')
    p.add_argument('--out')
    p.add_argument('--name')
    p.add_argument('--min-free-gib', type=float, default=60.0)
    p.add_argument('--start-timeout', type=float, default=10.0)
    p.add_argument('--stop-timeout', type=float, default=60.0)
    p.set_defaults(func=cmd_capture)

    p = sub.add_parser('report', help='bundle the JSON results in DIR into report.md')
    p.add_argument('dir')
    p.add_argument('--out')
    p.set_defaults(func=cmd_report)

    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == '__main__':
    sys.exit(main())
