#!/usr/bin/env python3
"""Put a runtime package's seed file index into an app bundle.

The index (`limen-seed-index`, see crates/limen-app/src/seed_index.rs) lets an
installed app update its runtime in place without unpacking the seed image.
It depends only on the seed, so it is made once per seed archive and kept
under `build/runtime/seed-index/<seed sha256>.json.zst`; later app builds for
the same runtime copy it.

Making it needs the unpacked image for about half a minute (a sparse file of
the seed's used size). Nothing is trusted from the cache: a kept index must
decompress, parse and name this package's seed, or it is made again.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

SEED_MEMBER = "guest-seed/runtime-root.ext4.tar.zst"
IMAGE_MEMBER = "runtime-root.ext4"
MAX_MANIFEST_BYTES = 1024 * 1024


class IndexError_(ValueError):
    pass


def seed_sha256(package: Path, zstd: str) -> str:
    """The seed archive hash from the package's manifest, its first member."""
    reader = subprocess.Popen([zstd, "-qdc", "--", str(package)], stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL)
    try:
        with tarfile.open(fileobj=reader.stdout, mode="r|") as archive:
            member = archive.next()
            if member is None or member.name != "manifest.json" or not member.isfile() \
                    or member.size > MAX_MANIFEST_BYTES:
                raise IndexError_("runtime package doesn't start with its manifest")
            manifest = json.loads(archive.extractfile(member).read())
    finally:
        reader.stdout.close()
        reader.kill()
        reader.wait()
    digest = manifest["files"]["guest_seed"]["sha256"]
    if len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
        raise IndexError_("runtime manifest has no seed hash")
    return digest


def names_seed(index: Path, digest: str, zstd: str) -> bool:
    """True if `index` is a readable index for the seed with this hash."""
    try:
        text = subprocess.run([zstd, "-qdc", "--", str(index)], check=True, capture_output=True).stdout
        value = json.loads(text)
        return (value.get("format_version") == 1 and value.get("seed_archive_sha256") == digest
                and isinstance(value.get("entries"), list) and bool(value["entries"]))
    except (OSError, ValueError, subprocess.SubprocessError):
        return False


def make(package: Path, digest: str, output: Path, *, tool: Path, zstd: str, debugfs: Path, e2fsck: Path) -> None:
    with tempfile.TemporaryDirectory(prefix=".seed-index-", dir=output.parent) as temporary:
        work = Path(temporary)
        seed = work / "seed.tar.zst"
        # The seed archive out of the package, hashed as it is written.
        reader = subprocess.Popen([zstd, "-qdc", "--", str(package)], stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL)
        found = hashlib.sha256()
        try:
            with tarfile.open(fileobj=reader.stdout, mode="r|") as archive:
                for member in archive:
                    if member.name != SEED_MEMBER:
                        continue
                    with archive.extractfile(member) as source, seed.open("wb") as target:
                        while chunk := source.read(4 * 1024 * 1024):
                            found.update(chunk)
                            target.write(chunk)
                    break
        finally:
            reader.stdout.close()
            reader.kill()
            reader.wait()
        if found.hexdigest() != digest:
            raise IndexError_("the package's seed doesn't match its manifest")
        # The image as a sparse file: its zero blocks become holes.
        image = work / IMAGE_MEMBER
        unpack = subprocess.Popen([zstd, "-qdc", "--", str(seed)], stdout=subprocess.PIPE)
        member = subprocess.Popen(["/usr/bin/tar", "-xOf", "-", IMAGE_MEMBER], stdin=unpack.stdout,
                                  stdout=subprocess.PIPE)
        unpack.stdout.close()
        write = subprocess.run(["/bin/dd", "of=" + str(image), "conv=sparse", "bs=1m"], stdin=member.stdout,
                               capture_output=True)
        member.stdout.close()
        if write.returncode or member.wait() or unpack.wait():
            raise IndexError_("could not unpack the seed image")
        # The tool finds zstd beside its own executable, as the app does.
        tools = work / "tool"
        tools.mkdir()
        shutil.copy2(tool, tools / tool.name)
        os.symlink(zstd, tools / "zstd")
        made = work / "index.json.zst"
        subprocess.run([str(tools / tool.name), "--image", str(image), "--seed-archive", str(seed),
                        "--debugfs", str(debugfs), "--e2fsck", str(e2fsck), "--output", str(made)], check=True)
        if not names_seed(made, digest, zstd):
            raise IndexError_("the new seed index doesn't describe this seed")
        os.replace(made, output)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--tool", type=Path, required=True, help="built limen-seed-index")
    parser.add_argument("--zstd", required=True)
    parser.add_argument("--debugfs", type=Path, required=True)
    parser.add_argument("--e2fsck", type=Path, required=True)
    parser.add_argument("--cache", type=Path,
                        default=Path(__file__).resolve().parents[1] / "build/runtime/seed-index")
    args = parser.parse_args()
    try:
        digest = seed_sha256(args.package, args.zstd)
        args.cache.mkdir(parents=True, exist_ok=True)
        kept = args.cache / (digest + ".json.zst")
        if names_seed(kept, digest, args.zstd):
            print(f"seed index: reused for seed {digest[:12]}")
        else:
            make(args.package, digest, kept, tool=args.tool, zstd=args.zstd, debugfs=args.debugfs,
                 e2fsck=args.e2fsck)
            print(f"seed index: made for seed {digest[:12]}")
        args.output.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(kept, args.output)
        return 0
    except (IndexError_, OSError, KeyError, ValueError, tarfile.TarError, subprocess.SubprocessError) as error:
        print(f"seed index: {type(error).__name__}: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
