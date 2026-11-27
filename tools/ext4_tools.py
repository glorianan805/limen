"""Resolve and verify Limen's app-local ext4 host tools runtime."""

from __future__ import annotations

from collections.abc import Mapping
import hashlib
import os
from pathlib import Path
import subprocess
import string


PROJECT_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_RUNTIME_ROOT = PROJECT_ROOT / "build/runtime/ext4-tools"
RUNTIME_ROOT_ENV = "LIMEN_EXT4_TOOLS_DIR"
ALLOW_HOMEBREW_FALLBACK_ENV = "LIMEN_ALLOW_HOMEBREW_EXT4_TOOLS"
DEVELOPMENT_HOMEBREW_ROOT = Path("/opt/homebrew/opt/e2fsprogs/sbin")

APP_RESOURCE_RELATIVE = Path("Contents/Resources/ext4-tools")
APP_E2FSCK_RELATIVE = Path("bin/e2fsck")

SHIPPING_TOOLS = {"e2fsck": Path("bin/e2fsck"), "e2image": Path("bin/e2image")}
DEVELOPMENT_TOOLS = {
    "mke2fs": Path("dev-bin/mke2fs"),
    "debugfs": Path("dev-bin/debugfs"),
    "resize2fs": Path("dev-bin/resize2fs"),
}
DEFAULT_E2FSCK = DEFAULT_RUNTIME_ROOT / SHIPPING_TOOLS["e2fsck"]


class Ext4ToolsError(RuntimeError):
    """Limen's ext4 host-tool runtime is missing, invalid, or unsafe."""


def _truthy(value: str | None) -> bool:
    return value is not None and value.lower() in {"1", "true", "yes", "on"}


def _candidate_root(
    *,
    runtime_root: Path | None,
    environment: Mapping[str, str],
) -> tuple[Path, bool]:
    if runtime_root is not None:
        return Path(runtime_root).expanduser().resolve(strict=False), True
    configured = environment.get(RUNTIME_ROOT_ENV)
    if configured:
        return Path(configured).expanduser().resolve(strict=False), True
    return DEFAULT_RUNTIME_ROOT, False


def resolve_tool(
    name: str,
    *,
    runtime_root: Path | None = None,
    environment: Mapping[str, str] | None = None,
    development: bool = False,
) -> Path:
    """Resolve one ext4 tool without silently introducing Homebrew at runtime."""

    env = os.environ if environment is None else environment
    table = {**SHIPPING_TOOLS, **(DEVELOPMENT_TOOLS if development else {})}
    relative = table.get(name)
    if relative is None:
        raise Ext4ToolsError(f"unknown Limen ext4 tool: {name}")

    root, explicit_root = _candidate_root(runtime_root=runtime_root, environment=env)
    candidate = root / relative
    if candidate.is_file() and os.access(candidate, os.X_OK):
        return candidate

    if explicit_root:
        raise Ext4ToolsError(
            f"configured Limen ext4-tools runtime is missing executable {relative}: {root}"
        )

    if _truthy(env.get(ALLOW_HOMEBREW_FALLBACK_ENV)):
        fallback = DEVELOPMENT_HOMEBREW_ROOT / name
        if fallback.is_file() and os.access(fallback, os.X_OK):
            return fallback
        raise Ext4ToolsError(
            f"development Homebrew fallback was explicitly enabled, but {fallback} is missing"
        )

    raise Ext4ToolsError(
        f"Limen ext4-tools runtime is missing {relative} under {root}; "
        "run `scripts/build-ext4-tools-host`. For an explicit development-only "
        f"Homebrew fallback, set {ALLOW_HOMEBREW_FALLBACK_ENV}=1."
    )


def e2fsck_path(
    *,
    runtime_root: Path | None = None,
    environment: Mapping[str, str] | None = None,
) -> Path:
    return resolve_tool("e2fsck", runtime_root=runtime_root, environment=environment)


def development_tool_path(
    name: str,
    *,
    runtime_root: Path | None = None,
    environment: Mapping[str, str] | None = None,
) -> Path:
    return resolve_tool(
        name,
        runtime_root=runtime_root,
        environment=environment,
        development=True,
    )


def app_bundle_e2fsck(app_bundle: Path) -> Path:
    """Return the fixed app-resource path Agent 1 can consume."""

    return Path(app_bundle) / APP_RESOURCE_RELATIVE / APP_E2FSCK_RELATIVE


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def load_artifact_checksums(runtime_root: Path) -> dict[Path, str]:
    checksum_file = Path(runtime_root) / "artifacts.sha256"
    try:
        lines = checksum_file.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        raise Ext4ToolsError(f"could not read ext4-tools checksums {checksum_file}: {error}") from error
    expected: dict[Path, str] = {}
    for line in lines:
        if not line.strip():
            continue
        try:
            digest, relative = line.split("  ", 1)
        except ValueError as error:
            raise Ext4ToolsError(f"malformed checksum line in {checksum_file}: {line!r}") from error
        rel = Path(relative)
        if (
            rel.is_absolute()
            or ".." in rel.parts
            or len(digest) != 64
            or any(character not in string.hexdigits for character in digest)
        ):
            raise Ext4ToolsError(f"unsafe checksum entry in {checksum_file}: {line!r}")
        expected[rel] = digest
    if not expected:
        raise Ext4ToolsError(f"ext4-tools checksum manifest is empty: {checksum_file}")
    return expected


def verify_artifact_checksums(runtime_root: Path) -> dict[Path, str]:
    root = Path(runtime_root)
    expected = load_artifact_checksums(root)
    for relative, digest in expected.items():
        artifact = root / relative
        if not artifact.is_file():
            raise Ext4ToolsError(f"missing checksummed ext4-tools artifact: {artifact}")
        actual = sha256_file(artifact)
        if actual != digest:
            raise Ext4ToolsError(
                f"ext4-tools checksum mismatch for {artifact}: expected {digest}, found {actual}"
            )
    return expected


def macho_architectures(path: Path) -> tuple[str, ...]:
    result = subprocess.run(
        ["/usr/bin/lipo", "-archs", str(path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        raise Ext4ToolsError(f"could not inspect Mach-O architecture for {path}: {result.stderr.strip()}")
    return tuple(result.stdout.split())


def macho_dependencies(path: Path) -> tuple[str, ...]:
    result = subprocess.run(
        ["/usr/bin/otool", "-L", str(path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        raise Ext4ToolsError(f"could not inspect Mach-O dependencies for {path}: {result.stderr.strip()}")
    dependencies: list[str] = []
    for line in result.stdout.splitlines()[1:]:
        stripped = line.strip()
        if stripped:
            dependencies.append(stripped.split(" ", 1)[0])
    return tuple(dependencies)


def verify_macho_runtime(runtime_root: Path) -> dict[Path, tuple[str, ...]]:
    """Verify every checksummed executable is ARM64-only and system-linked."""

    root = Path(runtime_root)
    expected = verify_artifact_checksums(root)
    reports: dict[Path, tuple[str, ...]] = {}
    executable_roots = {"bin", "dev-bin"}
    for relative in expected:
        if not relative.parts or relative.parts[0] not in executable_roots:
            continue
        artifact = root / relative
        architectures = macho_architectures(artifact)
        if architectures != ("arm64",):
            raise Ext4ToolsError(
                f"ext4-tools artifact is not ARM64-only: {artifact}: {' '.join(architectures)}"
            )
        dependencies = macho_dependencies(artifact)
        forbidden = [
            dependency
            for dependency in dependencies
            if not dependency.startswith("/usr/lib/")
            and not dependency.startswith("/System/Library/")
        ]
        if forbidden:
            raise Ext4ToolsError(
                f"ext4-tools artifact has non-system runtime dependencies: {artifact}: "
                + ", ".join(forbidden)
            )
        reports[relative] = dependencies
    return reports
