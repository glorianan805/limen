"""Adapters from validation artifacts into the existing QualificationEvidence schema."""

from __future__ import annotations

from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import subprocess
from typing import Iterable


ROOT = Path(__file__).resolve().parents[1]
DEVELOPMENT_QUALIFICATION_ROOT = ROOT / "build/qualification-store"
QUALIFICATION_TOOL = ROOT / "target/debug/limen-qualification-tool"
CAPABILITIES_PREFIX = "LIMEN_CAPABILITIES_REPORT:"
INPUT_STAGE_PREFIX = "LIMEN_INPUT_STAGE:"
HEX64_RE = re.compile(r"[0-9a-fA-F]{64}\Z")
GAME_FAILURE_RE = re.compile(r"^LIMEN_PROTON_GAME_FAILED:([^\s]+)$", re.MULTILINE)
MIN_GAMEPLAY_SUSTAINED_MS = 10_000
KSL_MONO_EXCEPTION_RE = re.compile(
    r"dispatch_exception code=c0000005\b.*\baddr=0000000009d7e50c\b",
    re.IGNORECASE,
)


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def read_key_value_file(path: Path) -> dict[str, str]:
    values: dict[str, str] = {}
    if not path.is_file():
        return values
    for line in path.read_text(errors="replace").splitlines():
        key, separator, value = line.partition("=")
        if separator and key and value:
            values[key] = value
    return values


def capability_report(host_text: str) -> tuple[dict[str, object], str] | None:
    for line in host_text.splitlines():
        if not line.startswith(CAPABILITIES_PREFIX):
            continue
        payload = line.removeprefix(CAPABILITIES_PREFIX)
        try:
            document = json.loads(payload)
        except json.JSONDecodeError:
            return None
        if isinstance(document, dict):
            return document, sha256_bytes(payload.encode())
    return None


def marker_value(text: str, marker: str) -> str | None:
    prefix = marker + ":"
    for line in text.splitlines():
        if line.startswith(prefix):
            return line.removeprefix(prefix).strip().rstrip("\r")
    return None


def _ksl_mono_exception_continued(
    title_id: str,
    guest_text: str,
    *,
    window_mapped: bool,
    trace: dict[str, object],
) -> bool | None:
    """Classify only the exact, diagnosed KSl Mono SEH burst.

    ffffffff is Wine's trace rendering of the vectored handler's -1 return,
    i.e. EXCEPTION_CONTINUE_EXECUTION. A bare C0000005 is deliberately not
    whitelisted: this helper returns None for unrelated access violations and
    False when the exact diagnosed dispatch is present without the continuation
    and liveness evidence required by the KSl validation scenario.
    """

    if title_id.casefold() != "ksl-beta":
        return None
    lines = guest_text.splitlines()
    dispatches = [
        index for index, line in enumerate(lines) if KSL_MONO_EXCEPTION_RE.search(line)
    ]
    if not dispatches:
        return None
    for index in dispatches:
        tail = "\n".join(lines[index : index + 16])
        if not re.search(
            r"call_vectored_handlers handler at [0-9a-f]+ returned ffffffff\b",
            tail,
            re.IGNORECASE,
        ):
            return False
    thread_alive = any(
        re.search(r"\btid=\d+\s+comm=KSl Beta\.exe\b", line)
        for line in lines
    )
    actions_complete = (
        isinstance(trace.get("attempted"), int)
        and isinstance(trace.get("completed"), int)
        and int(trace["attempted"]) > 0
        and int(trace["attempted"]) == int(trace["completed"])
    )
    application_continued = bool(trace.get("application_state_changed")) or int(
        trace.get("sustained_visual_ms", 0)
    ) > 0
    return window_mapped and thread_alive and actions_complete and application_continued


def interaction_trace_summary(path: Path | None) -> dict[str, object]:
    result: dict[str, object] = {
        "attempted": 0,
        "completed": 0,
        "application_state_changed": False,
        "guest_input_consumed": False,
        "host_event_generated": False,
        "checkpoint_hashes": {},
        "qualification_roles": [],
        "sustained_visual_ms": 0,
    }
    if path is None or not path.is_file():
        return result
    attempted: set[int] = set()
    completed: set[int] = set()
    checkpoints: dict[str, str] = {}
    checkpoint_sequences: dict[str, int] = {}
    completed_input_sequences: list[int] = []
    completed_transitions: list[tuple[int, str]] = []
    qualification_roles: set[str] = set()
    sustained_visual_ms = 0
    for line in path.read_text(errors="replace").splitlines():
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(record, dict):
            continue
        sequence = record.get("sequence")
        action = record.get("action")
        status = record.get("status")
        if isinstance(sequence, int) and sequence >= 0 and status == "started":
            attempted.add(sequence)
        if isinstance(sequence, int) and sequence >= 0 and status == "completed":
            completed.add(sequence)
            if action in {
                "pointer-move",
                "pointer-move-relative",
                "pointer-move-guest",
                "pointer-click",
                "key-press",
                "key-release",
                "text-input",
            }:
                result["host_event_generated"] = True
                completed_input_sequences.append(sequence)
                detail = record.get("detail")
                if (
                    action == "pointer-move-guest"
                    and isinstance(detail, dict)
                    and detail.get("guest_cursor_feedback") is True
                ):
                    result["guest_input_consumed"] = True
            if action in {"capture", "wait-visual-state"}:
                detail = record.get("detail")
                if (
                    isinstance(detail, dict)
                    and isinstance(detail.get("checkpoint"), str)
                    and isinstance(detail.get("sha256"), str)
                ):
                    checkpoints[detail["checkpoint"]] = detail["sha256"]
                    checkpoint_sequences[detail["checkpoint"]] = sequence
            if action == "wait-visual-transition":
                detail = record.get("detail")
                if isinstance(detail, dict) and isinstance(detail.get("checkpoint"), str):
                    completed_transitions.append((sequence, detail["checkpoint"]))
            detail = record.get("detail")
            if isinstance(detail, dict):
                role = detail.get("qualification_role")
                if isinstance(role, str):
                    qualification_roles.add(role)
                roles = detail.get("qualification_roles")
                if isinstance(roles, list):
                    qualification_roles.update(
                        role for role in roles if isinstance(role, str)
                    )
                if action == "observe-visual-activity":
                    observed_ms = detail.get("observed_ms")
                    if isinstance(observed_ms, int) and observed_ms >= 0:
                        sustained_visual_ms = max(sustained_visual_ms, observed_ms)
    result["application_state_changed"] = any(
        checkpoint in checkpoint_sequences
        and checkpoint_sequences[checkpoint] < input_sequence < transition_sequence
        for transition_sequence, checkpoint in completed_transitions
        for input_sequence in completed_input_sequences
    )
    result["attempted"] = len(attempted)
    result["completed"] = len(completed)
    result["checkpoint_hashes"] = checkpoints
    result["qualification_roles"] = sorted(qualification_roles)
    result["sustained_visual_ms"] = sustained_visual_ms
    return result


def input_stage_evidence(host_text: str, interaction_trace: Path | None = None) -> list[str]:
    stages: set[str] = set()
    trace = interaction_trace_summary(interaction_trace)
    if interaction_trace is not None and not trace["host_event_generated"]:
        # Trace-enabled qualification runs can see incidental AppKit events from
        # focus changes, modifier cleanup, or the player's real pointer. Do not
        # attribute those events to the deterministic validation script unless
        # the script actually completed a host-input action.
        return []
    if trace["host_event_generated"]:
        stages.add("host-event-generated")
    if trace["application_state_changed"]:
        # A transition checkpoint is deliberately defined as an application
        # response after the scripted input sequence. If the application state
        # changed, the guest/application necessarily consumed at least one of
        # those delivered events. Host-side virtio delivery alone never earns
        # this stage.
        stages.add("application-state-changed")
    if trace["guest_input_consumed"] or trace["application_state_changed"]:
        stages.add("guest-consumed")
    mappings = {
        "appkit-accepted": "app-kit-accepted",
        # Native trace markers retain the historical executable name, while
        # the persisted enum follows the product name.
        "limen-translated": "limen-translated",
        "limen-translated": "limen-translated",
        "virtio-input-queued": "virtio-input-queued",
        # `virtio-input-delivered` means the device placed the event on the
        # guest's used ring. It is stronger than queued, but is not evidence
        # that Xorg/the application consumed it, so keep the typed stage at the
        # host-side `virtio-input-queued` boundary.
        "virtio-input-delivered": "virtio-input-queued",
    }
    for line in host_text.splitlines():
        if not line.startswith(INPUT_STAGE_PREFIX):
            continue
        stage = line.removeprefix(INPUT_STAGE_PREFIX).split(":", 1)[0]
        if stage == "appkit-accepted" and "event=NSEventType(13)" in line:
            # Historical trace builds logged AppKit housekeeping events before
            # filtering to keyboard/pointer classes. They are not input proof.
            continue
        mapped = mappings.get(stage)
        if mapped:
            stages.add(mapped)
    return sorted(stages)


def fsck_evidence(path: Path) -> dict[str, object]:
    if not path.is_file():
        return {"result": "not-observed", "checked_read_only": False, "repair_required": False}
    text = path.read_text(errors="replace")
    from ext4_image import diagnostic_reasons
    verdict_path = path.with_suffix(path.suffix + ".verdict.json")
    try:
        verdict = json.loads(verdict_path.read_text())
    except (OSError, ValueError):
        verdict = {}
    reasons = diagnostic_reasons(text.replace(str(verdict.get("image", "\x00")), "[image]"))
    # A historical log alone can't prove the superblock of the checked image.
    bad = bool(reasons) or verdict.get("clean") is not True or verdict.get("raw_exit_status") != 0
    return {
        "result": "failed" if bad else "passed",
        "checked_read_only": True,
        "repair_required": bad,
        "disk_verdict": verdict,
        "diagnostic_reasons": reasons,
    }


def current_component_identity() -> tuple[dict[str, str], dict[str, str]]:
    revisions: dict[str, str] = {}
    patches: dict[str, str] = {}
    proton = read_key_value_file(ROOT / "build/runtime/proton-arm64/build.lock")
    for source, destination in (
        ("proton_revision", "proton"),
        ("fex_revision", "proton-fex"),
    ):
        value = proton.get(source)
        if value:
            revisions[destination] = value
    for key, value in proton.items():
        if key.endswith("_patch_sha256") and HEX64_RE.fullmatch(value):
            patches[f"proton:{key}"] = value.lower()

    venus = read_key_value_file(ROOT / "build/runtime/venus-guest/build.lock")
    if venus.get("mesa_revision"):
        revisions["venus"] = venus["mesa_revision"]
    neptune = read_key_value_file(ROOT / "build/runtime/neptune-arm64ec/build.lock")
    if neptune.get("virtio_win_mesa_revision"):
        revisions["neptune"] = neptune["virtio_win_mesa_revision"]
    return revisions, patches


def verified_host_vulkan_identity(
    resolution: dict[str, object],
) -> tuple[dict[str, str], dict[str, str]]:
    """Recover exact host-driver revisions/patches only from a recorded build input.

    The working tree can be concurrently dirty. We therefore refuse to attach
    patch identities unless the immutable build-input file still hashes to the
    exact value captured in the run's resolved configuration.
    """

    lane = resolution.get("host_vulkan_lane")
    if not isinstance(lane, dict):
        return {}, {}
    artifacts = lane.get("artifacts")
    if not isinstance(artifacts, dict):
        return {}, {}
    relative = "build/runtime/moltenvk/build.inputs"
    expected = artifacts.get(relative)
    path = ROOT / relative
    if (
        not isinstance(expected, str)
        or not HEX64_RE.fullmatch(expected)
        or not path.is_file()
        or sha256_file(path) != expected.lower()
    ):
        return {}, {}
    lines = [line.strip() for line in path.read_text(errors="replace").splitlines()]
    revisions: dict[str, str] = {}
    if lines and re.fullmatch(r"[0-9a-fA-F]{40}", lines[0]):
        revisions["moltenvk"] = lines[0].lower()
    if len(lines) > 1 and re.fullmatch(r"[0-9a-fA-F]{40}", lines[1]):
        revisions["spirv-cross"] = lines[1].lower()
    patch_digests = [line.lower() for line in lines[2:] if HEX64_RE.fullmatch(line)]
    patch_names = sorted((ROOT / "patches/moltenvk").glob("*.patch"))
    patches = {
        f"moltenvk:{patch_names[index].name}": digest
        for index, digest in enumerate(patch_digests)
        if index < len(patch_names)
    }
    return revisions, patches


def runtime_execution_from_logs(
    guest_text: str,
    artifact_hashes: dict[str, str] | None = None,
) -> dict[str, object]:
    hashes = {
        name: digest.lower()
        for name, digest in (artifact_hashes or {}).items()
        if name and isinstance(digest, str) and HEX64_RE.fullmatch(digest)
    }
    proton_fex = marker_value(guest_text, "LIMEN_PROTON_FEX_VERSION")
    effective_tso = marker_value(guest_text, "LIMEN_PROTON_FEX_GPR_TSO")
    if marker_value(guest_text, "LIMEN_PROTON_DXVK_SHA256"):
        hashes.setdefault("translator:d3d11.dll", marker_value(guest_text, "LIMEN_PROTON_DXVK_SHA256"))
    if marker_value(guest_text, "LIMEN_PROTON_DXMT_SHA256"):
        hashes.setdefault("translator:neptune-d3d11.dll", marker_value(guest_text, "LIMEN_PROTON_DXMT_SHA256"))
    if marker_value(guest_text, "LIMEN_PROTON_VKD3D_D3D12_SHA256"):
        hashes.setdefault("translator:d3d12.dll", marker_value(guest_text, "LIMEN_PROTON_VKD3D_D3D12_SHA256"))
    return {
        "proton_identity": "proton-11.0-2c" if "Proton:" in guest_text else None,
        "wine_identity": marker_value(guest_text, "LIMEN_PROTON_UNIX_WINE"),
        "fex_identity": proton_fex,
        "fex_effective_mode": effective_tso,
        "artifact_hashes": hashes,
    }


def write_evidence(evidence: dict[str, object]) -> None:
    """Write to the one authoritative development QualificationStore root."""
    # The tool is intentionally tiny and Cargo's incremental no-op is cheap.
    # Always refresh it so a validation run cannot write through a stale binary
    # after the QualificationEvidence schema/promotion policy changed.
    subprocess.run(
        [
            "cargo",
            "build",
            "--quiet",
            "-p",
            "limen-core",
            "--bin",
            "limen-qualification-tool",
        ],
        cwd=ROOT,
        check=True,
    )
    subprocess.run(
        [str(QUALIFICATION_TOOL), "write", "--workspace-root", str(ROOT.resolve())],
        cwd=ROOT,
        input=json.dumps(evidence, sort_keys=True, separators=(",", ":")),
        text=True,
        check=True,
    )


def artifact_hash_subset(artifacts: dict[str, str], needles: Iterable[str]) -> dict[str, str]:
    selected: dict[str, str] = {}
    lowered = tuple(needle.casefold() for needle in needles)
    for name, digest in artifacts.items():
        if any(needle in name.casefold() for needle in lowered) and HEX64_RE.fullmatch(digest):
            selected[name] = digest.lower()
    return selected


def _validation_workload_hash(metadata: dict[str, object]) -> str:
    artifacts = metadata.get("artifacts")
    if isinstance(artifacts, dict):
        candidates = [
            (str(name), digest)
            for name, digest in artifacts.items()
            if isinstance(digest, str)
            and HEX64_RE.fullmatch(digest)
            and Path(str(name)).name.endswith(".exe")
            and any(
                token in Path(str(name)).name
                for token in (
                    "d3d11-smoke",
                    "d3d12-smoke",
                    "d3d9-smoke",
                    "d3d8-window",
                    "d3d9-window",
                    "d3d10-window",
                    "d3d11-window",
                )
            )
        ]
        if candidates:
            candidates.sort()
            return candidates[0][1].lower()
    return sha256_bytes(json.dumps(metadata, sort_keys=True, separators=(",", ":")).encode())


def build_validation_evidence(
    *,
    metadata: dict[str, object],
    guest_text: str,
    host_text: str,
    fsck_path: Path,
    cache_label: str,
    status: int,
    title_id: str | None = None,
    game_build: str | None = None,
    interaction_trace: Path | None = None,
) -> dict[str, object]:
    report = capability_report(host_text) or capability_report(guest_text)
    report_document: dict[str, object] = report[0] if report else {}
    report_hash = report[1] if report else sha256_bytes(b"capability-report-unavailable")
    runtime_bundle = report_document.get("runtime_bundle")
    if not isinstance(runtime_bundle, str) or not runtime_bundle:
        runtime_bundle = f"development-runtime:{metadata.get('guest_runtime_variant', 'unknown')}"

    requested_stack = str(metadata["backend"])
    expected_profile = str(metadata.get("graphics_profile", ""))
    observed_profile = marker_value(guest_text, "LIMEN_GRAPHICS_PROFILE")
    actual_stack = requested_stack if observed_profile == expected_profile else (
        observed_profile if observed_profile else "unknown"
    )
    outcome = "passed" if status == 0 and actual_stack == requested_stack else "failed"
    disk_health = fsck_evidence(fsck_path)
    # Lifecycle evidence is independent of graphics correctness. A blocked or
    # failing workload can still stop Wine/Xorg, remount the root read-only, and
    # reach guest SYSTEM_OFF cleanly; keep that fact without turning the
    # graphics outcome into a pass.
    shutdown_passed = (
        "LIMEN_RUNTIME_ROOT_READONLY" in guest_text
        and "completion: workload completed and guest powered off" in guest_text
    )

    workload_api = str(metadata.get("workload_api", "d3d11"))
    main_bitness = "x86" if metadata.get("workload_abi") == "i386" else "x86-64"
    if metadata.get("legacy_fixture"):
        correct_marker = "LIMEN_PROTON_LEGACY_OK"
    elif workload_api == "d3d12":
        correct_marker = "LIMEN_PROTON_D3D12_OK"
    elif workload_api == "d3d9":
        correct_marker = "LIMEN_PROTON_D3D9_OK"
    elif metadata.get("mode") == "ordering":
        correct_marker = "LIMEN_PROTON_ORDERING_OK"
    elif metadata.get("mode") == "window":
        correct_marker = "LIMEN_PROTON_WINDOW_OK"
    else:
        correct_marker = "LIMEN_PROTON_D3D11_OK"
    rendering_correct = status == 0 and correct_marker in guest_text
    launch_observed = any(
        marker in guest_text
        for marker in (
            "LIMEN_PROTON_LAUNCH:",
            "LIMEN_WINDOW_CREATE_DEVICE_BEGIN",
            "LIMEN_D3D8_CREATE_DEVICE_BEGIN",
            "LIMEN_D3D9_CREATE_DEVICE_BEGIN",
            "LIMEN_D3D10_CREATE_DEVICE_BEGIN",
        )
    )
    if rendering_correct:
        level = "smoke-tested"
    elif launch_observed:
        level = "launchable"
    else:
        level = "buildable"
    scope = "window-smoke" if metadata.get("mode") == "window" else "synthetic-correctness"
    if metadata.get("mode") == "benchmark" or metadata.get("window_benchmark"):
        scope = "sustained-synthetic"

    trace = interaction_trace_summary(interaction_trace)
    input_stages = input_stage_evidence(host_text, interaction_trace)
    resize_match = re.search(r"LIMEN_(?:D3D(?:8|9|10)_)?WINDOW_OK:.*?resizes=(\d+)", guest_text)
    resize_completed = int(resize_match.group(1)) if resize_match else 0
    compatibility: list[str] = []
    if rendering_correct:
        compatibility.append("rendering")
    if "guest-consumed" in input_stages:
        compatibility.append("input")
    if resize_completed:
        compatibility.append("resize-fullscreen")
    if shutdown_passed and disk_health["result"] == "passed":
        compatibility.append("shutdown-restart")
    if (
        "LIMEN_MIXED_BITNESS_OK:parent=x86-64 child=x86" in guest_text
        and "LIMEN_INSTALLER_PATTERN_OK:bootstrap=x86-64 helper=x86 child_window=1" in guest_text
    ):
        compatibility.append("installers-helpers")

    revisions, patches = current_component_identity()
    artifacts = metadata.get("artifacts")
    artifact_needles = (
        (
            "d3d8.dll",
            "d3d9.dll",
            "d3d10.dll",
            "d3d10core.dll",
            "d3d11.dll",
            "wined3d.dll",
            "dxgi.dll",
            "virglrenderer",
            "render_server",
            "angle/",
            "epoxy-angle",
            "libarm64ecfex",
            "libwow64fex",
            "files/bin-arm64/wine",
        )
        if requested_stack.startswith("wined3d")
        else (
            "d3d11.dll",
            "d3d12.dll",
            "dxgi.dll",
            "libvulkan_virtio",
            "virtio_icd",
            "moltenvk",
            "virglrenderer",
            "render_server",
            "libdxmt",
            "nptunix",
            "libarm64ecfex",
            "libwow64fex",
            "wine",
        )
    )
    artifact_hashes = artifact_hash_subset(
        artifacts if isinstance(artifacts, dict) else {},
        artifact_needles,
    )
    runtime_execution = runtime_execution_from_logs(guest_text, artifact_hashes)
    stable = (
        outcome == "passed"
        and rendering_correct
        and shutdown_passed
        and disk_health["result"] == "passed"
        and "accelerated graphics session failed" not in host_text
        and "renderer worker" not in host_text.casefold()
    )
    display_width = int(metadata.get("display_width", 1280))
    display_height = int(metadata.get("display_height", 720))
    scale_milli = int(metadata.get("display_scale_milli", 2000))
    configuration_id = str(metadata["configuration_id"])
    resolved_title = title_id or f"validation-{workload_api}-{metadata.get('mode', 'run')}"
    resolved_build = game_build or _validation_workload_hash(metadata)
    return {
        "schema_version": 1,
        "title_id": resolved_title,
        "game_build": resolved_build,
        "api": workload_api,
        "main_bitness": main_bitness,
        "helper_bitness": list(metadata.get("helper_bitness", [])),
        "installer_bitness": list(metadata.get("installer_bitness", [])),
        "stack_id": requested_stack,
        "configuration_id": configuration_id,
        "requested_stack_id": requested_stack,
        "actual_stack_id": actual_stack,
        "runtime_manifest_id": runtime_bundle,
        "guest_capability_report_sha256": report_hash,
        "component_revisions": revisions,
        "local_patch_hashes": patches,
        "display_geometry": {
            "width_px": display_width,
            "height_px": display_height,
            "scale_milli": scale_milli,
            "fullscreen": bool(metadata.get("fullscreen", False)),
        },
        "frame_pacing_policy": (
            f"refresh-60;drawable-count-{metadata.get('drawable_count', 3)};"
            f"window-benchmark-{bool(metadata.get('window_benchmark'))}"
        ),
        "cache_state": {
            "prefix": cache_label,
            "shader": cache_label,
            "jit": str(metadata.get("fex_cache_mode", "unknown")),
        },
        "outcome": outcome,
        "level": level,
        "scope": scope,
        "recorded_at_utc": utc_now(),
        "rendering_correct": rendering_correct,
        "stable": stable,
        "quality_profile": None,
        "compatibility": compatibility,
        "workarounds": [],
        "runtime_execution": runtime_execution,
        "lifecycle": {
            "process_started": "LIMEN_PROTON_LAUNCH:" in guest_text,
            "window_mapped": any(
                marker in guest_text
                for marker in (
                    "LIMEN_WINDOW_CREATE_DEVICE_BEGIN",
                    "LIMEN_D3D8_CREATE_DEVICE_BEGIN",
                    "LIMEN_D3D9_CREATE_DEVICE_BEGIN",
                    "LIMEN_D3D10_CREATE_DEVICE_BEGIN",
                )
            ),
            "configuration_completed": False,
            "gameplay_scene_reached": False,
            "state_transition_observed": bool(trace["application_state_changed"]),
            "sustained_presentation_ms": 0,
            "controlled_exit": shutdown_passed,
            "restart_completed": cache_label == "warm" and shutdown_passed,
        },
        "input": {
            "stages": input_stages,
            "actions_attempted": int(trace["attempted"]),
            "actions_completed": int(trace["completed"]),
            "diagnostic_direct_injection": False,
        },
        "resize": {"attempted": resize_completed, "completed": resize_completed},
        "shutdown": {
            "result": "passed" if shutdown_passed else "failed" if launch_observed else "not-observed",
            "guest_powered_off": "completion: workload completed and guest powered off" in guest_text,
            "runtime_root_readonly": "LIMEN_RUNTIME_ROOT_READONLY" in guest_text,
        },
        "disk_health": disk_health,
        "metrics_comparability": None,
        "metrics": None,
    }


def _nested_artifact_hashes(resolution: dict[str, object]) -> dict[str, str]:
    result: dict[str, str] = {}
    for section in ("guest_artifacts", "host_artifacts"):
        artifacts = resolution.get(section)
        if not isinstance(artifacts, dict):
            continue
        for name, value in artifacts.items():
            if not isinstance(value, dict):
                continue
            digest = value.get("sha256")
            if isinstance(digest, str) and HEX64_RE.fullmatch(digest):
                result[f"{section}:{name}"] = digest.lower()
    host_lane = resolution.get("host_vulkan_lane")
    if isinstance(host_lane, dict):
        library = host_lane.get("library")
        if isinstance(library, dict):
            digest = library.get("sha256")
            if isinstance(digest, str) and HEX64_RE.fullmatch(digest):
                result["host_vulkan_lane:library"] = digest.lower()
        artifacts = host_lane.get("artifacts")
        if isinstance(artifacts, dict):
            for name, digest in artifacts.items():
                if isinstance(digest, str) and HEX64_RE.fullmatch(digest):
                    result[f"host_vulkan_lane:{name}"] = digest.lower()
    return result


def _actual_game_stack(
    requested: str,
    expected_profile: str,
    guest_text: str,
    host_text: str,
) -> str:
    if marker_value(guest_text, "LIMEN_GRAPHICS_PROFILE") != expected_profile:
        return "unknown"
    if requested == "dxmt":
        if marker_value(guest_text, "LIMEN_PROTON_DXMT_SHA256") and "libdxmt-native.dylib" in host_text:
            return requested
        return "unknown"
    if requested.startswith("dxvk-"):
        if not marker_value(guest_text, "LIMEN_PROTON_DXVK_SHA256"):
            return "unknown"
        if requested == "dxvk-moltenvk" and "using explicit Vulkan library:" in host_text:
            return requested if "libMoltenVK.dylib" in host_text else "unknown"
        if requested == "dxvk-kosmickrisp" and "using explicit Vulkan library:" in host_text:
            return requested if "kosmickrisp" in host_text.casefold() else "unknown"
        return requested
    if requested.startswith("wined3d-"):
        return requested if "LIMEN_WINED3D_LOADED" in guest_text else "unknown"
    return "unknown"


def _source_game_bitness(state: dict[str, object]) -> str | None:
    source = state.get("source_exe")
    if not isinstance(source, str) or not source:
        return None
    path = Path(source)
    if not path.is_file():
        return None
    try:
        description = subprocess.check_output(
            ["file", "-b", str(path)], text=True, timeout=10
        ).strip()
    except (OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired):
        return None
    lowered = description.casefold()
    if "pe32+" in lowered and ("x86-64" in lowered or "x86_64" in lowered):
        return "x86-64"
    if "pe32" in lowered and "pe32+" not in lowered:
        return "x86"
    return None


def _guest_application_window_mapped(guest_text: str) -> bool:
    if "LIMEN_PROTON_STALL_X11_TREE_BEGIN" not in guest_text:
        return False
    for line in guest_text.splitlines():
        if '"steam_app_' not in line:
            continue
        match = re.search(r"\)\s+(\d+)x(\d+)\+", line)
        if match and int(match.group(1)) >= 64 and int(match.group(2)) >= 64:
            return True
    return False


def build_game_evidence(
    *,
    state: dict[str, object],
    title_id: str,
    game_build: str,
    api: str,
    guest_text: str,
    host_text: str,
    fsck_path: Path,
    status: int,
    interaction_trace: Path | None = None,
    scope: str = "window-smoke",
    sustained_presentation_ms: int = 0,
    known_rendering_correct: bool | None = None,
    known_state_transition: bool | None = None,
    known_configuration_completed: bool | None = None,
    known_gameplay_scene_reached: bool | None = None,
    restarted_existing_state: bool = False,
) -> dict[str, object]:
    resolution = state.get("backend_resolution")
    configuration = state.get("resolved_configuration")
    if not isinstance(resolution, dict) or not isinstance(configuration, dict):
        raise ValueError("game state lacks backend resolution/configuration")
    requested_stack = str(state.get("launcher_backend", configuration.get("backend", "")))
    expected_profile = str(resolution.get("graphics_profile", ""))
    actual_stack = _actual_game_stack(requested_stack, expected_profile, guest_text, host_text)
    report = capability_report(host_text) or capability_report(guest_text)
    report_document: dict[str, object] = report[0] if report else {}
    report_hash = report[1] if report else sha256_bytes(b"capability-report-unavailable")
    runtime_bundle = report_document.get("runtime_bundle")
    if not isinstance(runtime_bundle, str) or not runtime_bundle:
        runtime_bundle = "development-runtime:game"
    configuration_id = str(state.get("configuration_hash", ""))
    if not configuration_id:
        raise ValueError("game state lacks configuration_hash")

    trace = interaction_trace_summary(interaction_trace)
    checkpoint_hashes = trace["checkpoint_hashes"]
    checkpoints = checkpoint_hashes if isinstance(checkpoint_hashes, dict) else {}
    trace_roles_value = trace["qualification_roles"]
    trace_roles = (
        set(trace_roles_value)
        if isinstance(trace_roles_value, list)
        else set()
    )
    if sustained_presentation_ms <= 0:
        traced_sustained = trace["sustained_visual_ms"]
        if isinstance(traced_sustained, int):
            sustained_presentation_ms = max(0, traced_sustained)
    input_stages = input_stage_evidence(host_text, interaction_trace)
    configuration_completed = (
        bool(known_configuration_completed)
        if known_configuration_completed is not None
        else "configuration-completed" in trace_roles
    )
    gameplay_scene = (
        bool(known_gameplay_scene_reached)
        if known_gameplay_scene_reached is not None
        else "gameplay-scene" in trace_roles
    )
    state_transition = (
        known_state_transition
        if known_state_transition is not None
        else (
            "gameplay-input-response" in trace_roles
            if scope == "gameplay"
            else bool(trace["application_state_changed"])
        )
    )
    process_started = "LIMEN_PROTON_LAUNCH:" in guest_text
    captured_visible_state = bool(checkpoints)
    window_mapped = process_started and _guest_application_window_mapped(guest_text)
    # A checkpoint proves that pixels existed, not that those pixels were
    # correct. Correct rendering is a semantic observation supplied only by a
    # trusted ingest/review path, never inferred from a successful screenshot.
    rendering_correct = (
        bool(known_rendering_correct)
        if known_rendering_correct is not None
        else "rendering-correct" in trace_roles
    )
    disk_health = fsck_evidence(fsck_path)
    powered_off = any(
        line.startswith("completion:") and "guest powered off" in line
        for line in guest_text.splitlines()
    )
    root_readonly = "LIMEN_RUNTIME_ROOT_READONLY" in guest_text
    shutdown_result = "passed" if powered_off and root_readonly else "failed"
    controlled_validation_stop = (
        interaction_trace is not None
        and "LIMEN_PROTON_GAME_CONTROLLED_SHUTDOWN" in guest_text
    )
    failure_codes = GAME_FAILURE_RE.findall(guest_text)
    controlled_stop_failure_only = (
        bool(failure_codes)
        and controlled_validation_stop
        and all(code in {"125", "250"} for code in failure_codes)
        and window_mapped
        and int(trace["attempted"]) > 0
        and int(trace["completed"]) == int(trace["attempted"])
    )
    application_failed = bool(failure_codes) and not controlled_stop_failure_only
    ksl_mono_exception_continued = _ksl_mono_exception_continued(
        title_id,
        guest_text,
        window_mapped=window_mapped,
        trace=trace,
    )
    if ksl_mono_exception_continued is False:
        application_failed = True
    outcome = (
        "passed"
        if status == 0
        and not application_failed
        and actual_stack == requested_stack
        and disk_health["result"] == "passed"
        else "failed"
    )
    stable = (
        outcome == "passed"
        and rendering_correct
        and sustained_presentation_ms > 0
        and powered_off
        and root_readonly
        and "accelerated graphics session failed" not in host_text
        and "renderer worker" not in host_text.casefold()
    )

    revisions, patches = current_component_identity()
    host_revisions, host_patches = verified_host_vulkan_identity(resolution)
    revisions.update(host_revisions)
    patches.update(host_patches)
    backend_key = {
        "dxmt": "neptune-dxmt",
        "dxvk-moltenvk": "venus-molten-vk",
        "dxvk-kosmickrisp": "venus-kosmickrisp",
        "wined3d-gl": "virgl-angle",
        "wined3d-zink-kosmickrisp": "venus-kosmickrisp",
    }.get(requested_stack)
    backends = report_document.get("backends")
    if backend_key and isinstance(backends, dict):
        reported_backend = backends.get(backend_key)
        if isinstance(reported_backend, dict):
            implementation = reported_backend.get("implementation_version")
            if isinstance(implementation, str) and implementation:
                revisions[backend_key] = implementation
    artifacts = _nested_artifact_hashes(resolution)
    runtime_execution = runtime_execution_from_logs(guest_text, artifacts)
    display = configuration.get("display")
    display = display if isinstance(display, dict) else {}
    execution = configuration.get("execution")
    execution = execution if isinstance(execution, dict) else {}
    compatibility: list[str] = []
    if rendering_correct:
        compatibility.append("rendering")
    if "guest-consumed" in input_stages:
        compatibility.append("input")
    if powered_off and disk_health["result"] == "passed":
        compatibility.append("shutdown-restart")
    scale = 2000 if display.get("retina_scale") == "retina" else 1000
    workload_abi = marker_value(guest_text, "LIMEN_PROTON_WORKLOAD_ABI")
    if workload_abi in ("i386", "x86"):
        main_bitness = "x86"
    elif workload_abi in ("x86_64", "x86-64", "amd64"):
        main_bitness = "x86-64"
    else:
        main_bitness = _source_game_bitness(state)
        if main_bitness is None:
            raise ValueError(
                "game run did not report a supported workload ABI and source executable "
                f"bitness could not be established: {workload_abi!r}"
            )

    gameplay_qualified = (
        scope == "gameplay"
        and outcome == "passed"
        and rendering_correct
        and stable
        and gameplay_scene
        and state_transition
        and sustained_presentation_ms >= MIN_GAMEPLAY_SUSTAINED_MS
        and "application-state-changed" in input_stages
        and shutdown_result == "passed"
        and disk_health["result"] == "passed"
    )
    if gameplay_qualified:
        level = "gameplay-qualified"
    elif rendering_correct:
        level = "smoke-tested"
    elif process_started:
        level = "launchable"
    else:
        level = "buildable"
    return {
        "schema_version": 1,
        "title_id": title_id,
        "game_build": game_build,
        "api": api,
        "main_bitness": main_bitness,
        "helper_bitness": [],
        "installer_bitness": [],
        "stack_id": requested_stack,
        "configuration_id": configuration_id,
        "requested_stack_id": requested_stack,
        "actual_stack_id": actual_stack,
        "runtime_manifest_id": runtime_bundle,
        "guest_capability_report_sha256": report_hash,
        "component_revisions": revisions,
        "local_patch_hashes": patches,
        "display_geometry": {
            "width_px": int(display.get("width", 1280)),
            "height_px": int(display.get("height", 720)),
            "scale_milli": scale,
            "fullscreen": bool(display.get("fullscreen", False)),
        },
        "frame_pacing_policy": (
            f"refresh-{display.get('refresh_hz', 60)};drawable-count-{execution.get('drawable_count', 3)};"
            f"resize-{display.get('resize_policy', 'unknown')}"
        ),
        "cache_state": {
            "prefix": "game-state",
            "shader": "game-state",
            "jit": str(configuration.get("fex_cache_mode", "unknown")),
        },
        "outcome": outcome,
        "level": level,
        "scope": scope,
        "recorded_at_utc": utc_now(),
        "rendering_correct": rendering_correct,
        "stable": stable,
        "quality_profile": None,
        "compatibility": compatibility,
        "workarounds": [],
        "runtime_execution": runtime_execution,
        "lifecycle": {
            "process_started": process_started,
            "window_mapped": window_mapped,
            "configuration_completed": configuration_completed,
            "gameplay_scene_reached": gameplay_scene,
            "state_transition_observed": state_transition,
            "sustained_presentation_ms": max(0, sustained_presentation_ms),
            "controlled_exit": powered_off and root_readonly,
            "restart_completed": bool(
                restarted_existing_state
                and process_started
                and powered_off
                and outcome == "passed"
            ),
        },
        "input": {
            "stages": input_stages,
            "actions_attempted": int(trace["attempted"]),
            "actions_completed": int(trace["completed"]),
            "diagnostic_direct_injection": False,
        },
        "resize": {"attempted": 0, "completed": 0},
        "shutdown": {
            "result": shutdown_result,
            "guest_powered_off": powered_off,
            "runtime_root_readonly": root_readonly,
        },
        "disk_health": disk_health,
        "metrics_comparability": None,
        "metrics": None,
    }
