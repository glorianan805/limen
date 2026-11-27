#!/usr/bin/env python3
"""Rebuild Wine's three compiled data-directory users for the packaged prefix.

Compiler prefix maps cannot rewrite INSTALL_DATADIR string literals. Override
datadir for compilation only; the upstream install destinations stay intact.
Always invalidate these twelve generated objects because make doesn't track
command-line variable changes. No upstream source or existing player disk is
edited. Run after Proton's normal redist and before output locks are written.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import stat
import tempfile

MODULES = (("appwiz.cpl", "addons"), ("mscoree", "metahost"), ("mshtml", "nsembed"))
ABIS = ("arm64ec", "aarch64", "i386", "x86_64")


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def replace_payload(source, target):
    """Replace redist's read-only DLL without leaving a partial staged file."""
    mode = stat.S_IMODE(target.stat().st_mode)
    fd, name = tempfile.mkstemp(prefix='.' + target.name + '.', dir=target.parent)
    os.close(fd)
    temporary = Path(name)
    try:
        shutil.copyfile(source, temporary)
        temporary.chmod(mode)
        os.replace(temporary, target)
    finally:
        temporary.unlink(missing_ok=True)


def normalize_lock(output):
    """Keep frozen hashes checkable after relocation, without builder paths."""
    output = output.resolve()
    lock = output / "artifacts.lock"
    records = {}
    for line in lock.read_text().splitlines():
        match = re.fullmatch(r"([a-f0-9]{64})  (.+)", line)
        if not match:
            raise ValueError("invalid Proton artifact lock record")
        relative = Path(match[2])
        if relative.is_absolute():
            relative = relative.relative_to(output)
        if not relative.parts or ".." in relative.parts:
            raise ValueError("Proton artifact escapes its output")
        target = output / relative
        if target.is_symlink() or not target.is_file() or sha(target) != match[1]:
            raise ValueError("Proton artifact differs from its frozen hash")
        records[relative.as_posix()] = match[1]
    lock.write_text("".join(digest + "  " + name + "\n" for name, digest in sorted(records.items())))


def rebuild(build, output, image, jobs, epoch):
    obj = build / "obj-wine-aarch64"
    if not (obj / "Makefile").is_file():
        raise ValueError("Wine must be configured and built first")
    for module, unit in MODULES:
        for abi in ABIS:
            path = obj / "dlls" / module / (abi + "-windows") / (unit + ".o")
            if path.is_symlink() or not path.is_file():
                raise ValueError("missing expected generated Wine object: " + str(path))
            path.unlink()
    user = [] if "ROOTLESS_CONTAINER := 1" in (build / "Makefile").read_text() else ["--user", f"{os.getuid()}:{os.getgid()}"]
    subprocess.run(["docker", "run", "--rm", "--platform", "linux/arm64", *user,
                    "--volume", f"{build}:/build/proton", "--workdir", "/build/proton/obj-wine-aarch64",
                    "--env", "CCACHE_DISABLE=1", "--env", "HOME=/build/proton/container-home",
                    "--env", f"SOURCE_DATE_EPOCH={epoch}", image,
                    "make", f"-j{jobs}", "datadir=/opt/limen/proton/files/share",
                    *[f"dlls/{module}/all" for module, _ in MODULES]], check=True)
    records = []
    for module, _ in MODULES:
        filename = module if module.endswith(".cpl") else module + ".dll"
        for abi in ("aarch64", "i386", "x86_64"):
            relative = Path("files/lib/wine") / (abi + "-windows") / filename
            target = output / relative
            original = sha(target)
            source = obj / "dlls" / module / (abi + "-windows") / filename
            payload = source.read_bytes()
            if "/opt/limen/proton/files/share".encode("utf-16le") not in payload:
                raise ValueError("rebuilt DLL lacks the packaged data location")
            if any(str(build).encode(codec) in payload for codec in ("utf8", "utf-16le")):
                raise ValueError("rebuilt DLL still contains its private build location")
            replacements = [p for p in output.rglob(filename)
                            if not p.is_symlink() and p.is_file() and sha(p) == original]
            for path in replacements:
                replace_payload(source, path)
            records.append({"path": relative.as_posix(), "sha256": sha(target)})
    record = {"datadir": "/opt/limen/proton/files/share", "files": records,
              "recipe_sha256": sha(Path(__file__)), "source_date_epoch": epoch}
    (output / "portable-data.json").write_text(json.dumps(record, indent=2) + "\n")
    # Extend the existing narrow bridge/translator lock with every rebuilt DLL.
    lock = output / "artifacts.lock"
    if lock.exists():
        lines = lock.read_text().splitlines()
        changed = {name for row in records for name in (row["path"], str(output / row["path"]))}
        lines = [line for line in lines if line.split("  ", 1)[-1] not in changed]
        lines += [row["sha256"] + "  " + str(output / row["path"]) for row in records]
        lock.write_text("\n".join(lines) + "\n")
        normalize_lock(output)
    return record


def verify(output, epoch):
    record = json.loads((output / "portable-data.json").read_text())
    if (record["recipe_sha256"] != sha(Path(__file__))
            or record["datadir"] != "/opt/limen/proton/files/share"
            or record["source_date_epoch"] != epoch
            or len(record["files"]) != 9
            or any(sha(output / row["path"]) != row["sha256"] for row in record["files"])):
        raise ValueError("portable Wine data recipe/output differs")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--image")
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--verify", action="store_true")
    parser.add_argument("--normalize-lock", action="store_true")
    parser.add_argument("--source-date-epoch", required=True, type=int)
    args = parser.parse_args()
    if args.normalize_lock:
        normalize_lock(args.output)
    elif args.verify:
        verify(args.output, args.source_date_epoch)
    else:
        if not args.build or not args.image:
            parser.error("--build and --image are required to rebuild")
        rebuild(args.build.resolve(), args.output.resolve(), args.image, args.jobs, args.source_date_epoch)
