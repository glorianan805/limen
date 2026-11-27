#!/usr/bin/env python3
"""Pinned host Vulkan lane selection shared by Limen launchers.

A lane is explicit and fail-closed.  MoltenVK is loaded directly, while
KosmicKrisp is selected through Limen's app-local Vulkan loader and an exact
ICD manifest.  No function in this module searches system Vulkan state or
silently substitutes another driver.
"""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path

try:
    # Direct launcher/script execution puts tools/ on sys.path.
    from graphics_catalogue import load_graphics_catalogue
except ModuleNotFoundError:  # pragma: no cover - exercised by importlib-based tests
    # Repository-root/module execution resolves tools as a namespace package.
    from tools.graphics_catalogue import load_graphics_catalogue


@dataclass(frozen=True)
class HostVulkanLane:
    name: str
    library: str
    library_directories: tuple[str, ...]
    manifest: str | None
    artifact_manifests: tuple[tuple[str, str], ...]
    identity_artifacts: tuple[str, ...]
    driver_name: str


_CATALOGUE_PATH = Path(__file__).resolve().parents[1] / "config/graphics-catalogue.toml"


def _load_host_vulkan_lanes() -> dict[str, HostVulkanLane]:
    catalogue = load_graphics_catalogue(_CATALOGUE_PATH)
    return {
        name: HostVulkanLane(
            name=name,
            library=definition.library,
            library_directories=definition.library_directories,
            manifest=definition.manifest,
            artifact_manifests=tuple(
                (entry.base, entry.manifest) for entry in definition.artifact_manifests
            ),
            identity_artifacts=definition.identity_artifacts,
            driver_name=definition.driver_name,
        )
        for name, definition in catalogue.host_vulkan_lanes.items()
    }


HOST_VULKAN_LANES = _load_host_vulkan_lanes()


def resolve_session_host_vulkan_lane(
    api_policies: dict[str, str], launch_stack: str
) -> str:
    """Validate named API choices against one session-wide host driver.

    This checks catalogue contracts, not live guest qualification. Callers
    still run the existing API/ABI/capability preflight before app launch.
    Neutral VirGL, Neptune and CPU stacks don't consume host Vulkan.
    """
    catalogue = load_graphics_catalogue(_CATALOGUE_PATH)
    chosen = []
    for api, name in api_policies.items():
        stack = catalogue.backends.get(name)
        if stack is None or not stack.launchable:
            raise ValueError(f"no implemented graphics stack: {name}")
        if api not in stack.requirements.api_families:
            raise ValueError(f"graphics stack {name} does not support API {api}")
        if api in dict(stack.api_blockers):
            raise ValueError(dict(stack.api_blockers)[api])
        chosen.append(stack)
    launch = catalogue.backends.get(launch_stack)
    if launch is None or not launch.launchable:
        raise ValueError(f"no implemented graphics stack: {launch_stack}")
    chosen.append(launch)
    consumers = [stack for stack in chosen if stack.transport_id == "venus"]
    lanes = {stack.host_vulkan_lane for stack in consumers}
    if len(lanes) > 1:
        paths = ", ".join(f"{stack.name}: {stack.host_vulkan_lane}" for stack in consumers)
        raise ValueError(f"conflicting host Vulkan drivers ({paths}); choose one driver per VM")
    return next(iter(lanes), launch.host_vulkan_lane)


def host_vulkan_lane(name: str) -> HostVulkanLane:
    try:
        return HOST_VULKAN_LANES[name]
    except KeyError as error:
        raise ValueError(f"unknown host Vulkan lane: {name}") from error


def _sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def _verify_checksum_manifest(base: Path, manifest: Path) -> None:
    if not manifest.is_file():
        raise FileNotFoundError(f"missing artifact checksum manifest: {manifest}")
    for number, raw_line in enumerate(manifest.read_text().splitlines(), 1):
        line = raw_line.strip()
        if not line:
            continue
        fields = line.split(maxsplit=1)
        if len(fields) != 2:
            raise RuntimeError(f"invalid checksum line {number} in {manifest}: {raw_line!r}")
        expected, relative = fields
        relative = relative.lstrip("*")
        artifact = base / relative
        if not artifact.is_file():
            raise FileNotFoundError(f"missing pinned artifact: {artifact}")
        actual = _sha256(artifact)
        if actual != expected:
            raise RuntimeError(
                f"artifact checksum mismatch for {artifact}: expected {expected}, got {actual}"
            )


def verify_host_vulkan_lane(root: Path, name: str) -> HostVulkanLane:
    lane = host_vulkan_lane(name)
    library = root / lane.library
    if not library.is_file():
        raise FileNotFoundError(f"missing {lane.driver_name} Vulkan library: {library}")

    for base_relative, manifest_relative in lane.artifact_manifests:
        base = root / base_relative
        _verify_checksum_manifest(base, base / manifest_relative)

    if lane.manifest is not None:
        manifest = root / lane.manifest
        if not manifest.is_file():
            raise FileNotFoundError(f"missing KosmicKrisp ICD manifest: {manifest}")
        data = json.loads(manifest.read_text())
        driver_relative = data.get("ICD", {}).get("library_path")
        if not isinstance(driver_relative, str) or not driver_relative:
            raise RuntimeError(f"invalid ICD library_path in {manifest}")
        if "moltenvk" in driver_relative.casefold():
            raise RuntimeError(f"KosmicKrisp manifest points at MoltenVK: {manifest}")
        definition = load_graphics_catalogue(_CATALOGUE_PATH).host_vulkan_lanes[name]
        if definition.manifest_driver is None:
            raise RuntimeError(f"host Vulkan lane {name} has a manifest but no manifest_driver")
        driver = (manifest.parent / driver_relative).resolve()
        expected_driver = (root / definition.manifest_driver).resolve()
        if driver != expected_driver or not driver.is_file():
            raise RuntimeError(
                f"KosmicKrisp manifest resolves to {driver}, expected {expected_driver}"
            )
    return lane


def required_host_vulkan_artifacts(root: Path, name: str) -> list[Path]:
    lane = host_vulkan_lane(name)
    return [root / relative for relative in lane.identity_artifacts]


def host_vulkan_identity(root: Path, name: str) -> dict[str, object]:
    lane = verify_host_vulkan_lane(root, name)
    return {
        "lane": lane.name,
        "driver": lane.driver_name,
        "library": {
            "path": str(root / lane.library),
            "sha256": _sha256(root / lane.library),
        },
        "manifest": (
            {
                "path": str(root / lane.manifest),
                "sha256": _sha256(root / lane.manifest),
            }
            if lane.manifest is not None
            else None
        ),
        "artifacts": {
            relative: _sha256(root / relative)
            for relative in lane.identity_artifacts
            if (root / relative).is_file()
        },
    }


def configure_host_vulkan_environment(
    environment: dict[str, str], root: Path, name: str
) -> HostVulkanLane:
    lane = verify_host_vulkan_lane(root, name)
    environment["VIRGL_VULKAN_LIBRARY"] = str((root / lane.library).resolve())
    environment.setdefault("MVK_CONFIG_SHOULD_MAXIMIZE_CONCURRENT_COMPILATION", "1")
    # LZ4 keeps large game shader caches from retaining uncompressed MSL.
    environment.setdefault("MVK_CONFIG_SHADER_COMPRESSION_ALGORITHM", "3")

    # Prevent inherited user/system Vulkan selection from changing the resolved
    # Limen lane.  KosmicKrisp uses exactly one app-local manifest; MoltenVK
    # is opened directly and therefore needs no loader manifest at all.
    environment.pop("VK_ICD_FILENAMES", None)
    if lane.manifest is None:
        environment.pop("VK_DRIVER_FILES", None)
    else:
        environment["VK_DRIVER_FILES"] = str((root / lane.manifest).resolve())
        environment["MESA_KK_EXPERIMENTAL"] = "custom_border"

    existing = [
        entry for entry in environment.get("DYLD_LIBRARY_PATH", "").split(os.pathsep)
        if entry and Path(entry) != Path("/opt/homebrew/lib")
    ]
    prepend = [str((root / relative).resolve()) for relative in lane.library_directories]
    environment["DYLD_LIBRARY_PATH"] = os.pathsep.join(
        list(dict.fromkeys([*prepend, *existing]))
    )
    return lane
