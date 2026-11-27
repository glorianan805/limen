#!/usr/bin/env python3
"""Content keys and pass records for build gates whose inputs didn't change.

A gate that only reads its inputs gives the same answer for the same bytes.
`digest` names those bytes exactly (every file's content, mode and link
target, plus any extra text such as an image ID); `passed`/`record` keep one
small pass record per key under `build/runtime/gate-cache/`. Release builds
(`LIMEN_RELEASE_BUILD=1`) and `LIMEN_GATE_CACHE=0` never reuse a record.
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
STORE = ROOT / "build/runtime/gate-cache"


def _file(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def tree_digest(paths, texts=()) -> str:
    """Hash names, types, modes, link targets and contents in a fixed order."""
    entries, files = [], []
    for index, top in enumerate(paths):
        top = Path(top)
        info = top.lstat()  # A missing input is an error, never an empty key.
        if stat.S_ISDIR(info.st_mode) and not stat.S_ISLNK(info.st_mode):
            for directory, names, leaves in os.walk(top):
                names.sort()
                base = Path(directory)
                for name in sorted(names + leaves):
                    files.append((index, base / name, (base / name).relative_to(top).as_posix()))
        else:
            files.append((index, top, ""))

    def describe(item):
        index, path, relative = item
        info = path.lstat()
        mode = stat.S_IMODE(info.st_mode)
        if stat.S_ISLNK(info.st_mode):
            return f"{index}\0{relative}\0link\0{os.readlink(path)}"
        if stat.S_ISDIR(info.st_mode):
            return f"{index}\0{relative}\0dir\0{mode:o}"
        if stat.S_ISREG(info.st_mode):
            return f"{index}\0{relative}\0file\0{mode:o}\0{_file(path)}"
        raise SystemExit(f"unsupported gate input type: {path}")

    with ThreadPoolExecutor(max_workers=min(16, os.cpu_count() or 4)) as pool:
        entries = list(pool.map(describe, files))
    digest = hashlib.sha256()
    for text in texts:
        digest.update(b"text\0" + text.encode() + b"\n")
    for entry in entries:
        digest.update(entry.encode("utf-8", "surrogateescape") + b"\n")
    return digest.hexdigest()


# Paths that cannot reach the guest runtime or its package: the Mac app and
# its helpers, documents, tests, and the two later build steps. Everything
# else (guest files, the runtime builder, shared crates the guest agent links,
# patches, configuration, other tools) counts as a runtime input, so an
# app-only rebuild is refused rather than shipping a stale runtime.
HOST_ONLY = (
    "crates/limen-app/", "crates/limen-vmm/", "crates/limen-xpc/", "crates/limen-cli/",
    "crates/limen-renderer/", "crates/limen-render-sandbox/", "crates/limen-host-tools/",
    "docs/", "tools/tests/", "scripts/build-macos-app", "scripts/build-runtime-package",
    "tools/build_cache.py", "tools/macos_distribution.py",
    "ROADMAP.md", "README.md", "AGENTS.md", "PLAN.md",
)


def runtime_input_changes(commit: str, root: Path = ROOT) -> list[str]:
    """Paths changed since `commit` (committed or not) that a runtime build reads."""
    def git(*arguments):
        return subprocess.run(["git", "-C", str(root), *arguments], check=True,
                              capture_output=True, text=True).stdout.splitlines()
    changed = set(git("diff", "--name-only", commit, "HEAD", "--"))
    changed |= set(git("diff", "--name-only", "HEAD", "--"))
    # New files count only where builders read: stray notes in the checkout
    # root are not inputs.
    changed |= {path for path in git("ls-files", "--others", "--exclude-standard")
                if path.startswith(("guest/", "scripts/", "tools/", "config/", "patches/", "crates/"))}
    return sorted(path for path in changed if path and not path.startswith(HOST_ONLY))


def reuse_allowed(environ=os.environ) -> bool:
    return environ.get("LIMEN_RELEASE_BUILD", "0") != "1" and environ.get("LIMEN_GATE_CACHE", "1") != "0"


def record_path(gate: str, key: str) -> Path:
    if not gate.replace("-", "").isalnum() or len(key) != 64 or not all(c in "0123456789abcdef" for c in key):
        raise SystemExit("invalid gate name or key")
    return STORE / gate / (key + ".json")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    digest = commands.add_parser("digest")
    digest.add_argument("--text", action="append", default=[])
    digest.add_argument("paths", nargs="*", type=Path)
    for name in ("passed", "record"):
        command = commands.add_parser(name)
        command.add_argument("gate")
        command.add_argument("key")
        if name == "record":
            command.add_argument("--evidence", type=Path)
    reusable = commands.add_parser(
        "runtime-reusable", help="exit 0 if nothing a runtime build reads changed since COMMIT")
    reusable.add_argument("commit")
    args = parser.parse_args()
    if args.command == "runtime-reusable":
        changes = runtime_input_changes(args.commit)
        for path in changes:
            print(path)
        return 1 if changes else 0
    if args.command == "digest":
        print(tree_digest(args.paths, args.text))
        return 0
    path = record_path(args.gate, args.key)
    if args.command == "passed":
        return 0 if reuse_allowed() and path.is_file() else 1
    path.parent.mkdir(parents=True, exist_ok=True)
    record = {"gate": args.gate, "key": args.key, "passed_at": time.strftime("%Y-%m-%dT%H:%M:%S%z")}
    if args.evidence and args.evidence.is_file() and args.evidence.stat().st_size < 4 << 20:
        record["evidence_sha256"] = _file(args.evidence)
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(record, sort_keys=True) + "\n")
    os.replace(temporary, path)
    return 0


if __name__ == "__main__":
    sys.exit(main())
