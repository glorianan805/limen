#!/usr/bin/env python3
"""Bounded ARM64 thread capture for an already hung Warframe process.

Run as the game's UID over DeveloperAccess SSH. This never changes ptrace policy,
writes target memory, sends a target signal, or enables PTRACE_O_EXITKILL.
The supervisor can terminate only its own tracer child. Linux automatically
detaches tracees when that child exits; normal paths explicitly detach first.
"""
import argparse
import ctypes
import errno
import json
import os
from pathlib import Path
import platform
import re
import select
import signal
import sys
import time

PTRACE_DETACH = 17
PTRACE_GETREGSET = 0x4204
PTRACE_SEIZE = 0x4206
PTRACE_INTERRUPT = 0x4207
PTRACE_EVENT_STOP = 128
NT_PRSTATUS = 1
WAIT_ALL = 0x40000000
MAX_MAPS_BYTES = 8 * 1024 * 1024
THREAD_NAMES = re.compile(r"dxvk|wsi|present|submit|queue|(^|[-_ ])cs($|[-_ ])", re.I)
MODULE_NAMES = re.compile(
    r"wine|dxvk|vkd3d|d3d(?:9|10|11|12)|dxgi|libc[.-]|ld-linux|fex|warframe", re.I
)


class CaptureError(RuntimeError):
    pass


class CleanupError(CaptureError):
    """The tracer must exit immediately so the kernel detaches any remaining TID."""


class CaptureInterrupted(BaseException):
    pass


class Arm64Registers(ctypes.Structure):
    _fields_ = [("x", ctypes.c_uint64 * 31), ("sp", ctypes.c_uint64),
                ("pc", ctypes.c_uint64), ("pstate", ctypes.c_uint64)]


class Iovec(ctypes.Structure):
    _fields_ = [("base", ctypes.c_void_p), ("length", ctypes.c_size_t)]


def decode_registers(raw):
    if len(raw) != ctypes.sizeof(Arm64Registers):
        raise CaptureError("NT_PRSTATUS is not an ARM64 user_pt_regs record")
    regs = Arm64Registers.from_buffer_copy(raw)
    return {"pc": regs.pc, "sp": regs.sp, "x29": regs.x[29], "x30": regs.x[30]}


class LinuxTracer:
    def __init__(self, pid):
        self.pid = pid
        self.libc = ctypes.CDLL(None, use_errno=True)
        self.libc.ptrace.restype = ctypes.c_long
        self.libc.ptrace.argtypes = [
            ctypes.c_uint, ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p
        ]

    def call(self, request, tid, address=0, data=0):
        ctypes.set_errno(0)
        result = self.libc.ptrace(request, tid, address, data)
        if result == -1:
            error = ctypes.get_errno()
            raise OSError(error, os.strerror(error))
        return result

    def seize(self, tid):
        # Zero options: especially no EXITKILL, TRACEEXIT, or clone tracing.
        self.call(PTRACE_SEIZE, tid, 0, 0)

    def interrupt(self, tid):
        self.call(PTRACE_INTERRUPT, tid)

    def wait_stop(self, tid, timeout):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            waited, status = os.waitpid(tid, os.WNOHANG | WAIT_ALL)
            if waited:
                if os.WIFSTOPPED(status):
                    return status
                raise ProcessLookupError(errno.ESRCH, "thread exited during capture")
            time.sleep(0.005)
        raise TimeoutError("thread did not enter ptrace-stop before the deadline")

    def registers(self, tid):
        regs = Arm64Registers()
        vector = Iovec(ctypes.cast(ctypes.pointer(regs), ctypes.c_void_p),
                       ctypes.sizeof(regs))
        self.call(PTRACE_GETREGSET, tid, NT_PRSTATUS,
                  ctypes.cast(ctypes.pointer(vector), ctypes.c_void_p))
        return decode_registers(bytes(regs)[:vector.length])

    def stack(self, sp, count):
        # The thread is stopped and this is a read-only, bounded window.
        fd = os.open(f"/proc/{self.pid}/mem", os.O_RDONLY | os.O_CLOEXEC)
        try:
            return os.pread(fd, count, sp)
        finally:
            os.close(fd)

    def detach(self, tid, stopped, timeout):
        try:
            if stopped is None:
                self.interrupt(tid)
                stopped = self.wait_stop(tid, timeout)
            event = stopped >> 16
            # Linux stores ptrace events above bit 15. Decode its 8-bit signal
            # field explicitly so CPU tests also work on the macOS host.
            delivered = (stopped >> 8) & 0xff
            # Suppress only our synthetic interrupt; preserve a real pending signal.
            resume_signal = 0 if event == PTRACE_EVENT_STOP and delivered == signal.SIGTRAP else delivered
            self.call(PTRACE_DETACH, tid, 0, resume_signal)
        except ProcessLookupError:
            return  # An exited TID cannot remain stopped by us.
        except BaseException as error:
            raise CleanupError(f"detach failed for TID {tid}: {error}") from error


def capture_thread(tracer, tid, stack_bytes, stop_timeout):
    """Always detach after a successful seize, including read/interrupt failures."""
    tracer.seize(tid)
    stopped = None
    try:
        tracer.interrupt(tid)
        stopped = tracer.wait_stop(tid, stop_timeout)
        regs = tracer.registers(tid)
        result = {"tid": tid, "registers": {k: hex(v) for k, v in regs.items()}}
        try:
            stack = tracer.stack(regs["sp"], stack_bytes)
            result["stack"] = {"address": hex(regs["sp"]), "requested_bytes": stack_bytes,
                               "captured_bytes": len(stack), "hex": stack.hex()}
        except OSError as error:
            result["stack_error"] = str(error)
        return result
    finally:
        # A second terminal signal must not interrupt explicit cleanup.
        previous = {}
        for signum in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
            previous[signum] = signal.signal(signum, signal.SIG_IGN)
        try:
            tracer.detach(tid, stopped, stop_timeout)
        finally:
            for signum, handler in previous.items():
                signal.signal(signum, handler)


def read_status(path):
    return dict(line.split(":", 1) for line in path.read_text().splitlines() if ":" in line)


def start_time(proc):
    # The comm field can contain spaces and ')'.
    return (proc / "stat").read_text().rsplit(")", 1)[1].split()[19]


def is_warframe(proc):
    try:
        if (proc / "comm").read_text().strip().lower() == "warframe.x64.exe":
            return True
        words = (proc / "cmdline").read_bytes().split(b"\0")
        return any(word.replace(b"\\", b"/").rsplit(b"/", 1)[-1].lower()
                   == b"warframe.x64.exe" for word in words)
    except (OSError, UnicodeError):
        return False


def choose_pid(pid=None, proc_root=Path("/proc")):
    if pid is not None:
        if pid <= 1 or pid == os.getpid() or not is_warframe(proc_root / str(pid)):
            raise CaptureError("--pid must identify Warframe.x64.exe")
        return pid
    candidates = [int(p.name) for p in proc_root.iterdir()
                  if p.name.isdigit() and is_warframe(p)]
    if len(candidates) != 1:
        raise CaptureError(f"expected one Warframe.x64.exe process, found {candidates}; use --pid")
    return candidates[0]


def select_threads(proc, pid, maximum):
    selected = []
    skipped = []
    for task in sorted((proc / "task").iterdir(), key=lambda p: int(p.name)):
        try:
            name = (task / "comm").read_text().strip()
            status = read_status(task / "status")
        except OSError:
            continue
        tid = int(task.name)
        if tid != pid and not THREAD_NAMES.search(name):
            continue
        if int(status.get("TracerPid", "0")) or status.get("State", "").strip().startswith(("T", "t")):
            skipped.append({"tid": tid, "name": name, "reason": "already traced or stopped"})
        else:
            selected.append((tid, name))
    selected.sort(key=lambda item: (item[0] != pid, item[0]))
    skipped.extend({"tid": tid, "name": name, "reason": "thread limit"}
                   for tid, name in selected[maximum:])
    return selected[:maximum], skipped


def parse_maps(text):
    for line in text.splitlines():
        fields = line.split(None, 5)
        if len(fields) < 5:
            continue
        start, end = (int(part, 16) for part in fields[0].split("-"))
        path = re.sub(r"\\([0-7]{3})", lambda m: chr(int(m[1], 8)),
                      fields[5] if len(fields) == 6 else "")
        yield {"start": start, "end": end, "permissions": fields[1],
               "offset": int(fields[2], 16), "device": fields[3],
               "inode": int(fields[4]), "path": path}


def resolve_mapping(pid, mapping, stat=os.stat):
    """Resolve the mapped inode, never realpath /proc/PID/root into the SSH root."""
    path = mapping["path"]
    if not path.startswith("/"):
        return {"status": "anonymous"}
    deleted = path.endswith(" (deleted)")
    path = path.removesuffix(" (deleted)")
    candidates = []
    if not deleted:
        candidates.append(f"/proc/{pid}/root{path}")
    candidates.append(f"/proc/{pid}/map_files/{mapping['start']:x}-{mapping['end']:x}")
    errors = []
    major, minor = (int(part, 16) for part in mapping["device"].split(":"))
    for candidate in candidates:
        try:
            info = stat(candidate)
            if (info.st_ino != mapping["inode"] or os.major(info.st_dev) != major
                    or os.minor(info.st_dev) != minor):
                errors.append(f"{candidate}: inode/device differs from mapping")
                continue
            return {"status": "resolved", "lookup": candidate, "size": info.st_size,
                    "deleted": deleted}
        except OSError as error:
            errors.append(f"{candidate}: {error}")
    return {"status": "unresolved", "errors": errors, "deleted": deleted}


def capture(pid, stack_bytes, maximum, stop_timeout, emit):
    proc = Path(f"/proc/{pid}")
    identity = start_time(proc)
    status = read_status(proc / "status")
    if int(status.get("TracerPid", "0")):
        raise CaptureError("the process already has a tracer; leave that attachment alone")
    selected, skipped = select_threads(proc, pid, maximum)
    emit({"type": "capture", "pid": pid, "start_time_ticks": identity,
          "time_ns": str(time.time_ns()), "stack_bytes": stack_bytes,
          "selected_threads": len(selected), "skipped_threads": skipped,
          "note": "threads sampled sequentially, not an atomic process snapshot"})
    if not selected:
        raise CaptureError("no eligible main/DXVK/WSI threads")
    with (proc / "maps").open() as source:
        maps_text = source.read(MAX_MAPS_BYTES + 1)
    if len(maps_text) > MAX_MAPS_BYTES:
        raise CaptureError("maps exceeds the bounded capture limit")
    mappings = list(parse_maps(maps_text))
    tracer = LinuxTracer(pid)
    addresses = set()
    failed = 0
    for tid, name in selected:
        if start_time(proc) != identity:
            raise CaptureError("process identity changed before attachment")
        task_status = read_status(proc / "task" / str(tid) / "status")
        if int(task_status.get("Tgid", "0")) != pid:
            raise CaptureError("thread identity changed before attachment")
        try:
            result = capture_thread(tracer, tid, stack_bytes, stop_timeout)
            addresses.update(int(value, 16) for value in result["registers"].values())
            emit({"type": "thread", "name": name, **result})
        except CleanupError:
            raise  # Exit tracer now: kernel detach is the fallback.
        except (OSError, TimeoutError, CaptureError) as error:
            failed += 1
            emit({"type": "thread_error", "tid": tid, "name": name, "error": str(error)})
    for mapping in mappings:
        if MODULE_NAMES.search(mapping["path"]) or any(
                mapping["start"] <= address < mapping["end"] for address in addresses):
            emit({"type": "mapping", **mapping, "namespace_file": resolve_mapping(pid, mapping)})
    emit({"type": "complete", "pid": pid, "failed_threads": failed,
          "time_ns": str(time.time_ns())})
    return 1 if failed else 0


def terminate_tracer(child, grace=0.5):
    """Only the direct, unreaped tracer child is eligible for termination."""
    try:
        os.kill(child, signal.SIGTERM)
    except ProcessLookupError:
        pass
    deadline = time.monotonic() + grace
    while time.monotonic() < deadline:
        waited, _ = os.waitpid(child, os.WNOHANG)
        if waited:
            return
        time.sleep(0.01)
    try:
        os.kill(child, signal.SIGKILL)
    except ProcessLookupError:
        pass
    # Do not wait indefinitely for an uninterruptible kernel task.
    deadline = time.monotonic() + grace
    while time.monotonic() < deadline:
        waited, _ = os.waitpid(child, os.WNOHANG)
        if waited:
            return
        time.sleep(0.01)


def supervise(worker, timeout):
    reader, writer = os.pipe()
    child = os.fork()
    if child == 0:
        os.close(reader)
        def interrupted(_signum, _frame):
            raise CaptureInterrupted()
        for signum in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM, signal.SIGALRM):
            signal.signal(signum, interrupted)
        # An independent deadline also protects against loss of the SSH parent.
        signal.alarm(timeout)
        def emit(record):
            data = (json.dumps(record, sort_keys=True) + "\n").encode()
            while data:
                data = data[os.write(writer, data):]
        code = 1
        try:
            code = worker(emit)
        except (BaseException,) as error:
            try:
                emit({"type": "capture_error", "error": f"{type(error).__name__}: {error}",
                      "hint": "If ptrace is denied, use the game's UID and an already permitted diagnostic policy; no policy was changed."})
            except BaseException:
                pass
        finally:
            os.close(writer)
            os._exit(code)
    os.close(writer)
    def interrupted_parent(_signum, _frame):
        raise CaptureInterrupted()
    previous = {signum: signal.signal(signum, interrupted_parent)
                for signum in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM)}
    reaped = False
    deadline = time.monotonic() + timeout
    try:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("capture watchdog expired; terminating only its tracer child")
            ready, _, _ = select.select([reader], [], [], min(0.1, remaining))
            if ready:
                data = os.read(reader, 65536)
                if data:
                    sys.stdout.buffer.write(data)
                    sys.stdout.buffer.flush()
                else:
                    _, status = os.waitpid(child, 0)
                    reaped = True
                    return os.waitstatus_to_exitcode(status)
    finally:
        os.close(reader)
        try:
            if not reaped:
                for signum in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
                    signal.signal(signum, signal.SIG_IGN)
                terminate_tracer(child)
        finally:
            for signum, handler in previous.items():
                signal.signal(signum, handler)


def bounded_int(minimum, maximum):
    def parse(value):
        number = int(value)
        if not minimum <= number <= maximum:
            raise argparse.ArgumentTypeError(f"must be between {minimum} and {maximum}")
        return number
    return parse


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pid", type=int, help="exact Warframe PID; otherwise require one match")
    parser.add_argument("--stack-bytes", type=bounded_int(64, 4096), default=512)
    parser.add_argument("--max-threads", type=bounded_int(1, 128), default=64)
    parser.add_argument("--timeout", type=bounded_int(2, 60), default=20)
    args = parser.parse_args(argv)
    if sys.platform != "linux" or platform.machine().lower() not in ("aarch64", "arm64"):
        parser.error("capture requires the ARM64 Linux guest; do not run it on the host")
    try:
        pid = choose_pid(args.pid)
        return supervise(lambda emit: capture(pid, args.stack_bytes, args.max_threads, 0.5, emit),
                         args.timeout)
    except (OSError, CaptureError, TimeoutError, KeyboardInterrupt, CaptureInterrupted) as error:
        print(f"guest_hang_capture: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
