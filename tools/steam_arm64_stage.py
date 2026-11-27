#!/usr/bin/env python3
"""Verify and stage Limen's pinned native Linux ARM64 Steam client.

Valve's public-beta endpoint is deliberately not consulted during a normal
build: it moves. The committed lock mirrors one reviewed manifest and every
package selected by that ARM64 manifest. Production guests download these
packages directly from Valve on first use. Offline staging remains available
for developer fixtures; distributable images contain only this installer and
its reviewed package metadata, not Steam client binaries.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
from datetime import datetime, timezone
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import tempfile
import tomllib
import zipfile


EXPECTED_CHANNEL = "steamdeck_publicbeta"
EXPECTED_TARGET = "steamrtarm64/steam"
INSTALLED_MANIFEST = "package/steam_client_publicbeta_linuxarm64.installed"
UPDATER_MANIFEST = "package/steam_client_publicbeta_linuxarm64.manifest"
ELF_MAGIC = b"\x7fELF"
ELFCLASS64 = 2
ELFDATA2LSB = 1
EM_AARCH64 = 183


@dataclass(frozen=True)
class SteamPackage:
    key: str
    file: str
    size: int
    sha256: str


@dataclass(frozen=True)
class SteamSnapshot:
    manifest_url: str
    manifest_version: str
    manifest_size: int
    manifest_sha256: str
    packages: tuple[SteamPackage, ...]


def fail(message: str) -> RuntimeError:
    return RuntimeError(f"invalid Steam ARM64 snapshot: {message}")


def require_string(table: dict[str, object], key: str) -> str:
    value = table.get(key)
    if not isinstance(value, str) or not value:
        raise fail(f"{key} must be a non-empty string")
    return value


def require_positive_int(table: dict[str, object], key: str) -> int:
    value = table.get(key)
    if not isinstance(value, int) or isinstance(value, bool) or value <= 0:
        raise fail(f"{key} must be a positive integer")
    return value


def require_sha256(table: dict[str, object], key: str) -> str:
    value = require_string(table, key)
    if len(value) != 64 or any(character not in "0123456789abcdef" for character in value):
        raise fail(f"{key} must be a lower-case SHA-256")
    return value


def load_snapshot(path: Path) -> SteamSnapshot:
    with path.open("rb") as stream:
        document = tomllib.load(stream)
    if document.get("schema_version") != 2:
        raise fail("schema_version must be 2")
    manifest = document.get("manifest")
    packages = document.get("package")
    if not isinstance(manifest, dict) or not isinstance(packages, list) or not packages:
        raise fail("manifest and package tables are required")
    if require_string(manifest, "channel") != EXPECTED_CHANNEL:
        raise fail(f"channel must be {EXPECTED_CHANNEL}")
    snapshot = SteamSnapshot(
        manifest_url=require_string(manifest, "url"),
        manifest_version=require_string(manifest, "version"),
        manifest_size=require_positive_int(manifest, "size"),
        manifest_sha256=require_sha256(manifest, "sha256"),
        packages=tuple(
            SteamPackage(
                key=require_string(package, "key"),
                file=require_string(package, "file"),
                size=require_positive_int(package, "size"),
                sha256=require_sha256(package, "sha256"),
            )
            for package in packages
            if isinstance(package, dict)
        ),
    )
    if len(snapshot.packages) != len(packages):
        raise fail("every package entry must be a table")
    if "/" in snapshot.manifest_version or snapshot.manifest_version in {".", ".."}:
        raise fail("manifest version must be a single cache-directory name")
    if not snapshot.manifest_url.startswith("https://client-update.steamstatic.com/"):
        raise fail("manifest URL must use Valve's client-update host")
    keys = [package.key for package in snapshot.packages]
    files = [package.file for package in snapshot.packages]
    if len(keys) != len(set(keys)) or len(files) != len(set(files)):
        raise fail("package keys and filenames must be unique")
    for package in snapshot.packages:
        if "/" in package.file or package.file.startswith(".") or ".zip." not in package.file:
            raise fail(f"package filename is unsafe: {package.file}")
    if "bins_linuxarm64_linuxarm64" not in keys:
        raise fail("package set must contain Valve's native ARM64 binary package")
    return snapshot


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def verify_archive(package: SteamPackage, archive: Path) -> None:
    if not archive.is_file():
        raise RuntimeError(f"Steam archive is missing: {archive}")
    size = archive.stat().st_size
    if size != package.size:
        raise RuntimeError(
            f"Steam archive size mismatch: expected {package.size}, got {size}"
        )
    actual_sha256 = sha256(archive)
    if actual_sha256 != package.sha256:
        raise RuntimeError(
            "Steam archive SHA-256 mismatch: "
            f"expected {package.sha256}, got {actual_sha256}"
        )


def verify_cache(snapshot: SteamSnapshot, cache_dir: Path) -> None:
    for package in snapshot.packages:
        verify_archive(package, cache_dir / package.file)


def verify_manifest_snapshot(snapshot: SteamSnapshot, manifest: Path) -> None:
    """Check an official VDF against the lock before an intentional upgrade."""

    if not manifest.is_file():
        raise RuntimeError(f"Steam manifest is missing: {manifest}")
    if manifest.stat().st_size != snapshot.manifest_size:
        raise RuntimeError(
            "Steam manifest size mismatch: "
            f"expected {snapshot.manifest_size}, got {manifest.stat().st_size}"
        )
    if sha256(manifest) != snapshot.manifest_sha256:
        raise RuntimeError("Steam manifest SHA-256 does not match the committed snapshot")
    text = manifest.read_text(encoding="utf-8")
    if not text.lstrip().startswith('"linuxarm64"'):
        raise RuntimeError("Steam manifest is not a linuxarm64 manifest")
    version = re.search(r'"version"\s+"([^"]+)"', text)
    if version is None or version.group(1) != snapshot.manifest_version:
        raise RuntimeError("Steam manifest version does not match the committed snapshot")
    manifest_packages: dict[str, tuple[str, int, str]] = {}
    for match in re.finditer(r'\n\s*"([^"]+)"\s*\{(?P<body>.*?)\n\s*\}', text, re.DOTALL):
        fields = dict(re.findall(r'"([^"]+)"\s+"([^"]+)"', match.group("body")))
        if {"file", "size", "sha2"} <= fields.keys():
            manifest_packages[match.group(1)] = (
                fields["file"],
                int(fields["size"]),
                fields["sha2"],
            )
    locked = {package.key: (package.file, package.size, package.sha256) for package in snapshot.packages}
    if manifest_packages != locked:
        raise RuntimeError("Steam manifest package set differs from the committed snapshot")


def normalized_member_path(name: str) -> PurePosixPath:
    path = PurePosixPath(name.replace("\\", "/"))
    if path.is_absolute() or ".." in path.parts or not path.parts:
        raise RuntimeError(f"Steam archive contains an unsafe member path: {name!r}")
    return path


def safe_link_target(member: PurePosixPath, value: bytes) -> str:
    """Accept a relative link only when it resolves inside the staged root."""

    try:
        target = value.decode("utf-8")
    except UnicodeDecodeError as error:
        raise RuntimeError(f"Steam archive symlink target is not UTF-8: {member}") from error
    raw_target = PurePosixPath(target.replace("\\", "/"))
    if raw_target.is_absolute() or not raw_target.parts:
        raise RuntimeError(f"Steam archive has an unsafe symlink target: {member} -> {target!r}")
    parts = list(member.parent.parts)
    for component in raw_target.parts:
        if component in {"", "."}:
            continue
        if component == "..":
            if not parts:
                raise RuntimeError(
                    f"Steam archive symlink escapes the client root: {member} -> {target!r}"
                )
            parts.pop()
        else:
            parts.append(component)
    if not parts:
        raise RuntimeError(f"Steam archive symlink resolves to the client root: {member} -> {target!r}")
    return target


def is_aarch64_elf(path: Path) -> bool:
    with path.open("rb") as stream:
        header = stream.read(20)
    return (
        len(header) >= 20
        and header[:4] == ELF_MAGIC
        and header[4] == ELFCLASS64
        and header[5] == ELFDATA2LSB
        and int.from_bytes(header[18:20], "little") == EM_AARCH64
    )


def zip_timestamp(info: zipfile.ZipInfo) -> int:
    """Match Steam's installed-manifest interpretation of ZIP DOS time."""

    # Valve's Linux updater interprets package ZIP timestamps using a fixed
    # UTC-8 package timezone. This is observable in its generated installed
    # manifest and is independent of the Mac builder's local timezone.
    return int(datetime(*info.date_time, tzinfo=timezone.utc).timestamp()) + 8 * 60 * 60


def installed_manifest(snapshot: SteamSnapshot, cache_dir: Path) -> str:
    """Reproduce Valve's deterministic installed-file ledger from package ZIPs."""

    records: dict[str, tuple[int, int, int]] = {}
    for package in snapshot.packages:
        with zipfile.ZipFile(cache_dir / package.file) as archive:
            for member in archive.infolist():
                path = normalized_member_path(member.filename)
                name = str(path)
                mode = member.external_attr >> 16
                if member.is_dir() or member.filename.endswith(("/", "\\")):
                    name = name.rstrip("/") + "/"
                    size = -1
                    checksum = 0
                elif stat.S_ISLNK(mode):
                    size = -2
                    checksum = member.CRC
                else:
                    size = member.file_size
                    checksum = member.CRC
                # Valve's package order is authoritative; a later explicit
                # directory record replaces an earlier one.
                records[name] = (size, zip_timestamp(member), checksum)
    # Valve's installed ledger uses a case-insensitive dictionary order where
    # underscore collates after letters (for example `left` before `l_click`).
    # Reproducing that order makes the generated SHA1 byte-for-byte identical
    # to the updater's own ledger for the same package snapshot.
    order = lambda name: name.casefold().replace("_", "~")
    lines = [
        f"{name},{size};{mtime};{checksum}\n"
        for name, (size, mtime, checksum) in sorted(records.items(), key=lambda item: order(item[0]))
    ]
    lines.extend(["OSVER=-184\n", "VERSION=3\n"])
    digest = hashlib.sha1("".join(lines).encode(), usedforsecurity=False).hexdigest().upper()
    lines.append(f"SHA1={digest}\n")
    return "".join(lines)


def stage_packages(
    snapshot: SteamSnapshot,
    cache_dir: Path,
    manifest: Path,
    output: Path,
) -> None:
    """Safely extract the complete locked client, atomically on first stage."""

    if output.exists():
        verify_stage(snapshot, output, cache_dir, manifest)
        return
    verify_manifest_snapshot(snapshot, manifest)
    verify_cache(snapshot, cache_dir)
    output.parent.mkdir(parents=True, exist_ok=True)
    temporary = Path(tempfile.mkdtemp(prefix=f".{output.name}.", dir=output.parent))
    try:
        files: set[PurePosixPath] = set()
        for locked in snapshot.packages:
            with zipfile.ZipFile(cache_dir / locked.file) as package:
                for member in package.infolist():
                    path = normalized_member_path(member.filename)
                    mode = member.external_attr >> 16
                    destination = temporary.joinpath(*path.parts)
                    if member.is_dir() or member.filename.endswith(("/", "\\")):
                        destination.mkdir(parents=True, exist_ok=True)
                        continue
                    if path in files:
                        raise RuntimeError(f"Steam package set duplicates member path: {path}")
                    files.add(path)
                    destination.parent.mkdir(parents=True, exist_ok=True)
                    if stat.S_ISLNK(mode):
                        destination.symlink_to(safe_link_target(path, package.read(member)))
                        continue
                    with package.open(member) as source, destination.open("xb") as target:
                        shutil.copyfileobj(source, target)
                    executable = bool(mode & 0o111) or is_aarch64_elf(destination) or destination.suffix == ".sh"
                    destination.chmod(0o755 if executable else 0o644)
        package_dir = temporary / "package"
        package_dir.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(manifest, temporary / UPDATER_MANIFEST)
        (temporary / INSTALLED_MANIFEST).write_text(installed_manifest(snapshot, cache_dir))
        write_stage_metadata(snapshot, temporary)
        verify_stage(snapshot, temporary, cache_dir, manifest)
        temporary.rename(output)
    except BaseException:
        shutil.rmtree(temporary, ignore_errors=True)
        raise


def verify_stage(
    snapshot: SteamSnapshot,
    output: Path,
    cache_dir: Path,
    manifest: Path,
) -> None:
    steam = output / EXPECTED_TARGET
    if not steam.is_file():
        raise RuntimeError(f"Steam stage lacks {EXPECTED_TARGET}")
    if not is_aarch64_elf(steam):
        raise RuntimeError(f"Steam stage executable is not ELF64 AArch64: {steam}")
    if not steam.stat().st_mode & stat.S_IXUSR:
        raise RuntimeError(f"Steam stage executable is not executable: {steam}")
    verify_manifest_snapshot(snapshot, manifest)
    expected_installed = installed_manifest(snapshot, cache_dir)
    if (output / UPDATER_MANIFEST).read_bytes() != manifest.read_bytes():
        raise RuntimeError("Steam staged updater manifest differs from the locked snapshot")
    if (output / INSTALLED_MANIFEST).read_text() != expected_installed:
        raise RuntimeError("Steam staged installed manifest differs from the locked package set")
    metadata = output / "limen-steam-stage.lock"
    expected = stage_metadata(snapshot)
    if not metadata.is_file() or metadata.read_text() != expected:
        raise RuntimeError(f"Steam stage metadata does not match the committed snapshot: {metadata}")


def write_stage_metadata(snapshot: SteamSnapshot, output: Path) -> None:
    (output / "limen-steam-stage.lock").write_text(stage_metadata(snapshot))


def stage_metadata(snapshot: SteamSnapshot) -> str:
    lines = [f"manifest_version={snapshot.manifest_version}\n"]
    lines.extend(f"package={package.key}|{package.file}|{package.sha256}\n" for package in snapshot.packages)
    return "".join(lines)


def download_archive(package: SteamPackage, cache_dir: Path, run=None) -> None:
    """Resume one public, content-addressed package and verify before staging."""
    if run is None:
        run = subprocess.run
    cache_dir.mkdir(parents=True, exist_ok=True)
    archive = cache_dir / package.file
    partial = archive.with_name(archive.name + ".partial")
    if archive.is_symlink() or partial.is_symlink():
        raise RuntimeError("Steam download cache must not contain symlink packages")
    if archive.exists():
        try:
            verify_archive(package, archive)
            return
        except RuntimeError:
            archive.unlink()
    if partial.exists() and partial.stat().st_size >= package.size:
        try:
            verify_archive(package, partial)
            partial.replace(archive)
            return
        except RuntimeError:
            partial.unlink()
    command = [
        "curl", "--fail", "--location", "--proto", "=https", "--proto-redir", "=https",
        "--retry", "3", "--retry-delay", "1", "--connect-timeout", "20",
        "--max-time", "900", "--max-filesize", str(package.size),
        "--continue-at", "-", "--output", str(partial),
        "https://client-update.steamstatic.com/" + package.file,
    ]
    result = run(command, check=False)
    if result.returncode == 33 and partial.exists():
        # Some CDN responses do not support Range. Restart only this incomplete
        # package; the previously verified packages remain available.
        partial.unlink()
        result = run(command, check=False)
    if result.returncode != 0:
        raise RuntimeError(
            f"Steam package download failed ({result.returncode}); "
            "retry Steam to resume the download"
        )
    try:
        verify_archive(package, partial)
    except RuntimeError:
        # A complete but wrong body cannot be repaired by appending a range.
        partial.unlink(missing_ok=True)
        raise
    partial.replace(archive)


def download_client(
    snapshot: SteamSnapshot, cache_dir: Path, manifest: Path, output: Path, run=None
) -> None:
    """First-use installation only; never update or replace an existing client."""
    if output.exists() or output.is_symlink():
        raise RuntimeError("Steam first-use download refuses an existing client directory")
    verify_manifest_snapshot(snapshot, manifest)
    for number, package in enumerate(snapshot.packages, 1):
        print(
            f"LIMEN_STEAM_DOWNLOAD:package={number}/{len(snapshot.packages)}:"
            f"bytes={package.size}", flush=True,
        )
        download_archive(package, cache_dir, run)
    stage_packages(snapshot, cache_dir, manifest, output)
    print("LIMEN_STEAM_DOWNLOAD:complete", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock", type=Path, required=True)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("verify-lock")
    manifest_command = commands.add_parser("verify-manifest")
    manifest_command.add_argument("--manifest", type=Path, required=True)
    cache_command = commands.add_parser("verify-cache")
    cache_command.add_argument("--cache-dir", type=Path, required=True)
    stage_command = commands.add_parser("stage")
    stage_command.add_argument("--cache-dir", type=Path, required=True)
    stage_command.add_argument("--manifest", type=Path, required=True)
    stage_command.add_argument("--output", type=Path, required=True)
    stage_command.add_argument("--verify-only", action="store_true")
    download_command = commands.add_parser("download")
    download_command.add_argument("--cache-dir", type=Path, required=True)
    download_command.add_argument("--manifest", type=Path, required=True)
    download_command.add_argument("--output", type=Path, required=True)
    arguments = parser.parse_args()

    snapshot = load_snapshot(arguments.lock)
    if arguments.command == "verify-lock":
        return
    if arguments.command == "verify-manifest":
        verify_manifest_snapshot(snapshot, arguments.manifest)
        return
    if arguments.command == "verify-cache":
        verify_cache(snapshot, arguments.cache_dir)
        return
    if arguments.command == "download":
        download_client(snapshot, arguments.cache_dir, arguments.manifest, arguments.output)
        return
    if arguments.verify_only:
        verify_stage(snapshot, arguments.output, arguments.cache_dir, arguments.manifest)
    else:
        stage_packages(snapshot, arguments.cache_dir, arguments.manifest, arguments.output)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, tomllib.TOMLDecodeError, zipfile.BadZipFile) as error:
        raise SystemExit(f"LIMEN_STEAM_STAGE_FAILED:{error}")
