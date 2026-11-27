#!/usr/bin/env python3
"""Boot Limen's ARM64 Linux runtime into its interactive desktop."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
TOOLS = Path(__file__).resolve().parent
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from disk_lease import DiskLease, DiskLeaseError  # noqa: E402
from ext4_image import (  # noqa: E402
    DEFAULT_E2FSCK,
    Ext4ImageError,
    discard_fresh_state,
    finish_vm_session,
    repair_after_known_offline_mutation,
    require_verified_clean,
)
from process_control import spawn_with_disk_lease, wait_for_interactive_shutdown  # noqa: E402
from vmm_host import ensure_adhoc_signed  # noqa: E402
from graphics_backends import configure_host_vulkan_environment  # noqa: E402
CACHE = ROOT / "build"
E2FS = Path("/opt/homebrew/opt/e2fsprogs/sbin")
DEBUGFS = E2FS / "debugfs"
RESIZE2FS = E2FS / "resize2fs"

SOURCE_DISK = CACHE / "guest/runtime-root.ext4"
STATE_DIR = CACHE / "linux-shell"
DEFAULT_DISK = STATE_DIR / "runtime.ext4"
DISK_METADATA = STATE_DIR / "state.json"
KERNEL = CACHE / "boot/linux-6.18.52-4k/Image"
INITRD = CACHE / "boot/alpine-3.24.2/initramfs-limen"
VMM = ROOT / "target/release/limen-vmm"
RENDERER = CACHE / "upstream/virglrenderer/build-limen"
RENDER_SERVER = RENDERER / "server/virgl_render_server"
VIRGL_LIB = RENDERER / "src"
MOLTENVK = CACHE / "runtime/moltenvk/libMoltenVK.dylib"
ANGLE_LIB = CACHE / "runtime/angle/lib"
EPOXY_LIB = CACHE / "runtime/epoxy-angle/lib"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Boot the persistent Limen ARM64 Linux runtime into its desktop."
    )
    parser.add_argument("--fresh", action="store_true", help="recreate the persistent Linux disk")
    parser.add_argument(
        "--copy",
        type=Path,
        action="append",
        default=[],
        metavar="FILE",
        help="copy a host file into /home/limen/Shared before boot (repeatable)",
    )
    parser.add_argument("--memory-mib", type=int, default=8192)
    parser.add_argument("--cpus", type=int, default=4)
    parser.add_argument("--disk-size-gb", type=int, default=64)
    parser.add_argument("--drawable-count", type=int, choices=(2, 3), default=3)
    parser.add_argument(
        "--no-browser",
        action="store_true",
        help="do not automatically launch Firefox in the Linux session",
    )
    return parser.parse_args()


def fail(message: str) -> "NoReturn":
    raise SystemExit(message)


def debugfs_quote(value: str) -> str:
    if "\n" in value or "\x00" in value:
        fail(f"unsupported path: {value!r}")
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def ensure_artifacts() -> None:
    required = [
        SOURCE_DISK,
        KERNEL,
        INITRD,
        VMM,
        RENDER_SERVER,
        VIRGL_LIB / "libvirglrenderer.1.dylib",
        MOLTENVK,
        ANGLE_LIB / "libEGL.dylib",
        ANGLE_LIB / "libGLESv2.dylib",
        EPOXY_LIB / "libepoxy.0.dylib",
        DEBUGFS,
        RESIZE2FS,
        DEFAULT_E2FSCK,
    ]
    missing = [str(path) for path in required if not path.exists()]
    if missing:
        fail(
            "Missing prepared Limen artifacts:\n  "
            + "\n  ".join(missing)
            + "\nRun: scripts/prepare-proton-validation --build-runtime"
        )

    for guest_path in ("/usr/bin/xterm", "/usr/local/bin/proton-run"):
        result = subprocess.run(
            [str(DEBUGFS), "-R", f"stat {guest_path}", str(SOURCE_DISK)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        if result.returncode != 0:
            fail(
                f"The base runtime does not contain {guest_path}. Rebuild it with:\n"
                "  scripts/prepare-proton-validation --build-runtime"
            )

    init = subprocess.run(
        [str(DEBUGFS), "-R", "cat /sbin/limen-runtime-init", str(SOURCE_DISK)],
        capture_output=True,
        text=True,
        check=False,
    )
    if init.returncode != 0 or "limen.linux_shell=1" not in init.stdout:
        fail(
            "The base runtime predates interactive Linux mode. Rebuild it with:\n"
            "  scripts/prepare-proton-validation --build-runtime"
        )


def base_runtime_identity() -> dict[str, int | str]:
    stat = SOURCE_DISK.stat()
    return {"path": str(SOURCE_DISK), "size": stat.st_size, "mtime_ns": stat.st_mtime_ns}


def record_base_runtime() -> None:
    DISK_METADATA.write_text(
        json.dumps({"base_runtime": base_runtime_identity()}, indent=2, sort_keys=True)
        + "\n"
    )


def warn_if_stale() -> None:
    """Say so when the machine predates the runtime that was built for it.

    The persistent disk is the player's machine, so a rebuilt runtime must not
    silently discard it. Without this the launcher booted the old userspace and
    looked like the rebuild had changed nothing.
    """

    if not DISK_METADATA.exists():
        recorded = None
    else:
        recorded = json.loads(DISK_METADATA.read_text()).get("base_runtime")
    if recorded == base_runtime_identity():
        return
    print(
        "Note: the Limen runtime was rebuilt since this Linux disk was "
        "created, so this session runs the older userspace.\n"
        "      Keep it to preserve everything installed inside, or run "
        "`scripts/run-linux --fresh` to rebuild the disk from the current "
        "runtime. --fresh discards everything on it.",
        file=sys.stderr,
        flush=True,
    )


def create_disk(path: Path, size_gb: int, disk_lease: DiskLease) -> None:
    disk_lease.assert_owns(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists():
        path.unlink()
    subprocess.run(["cp", "-c", str(SOURCE_DISK), str(path)], check=True)
    target = size_gb * 1024**3
    if target < SOURCE_DISK.stat().st_size:
        fail("--disk-size-gb is smaller than the base runtime image")
    if target > path.stat().st_size:
        subprocess.run(["truncate", "-s", str(target), str(path)], check=True)
        subprocess.run(
            [str(RESIZE2FS), "-f", str(path)],
            check=True,
            stdout=subprocess.DEVNULL,
        )
    repair_after_known_offline_mutation(
        path,
        STATE_DIR / "recovery",
        "disk-create-pre-repair",
        lease=disk_lease,
    )


def copy_files(path: Path, files: list[Path], disk_lease: DiskLease) -> None:
    if not files:
        return
    disk_lease.assert_owns(path)
    with tempfile.NamedTemporaryFile("w", delete=False, prefix="limen-linux-", suffix=".cmd") as out:
        command_file = Path(out.name)
        out.write("mkdir /home/limen/Shared\n")
        for source_arg in files:
            source = source_arg.expanduser().resolve()
            if not source.is_file():
                fail(f"--copy currently accepts regular files only: {source}")
            destination = f"/home/limen/Shared/{source.name}"
            out.write(f"rm {debugfs_quote(destination)}\n")
            out.write(
                f"write {debugfs_quote(str(source))} {debugfs_quote(destination)}\n"
            )
    try:
        result = subprocess.run(
            [str(DEBUGFS), "-w", "-f", str(command_file), str(path)],
            capture_output=True,
            text=True,
            check=False,
        )
        if "Allocated inode:" not in result.stdout:
            fail("Could not copy file into Linux disk:\n" + result.stdout + result.stderr)
    finally:
        command_file.unlink(missing_ok=True)

    repair_after_known_offline_mutation(
        path,
        STATE_DIR / "recovery",
        "host-copy-pre-repair",
        lease=disk_lease,
    )


def boot(path: Path, args: argparse.Namespace, disk_lease: DiskLease) -> int:
    ensure_adhoc_signed(VMM, ROOT / "config/limen-vmm.entitlements")
    env = dict(os.environ)
    env['LIMEN_DESKTOP_CONTEXT_NAMES'] = 'Xorg'
    env["VIRGL_VULKAN_LIBRARY"] = str(MOLTENVK)
    env["RENDER_SERVER_EXEC_PATH"] = str(RENDER_SERVER)
    env["DYLD_LIBRARY_PATH"] = ":".join(
        [
            str(ANGLE_LIB),
            str(EPOXY_LIB),
            str(CACHE / "runtime/moltenvk"),
            str(VIRGL_LIB),
            "/opt/homebrew/opt/libslirp/lib",
            "/opt/homebrew/opt/glib/lib",
            "/opt/homebrew/opt/gettext/lib",
            "/opt/homebrew/opt/pcre2/lib",
        ]
    )
    env["LIMEN_MAX_DRAWABLES"] = str(args.drawable_count)
    configure_host_vulkan_environment(env, ROOT, "moltenvk")
    command_line = (
        "console=ttyAMA0 loglevel=3 root=/dev/vda rootfstype=ext4 rw "
        "init=/sbin/limen-runtime-init arm64.nosve arm64.nosme "
        "limen.linux_shell=1 limen.internet=1 "
        "limen.control=1 limen.runtime_control=1"
    )
    if not args.no_browser:
        command_line += " limen.linux_browser=1"

    command = [
        str(VMM),
        "hvf-boot",
        "--kernel",
        str(KERNEL),
        "--initrd",
        str(INITRD),
        "--disk",
        str(path),
        "--gpu",
        "--graphics",
        "--display",
        "--input",
        "--internet",
        "--control",
        "--keep-control-session",
        "--cpus",
        str(args.cpus),
        "--memory-mib",
        str(args.memory_mib),
        "--command-line",
        command_line,
        "--success-marker",
        "LIMEN_RUNTIME_COMPLETE",
        "--wait-for-poweroff",
    ]

    print(f"Booting persistent Limen Linux disk: {path}", flush=True)
    print("Use the desktop power menu to shut the guest down cleanly.", flush=True)
    print("Host-copied files are under /home/limen/Shared.", flush=True)
    print("Windows programs can be started with: proton-run /home/limen/Shared/foo.exe", flush=True)
    print("Internet/NAT: libslirp (guest 10.0.2.15, gateway 10.0.2.2, DNS 10.0.2.3)", flush=True)
    print("Browser: firefox-esr", flush=True)
    process = spawn_with_disk_lease(command, disk_lease, env=env)
    return wait_for_interactive_shutdown(process)


def main() -> int:
    args = parse_args()
    if args.memory_mib < 1024:
        fail("--memory-mib must be at least 1024")
    if not 1 <= args.cpus <= 64:
        fail("--cpus must be between 1 and 64")
    if args.disk_size_gb < 8:
        fail("--disk-size-gb must be at least 8")

    ensure_artifacts()
    try:
        with DiskLease(DEFAULT_DISK) as disk_lease:
            if args.fresh:
                discard_fresh_state(disk_lease, STATE_DIR)
            else:
                disk_lease.ensure_reusable()

            if not DEFAULT_DISK.exists():
                print(
                    f"Creating persistent {args.disk_size_gb} GiB sparse Linux disk...",
                    flush=True,
                )
                create_disk(DEFAULT_DISK, args.disk_size_gb, disk_lease)
                record_base_runtime()
            else:
                require_verified_clean(
                    DEFAULT_DISK,
                    STATE_DIR / "preflight-fsck.log",
                    description="Linux disk",
                )
                warn_if_stale()

            copy_files(DEFAULT_DISK, args.copy, disk_lease)
            require_verified_clean(
                DEFAULT_DISK,
                STATE_DIR / "prelaunch-fsck.log",
                description="Linux disk",
            )
            disk_lease.begin_session("persistent Linux VM session active")
            status = boot(DEFAULT_DISK, args, disk_lease)
            return finish_vm_session(
                disk_lease,
                DEFAULT_DISK,
                status,
                STATE_DIR / "fsck.log",
            )
    except (DiskLeaseError, Ext4ImageError) as error:
        fail(str(error))


if __name__ == "__main__":
    raise SystemExit(main())
