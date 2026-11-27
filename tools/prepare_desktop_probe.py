"""Clone a stopped seed and install the opt-in labwc probe; never edit the seed."""
from __future__ import annotations

import argparse
from pathlib import Path
import subprocess
import tempfile

from disk_lease import DiskLease
from ext4_image import require_verified_clean

ROOT = Path(__file__).resolve().parents[1]


def require_probe_clean(disk: Path, log: Path) -> None:
    require_verified_clean(disk, log)


def verify_venus_component(component: Path) -> Path:
    component = component.resolve()
    component.relative_to(ROOT / 'build')
    subprocess.run(['shasum', '-a', '256', '-c', 'artifacts.sha256'],
                   cwd=component, check=True, capture_output=True)
    return component


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--labwc-root", type=Path, help="/out from the pinned labwc-build stage")
    parser.add_argument("--venus-root", type=Path, help="explicit developer Venus component to install in the clone")
    parser.add_argument("--zink-root", type=Path, help="explicit desktop-capable Zink component to install in the clone")
    parser.add_argument("--xwayland-frames", action="store_true", help="install the fixed-frame GLX diagnostic (enable with limen.xwayland_frames=1)")
    args = parser.parse_args()
    destination = args.destination.resolve()
    destination.relative_to(ROOT / "build/results")
    if destination.exists():
        raise SystemExit("choose a new destination; existing disks are never replaced")
    destination.parent.mkdir(parents=True, exist_ok=True)
    if args.venus_root:
        args.venus_root = verify_venus_component(args.venus_root)
    # Holding the seed lease prevents cloning a running VM's disk.
    with DiskLease(args.source.resolve()):
        subprocess.run(["cp", "-c", str(args.source.resolve()), str(destination)], check=True)
    debugfs = ROOT / "build/runtime/ext4-tools/dev-bin/debugfs"
    with DiskLease(destination):
        require_probe_clean(destination, destination.with_suffix(".before.log"))
        commands: list[str] = []
        installed: list[tuple[Path, str]] = []

        def write(source: Path, target: str) -> None:
            if any(char.isspace() for char in str(source) + target):
                raise SystemExit("debugfs probe paths must not contain whitespace")
            commands.extend([f"rm {target}", f"write {source} {target}"])
            installed.append((source, target))

        def ensure_directory(target: str) -> None:
            # Do not feed mkdir an existing directory: the native debugfs
            # failure path can leave an unlinked inode and a reused block.
            stat = subprocess.run(
                [str(debugfs), "-R", f"stat {target}", str(destination)],
                capture_output=True, text=True, check=True,
            )
            diagnostic = stat.stdout + stat.stderr
            if "Type: directory" in diagnostic:
                return
            if "File not found" not in diagnostic:
                raise SystemExit(f"cannot create probe directory {target}: {diagnostic}")
            commands.append(f"mkdir {target}")

        zink = args.zink_root.resolve() if args.zink_root else ROOT / "build/runtime/zink-desktop-guest"
        # Hash entries are relative to the installation root, not build.lock.
        subprocess.run(["shasum", "-a", "256", "-c", str(zink / "artifacts.sha256")], cwd=zink / "root", check=True)
        ensure_directory("/opt/limen/zink/lib/aarch64-linux-gnu/gbm")
        for source in sorted((zink / "root").rglob("*")):
            if source.is_file() and not source.is_symlink():
                write(source, "/" + str(source.relative_to(zink / "root")))
        write(zink / "build.lock", "/opt/limen/zink/build.lock")
        write(zink / "artifacts.sha256", "/opt/limen/zink/artifacts.sha256")
        if args.venus_root:
            write(args.venus_root / 'lib/libvulkan_virtio.so',
                  '/usr/lib/aarch64-linux-gnu/libvulkan_virtio.so')
            ensure_directory('/opt/limen/venus-guest')
            write(args.venus_root / 'build.lock', '/opt/limen/venus-guest/build.lock')
            write(args.venus_root / 'artifacts.sha256', '/opt/limen/venus-guest/artifacts.sha256')
        ensure_directory("/opt/limen/desktop-probe")
        layer = ROOT / "build/runtime/desktop-image-layer"
        subprocess.run(["shasum", "-a", "256", "-c", "artifacts.sha256"], cwd=layer, check=True)
        for source in sorted(layer.iterdir()):
            if source.is_file():
                write(source, "/opt/limen/desktop-probe/" + source.name)
        write(ROOT / "guest/runtime/limen-labwc-session", "/usr/local/bin/limen-labwc-session")
        # Old seeds carry the failed-desktop cleanup that leaves root busy.
        # Install the current init in its real directory (/sbin is a symlink).
        write(ROOT / "guest/runtime/limen-runtime-init", "/usr/sbin/limen-runtime-init")
        commands.append("set_inode_field /usr/sbin/limen-runtime-init mode 0100755")
        write(ROOT / "guest/runtime/labwc-autostart", "/etc/xdg/labwc/autostart")
        if args.xwayland_frames:
            for name in ("xwayland-frames.py", "glx-capability-probe.py"):
                write(ROOT / "guest/zink-qualification" / name, "/usr/local/bin/" + name)
        write(ROOT / "guest/runtime/labwc-rc.xml", "/etc/xdg/labwc/rc.xml")
        write(ROOT / "tools/desktop_probe_cpu.py", "/opt/limen/desktop-probe/cpu.py")
        if args.labwc_root:
            root = args.labwc_root.resolve()
            write(root / "usr/bin/labwc", "/usr/bin/labwc")
            commands.append("set_inode_field /usr/bin/labwc mode 0100755")
            for source in sorted((root / "usr/share/doc/labwc/limen-build").iterdir()):
                if source.is_file():
                    write(source, "/usr/share/doc/labwc/limen-build/" + source.name)
        commands.extend(["set_inode_field /usr/local/bin/limen-labwc-session mode 0100755", "set_inode_field /etc/xdg/labwc/autostart mode 0100755"])
        command_file = destination.with_suffix(".debugfs.commands")
        command_file.write_text("\n".join(commands) + "\n")
        with destination.with_suffix(".debugfs.log").open("w") as log:
            subprocess.run([str(debugfs), "-w", "-f", str(command_file), str(destination)], stdout=log, stderr=subprocess.STDOUT, check=True)
        # debugfs can exit zero after a failed command. Verify file contents,
        # rather than allowing a filesystem check to hide packaging mistakes.
        with tempfile.TemporaryDirectory(prefix="limen-desktop-probe-") as temporary:
            dumped = Path(temporary) / "file"
            for source, target in installed:
                dumped.unlink(missing_ok=True)
                subprocess.run([str(debugfs), "-R", f"dump {target} {dumped}", str(destination)], capture_output=True, check=True)
                if not dumped.exists() or dumped.read_bytes() != source.read_bytes():
                    raise SystemExit(f"guest file verification failed: {target}")
        require_probe_clean(destination, destination.with_suffix(".after.log"))


if __name__ == "__main__":
    main()
