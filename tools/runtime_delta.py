#!/usr/bin/env python3
"""Build optional, hash-bound range patches from immutable runtime packages.

The app needs only its existing ARM64 zstd tool. The target must use the
canonical seed compression policy; every patch is decoded and checked here.
No machine/user disk is read. Large intermediates live in the caller's output
directory and disappear on success or failure.
"""
from __future__ import annotations
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

try:
    from tools import runtime_release_gate as gate, runtime_seed
except ImportError:
    import runtime_release_gate as gate
    import runtime_seed

SEGMENT = 1024**3
BUFFER = 1024**2
MARGIN = 512 * 1024**2


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def unpack(package: Path, target: Path) -> dict:
    inspected = gate.inspect_package(package)
    target.mkdir()
    with gate.stream_tar_zst(package) as archive:
        for member in archive:
            path = target / member.name
            path.parent.mkdir(parents=True, exist_ok=True)
            with archive.extractfile(member) as source, path.open("xb") as destination:
                shutil.copyfileobj(source, destination, BUFFER)
    return inspected


def sparse_copy(source, destination, limit):
    zero = bytes(BUFFER)
    total = nonzero = 0
    digest = hashlib.sha256()
    while total < limit:
        data = source.read(min(BUFFER, limit - total))
        if not data:
            raise ValueError("truncated seed/range")
        digest.update(data)
        total += len(data)
        if data == zero[:len(data)]:
            if destination:
                destination.seek(len(data), 1)
        else:
            nonzero += len(data)
            if destination:
                destination.write(data)
    if destination:
        destination.truncate(destination.tell())
    return digest.hexdigest(), nonzero


def raw_seed(archive: Path, output: Path | None) -> tuple[int, str, int]:
    seen = False
    with gate.stream_tar_zst(archive) as tar:
        for member in tar:
            if seen or member.name != "runtime-root.ext4" or not member.isfile() or not 0 < member.size <= 128 * 1024**3:
                raise ValueError("invalid seed member")
            seen = True
            with tar.extractfile(member) as source:
                if output:
                    with output.open("xb") as destination:
                        digest, nonzero = sparse_copy(source, destination, member.size)
                else:
                    digest, nonzero = sparse_copy(source, None, member.size)
            size = member.size
    if not seen:
        raise ValueError("missing seed image")
    return size, digest, nonzero


def make(previous: Path, package: Path, output: Path, *, seed: Path | None = None,
         segment_size: int = SEGMENT, url: str | None = None) -> dict:
    if output.exists() or not 0 < segment_size <= SEGMENT:
        raise ValueError("need a fresh output and a bounded range size")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".delta-build-", dir=output.parent) as temporary:
        work = Path(temporary)
        old = unpack(previous, work / "old")
        new = unpack(package, work / "target")
        before = work / "old/guest-seed/runtime-root.ext4.tar.zst"
        after = work / "target/guest-seed/runtime-root.ext4.tar.zst"
        old_raw = work / "old.ext4"
        new_raw = seed or work / "new.ext4"
        old_size, _, old_sparse = raw_seed(before, old_raw)
        new_size, new_hash, new_sparse = raw_seed(after, None if seed else new_raw)
        if old_size != new_size or old_size % 512 or old_size > segment_size * 128:
            raise ValueError("delta requires equal sector-aligned image capacities, at most 128 ranges")
        if seed and (seed.is_symlink() or sha(seed) != new_hash):
            raise ValueError("new seed differs from the target package")
        # Do not advertise a delta which can only reconstruct a different
        # compression/header representation of the same filesystem.
        canonical = work / "canonical.tar.zst"
        runtime_seed.pack(new_raw, canonical)
        if sha(canonical) != sha(after):
            raise ValueError("target seed does not use the canonical compression policy; rebuild it")
        canonical.unlink()
        envelope = work / "envelope"
        chunks = envelope / "chunks"
        chunks.mkdir(parents=True)
        records = []
        reference, target_range = work / "reference", work / "range"
        with old_raw.open("rb") as a, new_raw.open("rb") as b:
            for index, offset in enumerate(range(0, old_size, segment_size)):
                size = min(segment_size, old_size - offset)
                with reference.open("wb") as destination:
                    old_hash, _ = sparse_copy(a, destination, size)
                with target_range.open("wb") as destination:
                    target_hash, _ = sparse_copy(b, destination, size)
                patch = chunks / f"{index:03}.zst"
                subprocess.run(["zstd", "-q", "-3", "-T1", "--patch-from=" + str(reference),
                                str(target_range), "-o", str(patch)], check=True)
                decoder = subprocess.Popen(["zstd", "-qdc", "--memory=2048MiB",
                                            "--patch-from=" + str(reference), str(patch)], stdout=subprocess.PIPE)
                try:
                    observed = hashlib.file_digest(decoder.stdout, "sha256").hexdigest()
                finally:
                    decoder.stdout.close()
                if decoder.wait() or observed != target_hash:
                    raise ValueError("range patch failed reconstruction")
                records.append(dict(path=f"chunks/{index:03}.zst", sha256=sha(patch), size=patch.stat().st_size,
                                    old_sha256=old_hash, new_sha256=target_hash, raw_size=size))
        shutil.rmtree(work / "target/guest-seed")
        (work / "target").rename(envelope / "target")
        index = dict(format_version=1, seed_policy=runtime_seed.POLICY,
                     from_seed_sha256=sha(before), target_package_sha256=new["sha256"],
                     raw_size=old_size, segment_size=segment_size, source_sparse_bytes=old_sparse,
                     target_sparse_bytes=new_sparse, chunks=records)
        (envelope / "index.json").write_text(json.dumps(index, sort_keys=True, separators=(",", ":")) + "\n")
        raw_tar = work / "delta.tar"
        with tarfile.open(raw_tar, "w", format=tarfile.USTAR_FORMAT) as archive:
            for path in sorted(p for p in envelope.rglob("*") if p.is_file()):
                info = tarfile.TarInfo(path.relative_to(envelope).as_posix())
                info.size = path.stat().st_size
                info.mode = 0o644
                with path.open("rb") as source:
                    archive.addfile(info, source)
        encoded = work / "delta.tar.zst"
        subprocess.run(["zstd", "-q", "-3", "-T1", str(raw_tar), "-o", str(encoded)], check=True)
        if encoded.stat().st_size >= new["size"]:
            raise ValueError("delta is not smaller than the full package")
        metadata = dict(from_package_sha256=old["sha256"], from_seed_sha256=index["from_seed_sha256"],
                        url=url or output.resolve().as_uri(), sha256=sha(encoded), size=encoded.stat().st_size,
                        workspace_bytes=old_sparse + new_sparse + segment_size + new["size"] + MARGIN)
        os.link(encoded, output)
        output.with_name(output.name + ".metadata.json").write_text(json.dumps({
            "target_package_sha256": new["sha256"], "delta": metadata,
            "patch_bytes": sum(row["size"] for row in records), "ranges": len(records)}, indent=2, sort_keys=True) + "\n")
        return metadata


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--previous-package", type=Path, required=True)
    parser.add_argument("--package", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--seed", type=Path)
    parser.add_argument("--url")
    args = parser.parse_args()
    print(json.dumps(make(args.previous_package, args.package, args.output, seed=args.seed, url=args.url), sort_keys=True))


def verify(delta: Path, previous: Path, target: Path) -> dict:
    """Bind opaque reference frames to a canonical encoding of scanned data.

    Public distribution checks call this with the exact previous and target
    packages. Byte comparison prevents arbitrary hidden data or padding being
    smuggled into a dictionary-dependent frame the generic scanner cannot open.
    """
    with gate.stream_tar_zst(delta) as archive:
        index = None
        for member in archive:
            if member.name == "index.json":
                if index is not None or not member.isfile() or member.size > 1024**2:
                    raise ValueError("invalid delta index")
                index = json.loads(archive.extractfile(member).read())
    if not index:
        raise ValueError("missing delta index")
    with tempfile.TemporaryDirectory(prefix=".delta-verify-", dir=delta.parent) as temporary:
        expected = Path(temporary) / "canonical.tar.zst"
        metadata = make(previous, target, expected, segment_size=index["segment_size"])
        if expected.stat().st_size != delta.stat().st_size or sha(expected) != sha(delta):
            raise ValueError("delta differs from canonical reconstruction of the reviewed target")
        return metadata


if __name__ == "__main__":
    main()
