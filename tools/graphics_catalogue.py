#!/usr/bin/env python3
"""Load the one user-facing Limen graphics-stack catalogue.

The catalogue deliberately names complete tested paths and their supported
options.  It never exposes the pinned implementation revisions that make up a
path; those remain in runtime manifests and resolved launch identities.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import tomllib


@dataclass(frozen=True)
class GraphicsOption:
    name: str
    label: str
    description: str
    kind: str
    default: bool | int
    values: tuple[int, ...] = ()
    restart_required: bool = True


@dataclass(frozen=True)
class GameBackend:
    """One complete launcher path selected by name or compatible components."""

    name: str
    label: str
    description: str
    graphics_profile: str
    host_vulkan_lane: str
    translator: str
    api_path: str
    transport: str
    transport_id: str
    host_driver: str
    host_target: str
    status: str
    backend: str
    launcher_contract: str
    requirements: "GraphicsRequirements"
    option_names: tuple[str, ...]
    launchable: bool = True
    unavailable_reason: str | None = None
    api_blockers: tuple[tuple[str, str], ...] = ()


@dataclass(frozen=True)
class GraphicsRequirements:
    api_families: tuple[str, ...]
    main_bitness: tuple[str, ...]
    helper_bitness: tuple[str, ...]
    installer_bitness: tuple[str, ...]
    minimum_vulkan_api: str | None = None
    vulkan_features: tuple[str, ...] = ()
    vulkan_extensions: tuple[str, ...] = ()
    vulkan_properties: tuple[str, ...] = ()
    minimum_vulkan_limits: tuple[tuple[str, int], ...] = ()
    backend_features: tuple[str, ...] = ()


@dataclass(frozen=True)
class QualificationCapabilityContract:
    minimum_vulkan_api: str
    vulkan_features: tuple[str, ...] = ()
    vulkan_extensions: tuple[str, ...] = ()
    vulkan_properties: tuple[str, ...] = ()
    minimum_vulkan_limits: tuple[tuple[str, int], ...] = ()
    backend_features: tuple[str, ...] = ()


@dataclass(frozen=True)
class ArtifactManifest:
    base: str
    manifest: str


@dataclass(frozen=True)
class HostVulkanLaneDefinition:
    name: str
    driver_name: str
    library: str
    library_directories: tuple[str, ...]
    manifest: str | None
    manifest_driver: str | None
    artifact_manifests: tuple[ArtifactManifest, ...]
    identity_artifacts: tuple[str, ...]


@dataclass(frozen=True)
class GraphicsCatalogue:
    default_backend: str
    backends: dict[str, GameBackend]
    options: dict[str, GraphicsOption]
    host_vulkan_lanes: dict[str, HostVulkanLaneDefinition]
    qualification_contracts: dict[str, QualificationCapabilityContract]
    default_api_stacks: dict[str, str]


def _fail(message: str) -> ValueError:
    return ValueError(f"invalid graphics catalogue: {message}")


def _require_string(table: dict[str, object], name: str) -> str:
    value = table.get(name)
    if not isinstance(value, str) or not value.strip():
        raise _fail(f"{name} must be a non-empty string")
    return value


def _string_list(table: dict[str, object], name: str, *, required: bool = False) -> tuple[str, ...]:
    raw = table.get(name, [])
    if not isinstance(raw, list) or any(not isinstance(item, str) or not item for item in raw):
        raise _fail(f"{name} must be an array of non-empty strings")
    if required and not raw:
        raise _fail(f"{name} must not be empty")
    return tuple(raw)


def load_graphics_catalogue(path: Path) -> GraphicsCatalogue:
    """Parse the shared schema-v2 catalogue and reject ambiguous choices."""

    with path.open("rb") as stream:
        data = tomllib.load(stream)
    if data.get("schema_version") != 2:
        raise _fail("schema_version must be 2")

    raw_options = data.get("options")
    if not isinstance(raw_options, dict) or not raw_options:
        raise _fail("options must be a non-empty table")
    options: dict[str, GraphicsOption] = {}
    for name, raw in raw_options.items():
        if not isinstance(name, str) or not isinstance(raw, dict):
            raise _fail("each option must be a named table")
        kind = _require_string(raw, "kind")
        default = raw.get("default")
        if kind == "integer":
            values = raw.get("values")
            if (
                not isinstance(default, int)
                or isinstance(default, bool)
                or not isinstance(values, list)
                or not values
                or any(not isinstance(value, int) or isinstance(value, bool) for value in values)
                or default not in values
            ):
                raise _fail(f"integer option {name} needs an allowed integer default")
            option_values = tuple(values)
        elif kind == "boolean":
            if not isinstance(default, bool):
                raise _fail(f"boolean option {name} needs a boolean default")
            option_values = ()
        elif kind == "choice":
            values = raw.get("values")
            if (
                not isinstance(default, str)
                or not isinstance(values, list)
                or not values
                or any(not isinstance(value, str) or not value for value in values)
                or default not in values
            ):
                raise _fail(f"choice option {name} needs an allowed named default")
            option_values = tuple(values)
        else:
            raise _fail(f"option {name} has unsupported kind {kind!r}")
        options[name] = GraphicsOption(
            name=name,
            label=_require_string(raw, "label"),
            description=_require_string(raw, "description"),
            kind=kind,
            default=default,
            values=option_values,
            restart_required=raw.get("restart_required", True),
        )

    raw_host_lanes = data.get("host_vulkan_lanes")
    if not isinstance(raw_host_lanes, dict) or not raw_host_lanes:
        raise _fail("host_vulkan_lanes must be a non-empty table")
    host_vulkan_lanes: dict[str, HostVulkanLaneDefinition] = {}
    for name, raw in raw_host_lanes.items():
        if not isinstance(name, str) or not name or not isinstance(raw, dict):
            raise _fail("each host Vulkan lane must be a named table")
        raw_manifests = raw.get("artifact_manifests", [])
        if not isinstance(raw_manifests, list):
            raise _fail(f"host Vulkan lane {name} artifact_manifests must be an array")
        manifests: list[ArtifactManifest] = []
        for item in raw_manifests:
            if not isinstance(item, dict):
                raise _fail(f"host Vulkan lane {name} has an invalid artifact manifest")
            manifests.append(
                ArtifactManifest(
                    base=_require_string(item, "base"),
                    manifest=_require_string(item, "manifest"),
                )
            )
        manifest = raw.get("manifest")
        manifest_driver = raw.get("manifest_driver")
        if manifest is not None and (not isinstance(manifest, str) or not manifest):
            raise _fail(f"host Vulkan lane {name} has an invalid manifest")
        if manifest_driver is not None and (
            not isinstance(manifest_driver, str) or not manifest_driver
        ):
            raise _fail(f"host Vulkan lane {name} has an invalid manifest_driver")
        if (manifest is None) != (manifest_driver is None):
            raise _fail(f"host Vulkan lane {name} must pair manifest and manifest_driver")
        host_vulkan_lanes[name] = HostVulkanLaneDefinition(
            name=name,
            driver_name=_require_string(raw, "driver_name"),
            library=_require_string(raw, "library"),
            library_directories=_string_list(raw, "library_directories", required=True),
            manifest=manifest,
            manifest_driver=manifest_driver,
            artifact_manifests=tuple(manifests),
            identity_artifacts=_string_list(raw, "identity_artifacts", required=True),
        )

    raw_contracts = data.get("qualification_contracts", {})
    if not isinstance(raw_contracts, dict):
        raise _fail("qualification_contracts must be a table")
    qualification_contracts: dict[str, QualificationCapabilityContract] = {}
    for name, raw in raw_contracts.items():
        if not isinstance(name, str) or not name or not isinstance(raw, dict):
            raise _fail("each qualification contract must be a named table")
        raw_limits = raw.get("minimum_vulkan_limits", {})
        if not isinstance(raw_limits, dict) or any(
            not isinstance(limit, str)
            or not limit
            or not isinstance(value, int)
            or isinstance(value, bool)
            or value < 0
            for limit, value in raw_limits.items()
        ):
            raise _fail(f"qualification contract {name} has invalid minimum_vulkan_limits")
        minimum_vulkan_api = raw.get("minimum_vulkan_api")
        if not isinstance(minimum_vulkan_api, str) or not minimum_vulkan_api:
            raise _fail(f"qualification contract {name} needs minimum_vulkan_api")
        qualification_contracts[name] = QualificationCapabilityContract(
            minimum_vulkan_api=minimum_vulkan_api,
            vulkan_features=_string_list(raw, "vulkan_features"),
            vulkan_extensions=_string_list(raw, "vulkan_extensions"),
            vulkan_properties=_string_list(raw, "vulkan_properties"),
            minimum_vulkan_limits=tuple(sorted(raw_limits.items())),
            backend_features=_string_list(raw, "backend_features"),
        )

    raw_stacks = data.get("stacks")
    if not isinstance(raw_stacks, list) or not raw_stacks:
        raise _fail("stacks must be a non-empty array")
    backends: dict[str, GameBackend] = {}
    for raw in raw_stacks:
        if not isinstance(raw, dict):
            raise _fail("each stack must be a table")
        name = _require_string(raw, "id")
        if name in backends:
            raise _fail(f"stack {name!r} appears more than once")
        status = _require_string(raw, "status")
        if status not in {"stable", "experimental", "diagnostic"}:
            raise _fail(f"stack {name} has unsupported status {status!r}")
        option_names = raw.get("options", [])
        if not isinstance(option_names, list) or any(
            not isinstance(option, str) or option not in options for option in option_names
        ):
            raise _fail(f"stack {name} references an unknown option")
        host_vulkan_lane = _require_string(raw, "host_vulkan_lane")
        if host_vulkan_lane not in host_vulkan_lanes:
            raise _fail(f"stack {name} references unknown host Vulkan lane {host_vulkan_lane!r}")
        raw_requirements = raw.get("requirements")
        if not isinstance(raw_requirements, dict):
            raise _fail(f"stack {name} must declare requirements")
        raw_limits = raw_requirements.get("minimum_vulkan_limits", {})
        if not isinstance(raw_limits, dict) or any(
            not isinstance(limit, str)
            or not limit
            or not isinstance(value, int)
            or isinstance(value, bool)
            or value < 0
            for limit, value in raw_limits.items()
        ):
            raise _fail(f"stack {name} has invalid minimum_vulkan_limits")
        minimum_vulkan_api = raw_requirements.get("minimum_vulkan_api")
        if minimum_vulkan_api is not None and (
            not isinstance(minimum_vulkan_api, str) or not minimum_vulkan_api
        ):
            raise _fail(f"stack {name} has invalid minimum_vulkan_api")
        requirements = GraphicsRequirements(
            api_families=_string_list(raw_requirements, "api_families", required=True),
            main_bitness=_string_list(raw_requirements, "main_bitness", required=True),
            helper_bitness=_string_list(raw_requirements, "helper_bitness"),
            installer_bitness=_string_list(raw_requirements, "installer_bitness"),
            minimum_vulkan_api=minimum_vulkan_api,
            vulkan_features=_string_list(raw_requirements, "vulkan_features"),
            vulkan_extensions=_string_list(raw_requirements, "vulkan_extensions"),
            vulkan_properties=_string_list(raw_requirements, "vulkan_properties"),
            minimum_vulkan_limits=tuple(sorted(raw_limits.items())),
            backend_features=_string_list(raw_requirements, "backend_features"),
        )
        unavailable_reason = raw.get("unavailable_reason")
        api_blockers = raw.get("api_blockers", {})
        if not isinstance(api_blockers, dict) or any(
            api not in requirements.api_families or not isinstance(reason, str) or not reason.strip()
            for api, reason in api_blockers.items()
        ):
            raise _fail(f"stack {name} has invalid api_blockers")
        if unavailable_reason is not None and (
            not isinstance(unavailable_reason, str) or not unavailable_reason
        ):
            raise _fail(f"stack {name} has an invalid unavailable_reason")
        backends[name] = GameBackend(
            name=name,
            label=_require_string(raw, "label"),
            description=_require_string(raw, "description"),
            graphics_profile=_require_string(raw, "graphics_profile"),
            host_vulkan_lane=host_vulkan_lane,
            translator=_require_string(raw, "translator_label"),
            api_path=_require_string(raw, "translator"),
            transport=_require_string(raw, "transport_label"),
            transport_id=_require_string(raw, "transport"),
            host_driver=_require_string(raw, "host_driver"),
            host_target=_require_string(raw, "host_target"),
            status=status,
            backend=_require_string(raw, "backend"),
            launcher_contract=_require_string(raw, "launcher_contract"),
            requirements=requirements,
            option_names=tuple(option_names),
            launchable=raw.get("launchable", True),
            unavailable_reason=unavailable_reason,
            api_blockers=tuple(sorted(api_blockers.items())),
        )

    default_backend = _require_string(data, "default_stack")
    if default_backend not in backends:
        raise _fail("default_stack must name a stack")
    default_api_stacks = data.get("default_api_stacks", {})
    if not isinstance(default_api_stacks, dict):
        raise _fail("default_api_stacks must be a table")
    for api, name in default_api_stacks.items():
        stack = backends.get(name) if isinstance(name, str) else None
        if stack is None or not stack.launchable or api not in stack.requirements.api_families:
            raise _fail(f"default_api_stacks.{api} must name an implemented compatible stack")
    return GraphicsCatalogue(
        default_backend,
        backends,
        options,
        host_vulkan_lanes,
        qualification_contracts,
        default_api_stacks,
    )


def resolve_component_stack(
    catalogue: GraphicsCatalogue, api_path: str, transport: str, host_target: str
) -> GameBackend:
    """Return the single complete stack matching a component-level choice."""

    matches = [
        backend
        for backend in catalogue.backends.values()
        if (backend.api_path, backend.transport_id, backend.host_target)
        == (api_path, transport, host_target)
    ]
    if len(matches) != 1:
        raise ValueError(
            "unsupported graphics component combination: "
            f"api path {api_path}, transport {transport}, host target {host_target}"
        )
    return matches[0]
