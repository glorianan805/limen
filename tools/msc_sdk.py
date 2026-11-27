#!/usr/bin/env python3
"""Install or verify the pinned Metal Shader Converter SDK, without sudo."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import platform
import shutil
import stat
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "config/metal-shader-converter.json"


class SDKError(RuntimeError):
    pass


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(chunk)
    return result.hexdigest()


def pin():
    data = json.loads(MANIFEST.read_text())
    if data["schema_version"] != 1:
        raise SDKError("unsupported SDK pin schema")
    for name in data["files"]:
        path = PurePosixPath(name)
        if path.is_absolute() or ".." in path.parts or str(path) != name:
            raise SDKError(f"invalid pinned relative path: {name}")
    return data


def stable_path():
    return ROOT / pin()["stable_path"]


def run(command, env=None):
    result = subprocess.run(command, capture_output=True, text=True, timeout=30, env=env)
    if result.returncode:
        raise SDKError(f"{command[0]} failed ({result.returncode}): "
                       f"{result.stdout}{result.stderr}".strip())
    return {"command": command, "stdout": result.stdout, "stderr": result.stderr}


def verify(directory):
    directory = Path(directory).absolute()
    if directory.is_symlink() or not directory.is_dir():
        raise SDKError(f"SDK must be an existing directory, not a symlink: {directory}")
    directory = directory.resolve()
    expected = pin()
    found = set()
    for path in directory.rglob("*"):
        mode = path.lstat().st_mode
        if stat.S_ISLNK(mode) or not (stat.S_ISDIR(mode) or stat.S_ISREG(mode)):
            raise SDKError(f"SDK contains a symlink or special file: {path}")
        if stat.S_ISREG(mode):
            found.add(path.relative_to(directory).as_posix())
    names = set(expected["files"])
    if found != names:
        raise SDKError(f"SDK file set mismatch: missing={sorted(names - found)}, "
                       f"unexpected={sorted(found - names)}")
    for name, identity in expected["files"].items():
        path = directory / name
        if path.stat().st_size != identity["size"] or digest(path) != identity["sha256"]:
            raise SDKError(f"SDK checksum mismatch: {name}")
        if bool(path.stat().st_mode & 0o111) != identity["executable"]:
            raise SDKError(f"SDK executable-mode mismatch: {name}")
    if sys.platform != "darwin" or platform.machine() != "arm64":
        raise SDKError("SDK qualification requires native ARM64 Python on macOS; Rosetta is not used")
    checks = []
    for name in ("lib/libmetalirconverter.dylib", "bin/metal-shaderconverter"):
        path = str(directory / name)
        checks.append(run(["/usr/bin/codesign", "--verify", "--strict",
                           "--all-architectures", "-R", "=anchor apple", path]))
        arch = run(["/usr/bin/lipo", "-archs", path])
        if set(arch["stdout"].split()) != {"arm64", "x86_64"}:
            raise SDKError(f"SDK architecture mismatch: {name}")
        checks.append(arch)
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("DYLD_", "VK_", "LIMEN_"))}
    executable = str(directory / "bin/metal-shaderconverter")
    # arch is a protected Apple executable; set the child's loader trace with
    # its -e option rather than relying on an inherited DYLD variable.
    version = run(["/usr/bin/arch", "-arm64", "-e", "DYLD_PRINT_LIBRARIES=1",
                   executable, "--version"], env=env)
    if not any(line.startswith("dyld[") and line.endswith("> " + executable)
               for line in version["stderr"].splitlines()):
        raise SDKError("SDK CLI was not observed in the dynamic-loader trace")
    if f"metal-irconverter version: {expected['cli_version']}" not in version["stdout"].splitlines():
        raise SDKError("SDK CLI version does not match the approved pin")
    checks.append(version)
    return {"verified": True, "sdk": str(directory), "release": expected["release"],
            "cli_version": expected["cli_version"], "files": len(names),
            "bytes": sum(item["size"] for item in expected["files"].values()),
            "manifest_sha256": digest(MANIFEST), "checks": checks}


def install(source, destination=None):
    # Source validation precedes the existing-destination check: a wrong input
    # must not be silently accepted just because a good pin is already present.
    verify(source)
    destination = Path(destination) if destination is not None else stable_path()
    destination = destination.absolute()
    if destination.parent.resolve() != destination.parent:
        raise SDKError(f"SDK destination parent must not contain symlinks: {destination.parent}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    lock = destination.parent / ("." + destination.name + ".lock")
    # Serialize cooperating installers, then recheck rather than replacing an
    # existing SDK. No refresh, repair, thinning or signing operation is provided.
    with lock.open("a") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        if destination.exists() or destination.is_symlink():
            report = verify(destination)
            report["action"] = "verified-existing"
            return report
        temporary = Path(tempfile.mkdtemp(prefix="." + destination.name + ".",
                                          dir=destination.parent))
        try:
            run(["/usr/bin/ditto", "--rsrc", "--extattr", str(Path(source).resolve()),
                 str(temporary)])
            verify(temporary)
            if destination.exists() or destination.is_symlink():
                raise SDKError(f"SDK destination appeared during copy: {destination}")
            temporary.rename(destination)
            temporary = None
            report = verify(destination)
            report["action"] = "installed"
            return report
        finally:
            if temporary is not None:
                shutil.rmtree(temporary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("install", help="copy a verified normalized SDK to its stable pin").add_argument(
        "--source", required=True, type=Path)
    for name in ("verify", "path"):
        command = commands.add_parser(name, help="verify the stable or caller-supplied SDK")
        command.add_argument("--sdk", default="pinned",
                             help="'pinned' or an explicit normalized SDK directory")
    args = parser.parse_args()
    try:
        if args.command == "install":
            report = install(args.source)
        else:
            report = verify(stable_path() if args.sdk == "pinned" else Path(args.sdk))
        if args.command == "path":
            print(report["sdk"])
        else:
            print(json.dumps(report, indent=2))
    except (SDKError, OSError, ValueError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"MSC SDK: {error}\nSee docs/BUILDING.md#metal-shader-converter-sdk.\n")


if __name__ == "__main__":
    main()
