#!/usr/bin/env python3
"""Developer-side release/package gates for Limen's external Linux runtime.

This module is intentionally host/developer tooling. It never becomes a guest
runtime dependency and never mutates an installed user's machine state.
"""
from __future__ import annotations

import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
from typing import BinaryIO, Iterator

try:
    from tools import runtime_requirement, msc_bundle, msc_sdk
except ImportError:  # direct execution from tools/
    import runtime_requirement  # type: ignore
    import msc_bundle  # type: ignore
    import msc_sdk  # type: ignore

EXPECTED_MEMBERS = (
    "manifest.json",
    "kernel/Image",
    "initrd/initramfs-limen",
    "guest-seed/runtime-root.ext4.tar.zst",
)
PAYLOAD_MEMBERS = EXPECTED_MEMBERS[1:]
NOTICES_PATH = "third-party/notices.json"
ALLOWED_MEMBERS = EXPECTED_MEMBERS + (NOTICES_PATH,)
MAX_NOTICES_BYTES = 16 * 1024 * 1024
MAX_MANIFEST_BYTES = 64 * 1024
ARM64_CPU_TYPE = 0x0100000C
MACHO64_LE = b"\xcf\xfa\xed\xfe"
MACHO_OTHER = {
    b"\xfe\xed\xfa\xce", b"\xce\xfa\xed\xfe",
    b"\xfe\xed\xfa\xcf", b"\xca\xfe\xba\xbe",
    b"\xbe\xba\xfe\xca", b"\xca\xfe\xba\xbf",
    b"\xbf\xba\xfe\xca",
}


class GateError(RuntimeError):
    pass


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _hash_stream(stream: BinaryIO, size_limit: int | None = None) -> tuple[int, str, bytes | None]:
    digest = hashlib.sha256()
    total = 0
    capture = bytearray() if size_limit is not None else None
    while True:
        chunk = stream.read(1024 * 1024)
        if not chunk:
            break
        total += len(chunk)
        if capture is not None:
            if total > size_limit:
                raise GateError(f"archive member exceeds {size_limit} bytes")
            capture.extend(chunk)
        digest.update(chunk)
    return total, digest.hexdigest(), bytes(capture) if capture is not None else None


@contextlib.contextmanager
def stream_tar_zst(path: Path) -> Iterator[tarfile.TarFile]:
    if not path.is_file() or path.stat().st_size <= 0:
        raise GateError(f"missing archive: {path}")
    zstd = shutil.which("zstd")
    if not zstd:
        raise GateError("zstd is required")
    process = subprocess.Popen(
        [zstd, "-q", "-dc", "--", str(path)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert process.stdout is not None
    assert process.stderr is not None
    active_error = False
    try:
        try:
            with tarfile.open(fileobj=process.stdout, mode="r|") as archive:
                yield archive
        except (tarfile.TarError, OSError) as exc:
            active_error = True
            raise GateError(f"invalid tar.zst archive {path}: {exc}") from exc
        except BaseException:
            active_error = True
            raise
        finally:
            try:
                process.stdout.close()
            except OSError:
                pass
            if active_error and process.poll() is None:
                process.kill()
        stderr = process.stderr.read().decode("utf-8", "replace")
        status = process.wait()
        if status != 0:
            raise GateError(f"zstd failed for {path}: {stderr.strip() or status}")
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        try:
            process.stderr.close()
        except OSError:
            pass


def validate_runtime_version(version: str) -> None:
    if not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", version) or version in (".", ".."):
        raise GateError(f"invalid runtime version: {version}")


def validate_runtime_url(url: str, release: bool) -> None:
    try:
        runtime_requirement.validate_url(url, release)
    except ValueError as exc:
        raise GateError(str(exc)) from exc


def validate_release_config(
    *,
    version: str,
    url: str,
    codesign_identity: str,
    test_application_support_root: str = "",
    test_cache_root: str = "",
) -> None:
    validate_runtime_version(version)
    validate_runtime_url(url, True)
    if not codesign_identity.strip() or codesign_identity.strip() == "-":
        raise GateError("release configuration requires a non-ad-hoc signing identity")
    if test_application_support_root or test_cache_root:
        raise GateError("release configuration cannot embed test storage roots")


def _load_unique_json(raw: bytes, label: str) -> dict:
    def unique_object(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise GateError(f"duplicate {label} field: {key}")
            result[key] = value
        return result

    try:
        parsed = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_object)
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise GateError(f"invalid {label} JSON") from exc
    if not isinstance(parsed, dict):
        raise GateError(f"{label} must be a JSON object")
    return parsed


def _validate_manifest(manifest: dict, version: str | None = None) -> dict[str, dict]:
    if set(manifest) - {"graphics_provenance"} != {"format_version", "runtime_version", "files"}:
        raise GateError("runtime manifest contains unexpected or missing top-level fields")
    if type(manifest["format_version"]) is not int or manifest["format_version"] != 1:
        raise GateError("unsupported runtime manifest format")
    runtime_version_value = manifest["runtime_version"]
    if not isinstance(runtime_version_value, str):
        raise GateError("runtime manifest version must be a string")
    validate_runtime_version(runtime_version_value)
    if version is not None and runtime_version_value != version:
        raise GateError(
            f"runtime package version mismatch: expected {version}, found {runtime_version_value}"
        )
    files = manifest["files"]
    required = {"kernel", "initrd", "guest_seed"}
    if not isinstance(files, dict) or set(files) not in (required, required | {"notices"}):
        raise GateError("runtime manifest requires kernel/initrd/guest_seed and optional notices only")
    expected_paths = {
        "kernel": "kernel/Image",
        "initrd": "initrd/initramfs-limen",
        "guest_seed": "guest-seed/runtime-root.ext4.tar.zst",
    }
    if "notices" in files:
        expected_paths["notices"] = NOTICES_PATH
    for key, expected_path in expected_paths.items():
        record = files[key]
        if not isinstance(record, dict) or set(record) != {"path", "sha256", "size"}:
            raise GateError(f"invalid runtime manifest record for {key}")
        if record["path"] != expected_path:
            raise GateError(f"runtime manifest path mismatch for {key}")
        if type(record["size"]) is not int or record["size"] <= 0:
            raise GateError(f"invalid runtime manifest size for {key}")
        if key == "notices" and record["size"] > MAX_NOTICES_BYTES:
            raise GateError("runtime notices exceed the 16 MiB limit")
        digest = record["sha256"]
        if not isinstance(digest, str) or not re.fullmatch(r"[a-f0-9]{64}", digest):
            raise GateError(f"invalid runtime manifest SHA-256 for {key}")
    return files


def inspect_package(
    package: Path,
    *,
    version: str | None = None,
    requirement: Path | None = None,
) -> dict:
    seen: dict[str, tuple[int, str, bytes | None]] = {}
    with stream_tar_zst(package) as archive:
        for member in archive:
            name = member.name
            if name in seen:
                raise GateError(f"duplicate runtime package member: {name}")
            if name not in ALLOWED_MEMBERS:
                raise GateError(f"unexpected runtime package member: {name}")
            if not member.isfile():
                raise GateError(f"runtime package member is not a regular file: {name}")
            source = archive.extractfile(member)
            if source is None:
                raise GateError(f"cannot read runtime package member: {name}")
            capture_limit = {"manifest.json": MAX_MANIFEST_BYTES, NOTICES_PATH: MAX_NOTICES_BYTES}.get(name)
            if capture_limit is not None and member.size > capture_limit:
                raise GateError(f"runtime package member exceeds its size limit: {name}")
            observed_size, digest, captured = _hash_stream(source, capture_limit)
            if observed_size != member.size:
                raise GateError(f"runtime package member length mismatch: {name}")
            seen[name] = (observed_size, digest, captured)
    missing = [name for name in EXPECTED_MEMBERS if name not in seen]
    if missing:
        raise GateError(f"missing runtime package members: {', '.join(missing)}")

    manifest_raw = seen["manifest.json"][2]
    assert manifest_raw is not None
    manifest = _load_unique_json(manifest_raw, "runtime manifest")
    files = _validate_manifest(manifest, version)
    expected = {"manifest.json", *(record["path"] for record in files.values())}
    if set(seen) != expected:
        raise GateError("runtime package members do not match manifest records")
    for record in files.values():
        name = record["path"]
        size, digest, captured = seen[name]
        if name == NOTICES_PATH:
            assert captured is not None
            _load_unique_json(captured, "runtime notices")
        if size != record["size"]:
            raise GateError(f"runtime package size does not match manifest for {name}")
        if digest != record["sha256"]:
            raise GateError(f"runtime package SHA-256 does not match manifest for {name}")

    package_size = package.stat().st_size
    package_sha256 = sha256_file(package)
    runtime_version_value = manifest["runtime_version"]

    requirement_record = None
    if requirement is not None:
        if not requirement.is_file() or requirement.stat().st_size > MAX_MANIFEST_BYTES:
            raise GateError(f"missing or oversized runtime requirement: {requirement}")
        requirement_record = _load_unique_json(
            requirement.read_bytes(), "runtime requirement"
        )
        try:
            runtime_requirement.validate_record(
                requirement_record, runtime_version_value, False
            )
        except ValueError as exc:
            raise GateError(str(exc)) from exc
        if requirement_record["package_size"] != package_size:
            raise GateError("runtime requirement package size does not match artifact")
        if requirement_record["package_sha256"] != package_sha256:
            raise GateError("runtime requirement package SHA-256 does not match artifact")

    return {
        "path": str(package),
        "runtime_version": runtime_version_value,
        "size": package_size,
        "sha256": package_sha256,
        "members": {
            name: {"size": seen[name][0], "sha256": seen[name][1]}
            for name in ALLOWED_MEMBERS if name in seen
        },
        "requirement": requirement_record,
    }


def seed_cache_matches(seed: Path, archive_path: Path) -> bool:
    if not seed.is_file() or seed.stat().st_size <= 0 or not archive_path.is_file():
        return False
    wanted_name = seed.name
    wanted_size = seed.stat().st_size
    wanted_digest = sha256_file(seed)
    try:
        count = 0
        matched = False
        with stream_tar_zst(archive_path) as archive:
            for member in archive:
                count += 1
                if count > 1 or member.name != wanted_name or not member.isfile():
                    return False
                source = archive.extractfile(member)
                if source is None:
                    return False
                size, digest, _ = _hash_stream(source)
                matched = size == wanted_size and digest == wanted_digest
        return count == 1 and matched
    except GateError:
        return False


def _stage_member(stage: Path, name: str) -> Path:
    path = stage / name
    if not path.is_file() or path.is_symlink() or path.stat().st_size <= 0:
        raise GateError(f"missing or invalid staged runtime member: {name}")
    return path


def validate_stage(stage: Path) -> str:
    if not stage.is_dir() or stage.is_symlink():
        raise GateError(f"invalid runtime stage: {stage}")
    files = []
    for root, dirs, names in os.walk(stage, followlinks=False):
        for directory in list(dirs):
            path = Path(root) / directory
            if path.is_symlink():
                raise GateError(f"symlinked directory in runtime stage: {path}")
        for name in names:
            path = Path(root) / name
            relative = path.relative_to(stage).as_posix()
            if path.is_symlink() or not path.is_file():
                raise GateError(f"non-regular runtime stage member: {relative}")
            files.append(relative)
    if not set(EXPECTED_MEMBERS).issubset(files) or not set(files).issubset(ALLOWED_MEMBERS):
        extra = sorted(set(files) - set(ALLOWED_MEMBERS))
        missing = sorted(set(EXPECTED_MEMBERS) - set(files))
        raise GateError(f"runtime stage set mismatch; missing={missing} extra={extra}")

    manifest_path = _stage_member(stage, "manifest.json")
    if manifest_path.stat().st_size > MAX_MANIFEST_BYTES:
        raise GateError("staged runtime manifest is too large")
    manifest = _load_unique_json(manifest_path.read_bytes(), "runtime manifest")
    file_records = _validate_manifest(manifest)
    expected = {"manifest.json", *(record["path"] for record in file_records.values())}
    if set(files) != expected:
        raise GateError("runtime stage members do not match manifest records")
    for record in file_records.values():
        relative = record["path"]
        path = _stage_member(stage, relative)
        if path.stat().st_size != record["size"] or sha256_file(path) != record["sha256"]:
            raise GateError(f"staged runtime member does not match manifest: {relative}")
        if relative == NOTICES_PATH:
            _load_unique_json(path.read_bytes(), "runtime notices")
    return manifest["runtime_version"]


def pack_stage(stage: Path, output: Path) -> dict:
    if output.exists() or output.is_symlink():
        raise GateError(f"refusing to overwrite runtime package: {output}")
    runtime_version_value = validate_stage(stage)
    output.parent.mkdir(parents=True, exist_ok=True)
    zstd = shutil.which("zstd")
    if not zstd:
        raise GateError("zstd is required")

    tar_fd, tar_name = tempfile.mkstemp(prefix=".limen-runtime-", suffix=".tar",
                                        dir=output.parent)
    os.close(tar_fd)
    zst_name = tar_name + ".zst"
    try:
        with tarfile.open(tar_name, "w", format=tarfile.USTAR_FORMAT) as archive:
            for name in ALLOWED_MEMBERS:
                path = stage / name
                if name == NOTICES_PATH and not path.exists():
                    continue
                info = tarfile.TarInfo(name)
                info.size = path.stat().st_size
                info.mode = 0o644
                info.uid = 0
                info.gid = 0
                info.uname = ""
                info.gname = ""
                info.mtime = 0
                info.type = tarfile.REGTYPE
                with path.open("rb") as stream:
                    archive.addfile(info, stream)
        completed = subprocess.run(
            # Any worker count >= 1 gives the same bytes; -T1 took 137 s for the
            # 1.2 GB package and -T0 22 s with an identical hash (2026-11-16).
            [zstd, "-q", "-19", "-T0", "-f", tar_name, "-o", zst_name],
            capture_output=True,
            text=True,
            timeout=3600,
        )
        if completed.returncode != 0:
            raise GateError(f"zstd packaging failed: {completed.stderr.strip()}")
        temporary_package = Path(zst_name)
        result = inspect_package(temporary_package, version=runtime_version_value)
        try:
            os.link(temporary_package, output)
        except FileExistsError as exc:
            raise GateError(f"refusing to overwrite runtime package: {output}") from exc
        except OSError as exc:
            raise GateError(f"atomic no-clobber publication failed: {exc}") from exc
        result["path"] = str(output)
        return result
    finally:
        for candidate in (Path(tar_name), Path(zst_name)):
            try:
                candidate.unlink()
            except FileNotFoundError:
                pass


def _lexical_symlink_stays_inside(app: Path, path: Path, target: str) -> bool:
    if os.path.isabs(target):
        return False
    rel_parent = path.relative_to(app).parent
    normalized = os.path.normpath(os.path.join(rel_parent.as_posix(), target))
    return normalized != ".." and not normalized.startswith("../")


def _macho_arch(path: Path) -> str | None:
    try:
        with path.open("rb") as stream:
            header = stream.read(8)
    except OSError as exc:
        raise GateError(f"cannot read bundle file {path}: {exc}") from exc
    if len(header) < 4:
        return None
    magic = header[:4]
    if magic == b"\x7fELF":
        return "elf"
    if magic == MACHO64_LE:
        if len(header) < 8:
            raise GateError(f"truncated Mach-O header: {path}")
        cputype = struct.unpack("<I", header[4:8])[0]
        return "arm64" if cputype == ARM64_CPU_TYPE else f"macho-cpu-{cputype:#x}"
    if magic in MACHO_OTHER:
        return "non-arm64-only-macho"
    return None


def inspect_bundle(app: Path) -> dict:
    if not app.is_dir() or app.is_symlink() or app.suffix != ".app":
        raise GateError(f"invalid app bundle: {app}")
    contents = app / "Contents"
    requirement_path = contents / "Resources/config/runtime-requirement.json"
    if not requirement_path.is_file():
        raise GateError("host-only bundle is missing runtime-requirement.json")

    regular_files = 0
    logical_size = 0
    allocated_size = 0
    machos: list[str] = []
    symlinks: list[str] = []
    architecture_exceptions: list[dict] = []
    converter = app / msc_bundle.APP_LIBRARY
    converter_record = app / msc_bundle.LAYOUTS["app"][2]
    converter_worker = app / msc_bundle.LAYOUTS["app"][3]
    if any(path.exists() or path.is_symlink()
           for path in (converter, converter_record, converter_worker)):
        try:
            # Exact app-relative path, pin, both slices, Apple signature and
            # licence/notice inventory; a filename alone is never an exception.
            verified = msc_bundle.verify(app, "app")
        except (msc_bundle.BundleError, msc_sdk.SDKError, OSError, ValueError,
                subprocess.TimeoutExpired) as exc:
            raise GateError(f"Metal Shader Converter qualification failed: {exc}") from exc
        architecture_exceptions.append(verified["library"])

    for root, dirs, files in os.walk(app, followlinks=False):
        root_path = Path(root)
        for name in list(dirs) + files:
            path = root_path / name
            rel = path.relative_to(app).as_posix()
            info = path.lstat()
            mode = info.st_mode
            if stat.S_ISLNK(mode):
                target = os.readlink(path)
                if not _lexical_symlink_stays_inside(app, path, target):
                    raise GateError(f"bundle symlink escapes app: {rel} -> {target}")
                symlinks.append(rel)
                continue
            if stat.S_ISDIR(mode):
                continue
            if not stat.S_ISREG(mode):
                raise GateError(f"non-regular object in app bundle: {rel}")

            regular_files += 1
            logical_size += info.st_size
            allocated_size += info.st_blocks * 512

            if rel.startswith("Contents/Resources/runtime/"):
                raise GateError(f"Linux runtime directory embedded in host app: {rel}")
            if rel.endswith(".ext4") or (rel.endswith(".tar.zst") and rel != "Contents/Resources/runtime-package.tar.zst"):
                raise GateError(f"Linux runtime payload embedded in host app: {rel}")
            if path.name in {"Image", "initramfs-limen"}:
                raise GateError(f"Linux boot payload embedded in host app: {rel}")

            arch = _macho_arch(path)
            if arch == "elf":
                raise GateError(f"ELF payload embedded in host app: {rel}")
            if arch and arch != "arm64":
                if rel == msc_bundle.APP_LIBRARY and architecture_exceptions:
                    continue
                raise GateError(f"bundled Mach-O is not ARM64-only: {rel} ({arch})")
            if arch == "arm64":
                machos.append(rel)

    if not machos:
        raise GateError("bundle inventory found no ARM64 Mach-O files")

    requirement = _load_unique_json(
        requirement_path.read_bytes(), "runtime requirement"
    )
    version = requirement.get("runtime_version")
    if not isinstance(version, str):
        raise GateError("runtime requirement has no valid runtime_version")
    try:
        runtime_requirement.validate_record(requirement, version, False)
    except ValueError as exc:
        raise GateError(str(exc)) from exc

    embedded = contents / 'Resources/runtime-package.tar.zst'
    if embedded.exists() or embedded.is_symlink():
        if embedded.is_symlink() or embedded.stat().st_size != requirement['package_size']:
            raise GateError('embedded runtime package size/type mismatch')
        if sha256_file(embedded) != requirement['package_sha256']:
            raise GateError('embedded runtime package checksum mismatch')
        inspect_package(embedded, version=version)

    return {
        "path": str(app),
        "runtime_version": version,
        "regular_files": regular_files,
        "logical_size": logical_size,
        "allocated_size": allocated_size,
        "mach_o_files": sorted(machos),
        "architecture_exceptions": architecture_exceptions,
        "symlinks": sorted(symlinks),
        "requirement": requirement,
    }


def storage_inventory(paths: list[Path]) -> dict:
    seen_inodes: set[tuple[int, int]] = set()
    total_logical = 0
    total_allocated = 0
    files = directories = symlinks = 0
    per_root = []

    for root in paths:
        if not root.exists() and not root.is_symlink():
            raise GateError(f"storage path does not exist: {root}")
        root_logical = 0
        root_allocated = 0
        root_files = root_directories = root_symlinks = 0
        stack = [root]
        while stack:
            path = stack.pop()
            info = path.lstat()
            mode = info.st_mode
            if stat.S_ISLNK(mode):
                symlinks += 1
                root_symlinks += 1
                continue
            if stat.S_ISDIR(mode):
                directories += 1
                root_directories += 1
                try:
                    stack.extend(path / name for name in os.listdir(path))
                except OSError as exc:
                    raise GateError(f"cannot list {path}: {exc}") from exc
                continue
            if not stat.S_ISREG(mode):
                continue
            inode = (info.st_dev, info.st_ino)
            if inode in seen_inodes:
                continue
            seen_inodes.add(inode)
            files += 1
            root_files += 1
            logical = info.st_size
            allocated = info.st_blocks * 512
            total_logical += logical
            total_allocated += allocated
            root_logical += logical
            root_allocated += allocated
        per_root.append({
            "path": str(root),
            "files": root_files,
            "directories": root_directories,
            "symlinks": root_symlinks,
            "logical_size": root_logical,
            "allocated_size": root_allocated,
        })

    return {
        "files": files,
        "directories": directories,
        "symlinks": symlinks,
        "logical_size": total_logical,
        "allocated_size": total_allocated,
        "roots": per_root,
    }


def _json_print(value: dict) -> None:
    print(json.dumps(value, indent=2, sort_keys=True))


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    package = sub.add_parser("package", help="inspect and verify an external runtime package")
    package.add_argument("artifact", type=Path)
    package.add_argument("--version")
    package.add_argument("--requirement", type=Path)

    bundle = sub.add_parser("bundle", help="inventory and enforce a host-only ARM64 app bundle")
    bundle.add_argument("app", type=Path)

    cached = sub.add_parser("seed-cache-match", help="compare a raw seed with a cached seed archive")
    cached.add_argument("--seed", required=True, type=Path)
    cached.add_argument("--archive", required=True, type=Path)

    pack = sub.add_parser("pack-stage", help="build a deterministic no-clobber outer runtime package")
    pack.add_argument("--stage", required=True, type=Path)
    pack.add_argument("--output", required=True, type=Path)

    release = sub.add_parser("release-config", help="validate production release-only configuration")
    release.add_argument("--version", required=True)
    release.add_argument("--url", required=True)
    release.add_argument("--codesign-identity", required=True)
    release.add_argument("--test-application-support-root", default="")
    release.add_argument("--test-cache-root", default="")

    storage = sub.add_parser("storage", help="read-only logical/allocated storage inventory")
    storage.add_argument("paths", nargs="+", type=Path)

    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        if args.command == "package":
            _json_print(inspect_package(
                args.artifact, version=args.version, requirement=args.requirement
            ))
        elif args.command == "bundle":
            _json_print(inspect_bundle(args.app))
        elif args.command == "seed-cache-match":
            return 0 if seed_cache_matches(args.seed, args.archive) else 1
        elif args.command == "pack-stage":
            _json_print(pack_stage(args.stage, args.output))
        elif args.command == "release-config":
            validate_release_config(
                version=args.version,
                url=args.url,
                codesign_identity=args.codesign_identity,
                test_application_support_root=args.test_application_support_root,
                test_cache_root=args.test_cache_root,
            )
            _json_print({"status": "ok", "runtime_version": args.version, "url": args.url})
        elif args.command == "storage":
            _json_print(storage_inventory(args.paths))
        else:
            raise AssertionError(args.command)
        return 0
    except (GateError, OSError, subprocess.SubprocessError) as exc:
        print(str(exc), file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
