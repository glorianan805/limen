#!/usr/bin/env python3
"""Convert one Limen benchmark log and host sample stream into run JSON."""

from __future__ import annotations

import argparse
import json
import math
import re
from pathlib import Path


FRAME_RE = re.compile(
    r"^LIMEN_FRAME index=(\d+) frame_ns=(\d+) render_ns=(\d+)(?: present_ns=(\d+))?$",
    re.MULTILINE,
)
PRESENT_RE = re.compile(r"flush_to_present_callback_us=(\d+)")
ARCH_RE = re.compile(r"^(LIMEN_[A-Z0-9_]+):(.*)$", re.MULTILINE)

DEFAULT_TRANSLATORS = {
    "neptune-dxmt": "dxmt",
    "venus-molten-vk": "dxvk",
    "venus-kosmickrisp": "dxvk",
    "virgl-angle": "wined3d",
    "zink-venus-molten-vk": "native-opengl",
    "zink-venus-kosmickrisp": "native-opengl",
    "llvmpipe": "native-opengl",
    "lavapipe": "native-vulkan",
}


def default_translator(backend: str) -> str:
    return DEFAULT_TRANSLATORS[backend]


def parse_arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--log", type=Path, required=True)
    parser.add_argument("--host-log", type=Path)
    parser.add_argument("--samples", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--run-id", required=True)
    parser.add_argument(
        "--configuration-id",
        help=(
            "canonical resolved-configuration hash shared with the launch "
            "metadata; cache state is deliberately not part of this identity"
        ),
    )
    parser.add_argument("--cache-state", choices=("cold", "warm"), required=True)
    parser.add_argument(
        "--backend",
        choices=(
            "neptune-dxmt",
            "venus-molten-vk",
            "venus-kosmickrisp",
            "virgl-angle",
            "zink-venus-molten-vk",
            "zink-venus-kosmickrisp",
            "llvmpipe",
            "lavapipe",
        ),
        default="venus-molten-vk",
    )
    parser.add_argument(
        "--translator",
        choices=(
            "dxmt",
            "dxvk",
            "vkd3d-proton",
            "wined3d",
            "native-vulkan",
            "native-opengl",
        ),
    )
    parser.add_argument("--exit-status", type=int, required=True)
    parser.add_argument("--power-note")
    parser.add_argument("--profile-id", default="limen-d3d11-loop")
    parser.add_argument("--runtime-bundle", required=True)
    parser.add_argument("--workload-marker", default="LIMEN_D3D11_LOOP_OK")
    parser.add_argument("--proton-marker", default="LIMEN_PROTON_BENCHMARK_OK")
    parser.add_argument("--presented-window", action="store_true")
    return parser.parse_args()


def parse_host_samples(path: Path) -> list[dict[str, float | int | None]]:
    samples: list[dict[str, float | int | None]] = []
    for line_number, line in enumerate(path.read_text().splitlines(), 1):
        if not line.strip():
            continue
        fields = line.split("\t")
        if len(fields) != 6:
            raise ValueError(f"{path}:{line_number}: expected six tab-separated fields")
        elapsed, vmm_cpu, renderer_cpu, resident, memory_available, power = fields
        samples.append(
            {
                "elapsed_ms": float(elapsed),
                "vmm_cpu_percent": float(vmm_cpu),
                "renderer_cpu_percent": float(renderer_cpu),
                "resident_memory_bytes": int(resident),
                "memory_available_percent": (
                    None if memory_available == "-" else float(memory_available)
                ),
                "package_power_watts": None if power == "-" else float(power),
            }
        )
    for sample in samples:
        for key, value in sample.items():
            if value is not None and (not math.isfinite(value) or value < 0):
                raise ValueError(f"invalid {key}: {value}")
        available = sample["memory_available_percent"]
        if available is not None and available > 100:
            raise ValueError("memory availability exceeds 100 percent")
    return samples


def parse_samples(path: Path | None) -> list[dict[str, float | int | None]]:
    if path is None:
        return []
    return [
        {"offset_ms": sample.pop("elapsed_ms"), **sample}
        for sample in parse_host_samples(path)
    ]


def parse_frames(log: str) -> tuple[list[dict[str, float | int | None]], list[str]]:
    frames = sorted(
        (
            {
                "index": int(index),
                "frame_ms": int(frame_ns) / 1_000_000,
                "render_ms": int(render_ns) / 1_000_000,
                "present_call_ms": (
                    None if present_ns == "" else int(present_ns) / 1_000_000
                ),
            }
            for index, frame_ns, render_ns, present_ns in FRAME_RE.findall(log)
        ),
        key=lambda sample: int(sample["index"]),
    )
    errors = []
    for position, sample in enumerate(frames):
        if sample["index"] != position:
            errors.append(
                f"expected frame index {position}, observed {sample['index']}"
            )
    return frames, errors


def main() -> int:
    arguments = parse_arguments()
    log = arguments.log.read_text(errors="replace").replace("\r", "")
    host_log = (
        arguments.host_log.read_text(errors="replace").replace("\r", "")
        if arguments.host_log
        else log
    )
    frames, frame_errors = parse_frames(log)

    failures: list[dict[str, str]] = []
    if arguments.exit_status != 0:
        failures.append(
            {
                "stage": "vmm",
                "message": f"Limen VMM exited with status {arguments.exit_status}",
            }
        )
    if len(frames) != 600 or frame_errors:
        detail = f"; {frame_errors[0]}" if frame_errors else ""
        failures.append(
            {
                "stage": "workload",
                "message": f"expected 600 contiguous frame samples, found {len(frames)}{detail}",
            }
        )
    workload_present = arguments.workload_marker in log
    if (
        arguments.workload_marker == "LIMEN_D3D11_LOOP_OK"
        and "LIMEN_D3D11_LOOP_END" in log
    ):
        workload_present = True
    if not workload_present:
        failures.append(
            {
                "stage": "workload",
                "message": f"workload success marker is missing: {arguments.workload_marker}",
            }
        )
    if arguments.proton_marker not in log:
        failures.append(
            {
                "stage": "proton",
                "message": f"Proton success marker is missing: {arguments.proton_marker}",
            }
        )
    if "LIMEN_RUNTIME_COMPLETE" not in log:
        failures.append(
            {"stage": "guest", "message": "guest completion marker is missing"}
        )

    architectures = {}
    for key, value in ARCH_RE.findall(log):
        if key == "LIMEN_RUNTIME_ARCH":
            architectures["guest_kernel"] = value.strip()
        elif key == "LIMEN_PROTON_WORKLOAD":
            architectures["workload"] = value.strip()
        elif key == "LIMEN_PROTON_UNIX_WINE":
            architectures["wine_unix"] = value.strip()
        elif key == "LIMEN_PROTON_WINDOWS_NTDLL":
            architectures["wine_windows_system"] = value.strip()
        elif key == "LIMEN_PROTON_DXVK_ABI":
            architectures["dxvk"] = value.strip()
        elif key == "LIMEN_PROTON_DXMT_ABI":
            architectures["dxmt"] = value.strip()
        elif key == "LIMEN_PROTON_WINED3D_ABI":
            architectures["wined3d"] = value.strip()
        elif key == "LIMEN_EXECUTION_PATH":
            architectures["active_path"] = value.strip()

    markers = dict(ARCH_RE.findall(log))
    translator = arguments.translator or default_translator(arguments.backend)
    notes = [
        "Host executable identities and artifact hashes are recorded in adjacent inputs.json and *-processes.tsv, not inferred from the guest.",
        "Cold is guest-disk cache cold; host caches are not forcibly purged. RSS sums may double-count shared pages.",
        "Frame and render durations come from QueryPerformanceCounter inside the Windows workload.",
        "Host CPU can exceed 100 percent because macOS reports one hundred percent per logical core.",
    ]
    if translator == "dxvk":
        notes.extend(
            [
                f"DXVK variant: {markers.get('LIMEN_DXVK_VARIANT', 'unknown').strip()}",
                f"DXVK d3d11 SHA256: {markers.get('LIMEN_PROTON_DXVK_SHA256', 'unknown').strip()}",
            ]
        )
    elif translator == "dxmt":
        notes.append(
            f"DXMT/Neptune d3d11 SHA256: {markers.get('LIMEN_PROTON_DXMT_SHA256', 'unknown').strip()}"
        )
    elif translator == "wined3d":
        notes.extend(
            [
                f"WineD3D d3d11 SHA256: {markers.get('LIMEN_PROTON_WINED3D_D3D11_SHA256', 'unknown').strip()}",
                f"WineD3D core SHA256: {markers.get('LIMEN_PROTON_WINED3D_CORE_SHA256', 'unknown').strip()}",
            ]
        )
    if arguments.presented_window:
        notes.extend(
            [
                "Presented D3D11 swapchain workload using the guest KMS/Xorg/DRI3 path and Present(1, 0).",
                "Present-call time is CPU blocking duration of IDXGISwapChain::Present, not input-to-photon latency.",
                "Dropped display frames are not inferred from successful Present calls.",
            ]
        )
    else:
        notes.extend(
            [
                "Offscreen readback stress test, not presented game FPS. Host CPU sampling includes boot and shutdown.",
                "Dropped display frames are unmeasured for this offscreen workload; zero is not a presentation guarantee.",
            ]
        )
    if arguments.power_note:
        notes.append(arguments.power_note)

    run = {
        "schema_version": 1,
        "run_id": arguments.run_id,
        "configuration_id": arguments.configuration_id,
        "profile_id": arguments.profile_id,
        "runtime_bundle": arguments.runtime_bundle,
        "backend": arguments.backend,
        "translator": translator,
        "cache_state": arguments.cache_state,
        "frame_times_ms": [float(frame["frame_ms"]) for frame in frames],
        "render_times_ms": [float(frame["render_ms"]) for frame in frames],
        "presentation_latencies_ms": [
            int(value) / 1_000 for value in PRESENT_RE.findall(host_log)
        ],
        "present_call_times_ms": [
            float(frame["present_call_ms"])
            for frame in frames
            if frame["present_call_ms"] is not None
        ],
        "resource_samples": parse_samples(arguments.samples),
        "failures": failures,
        "execution_architectures": architectures,
        "dropped_frames": 0,
        "notes": notes,
    }
    arguments.output.parent.mkdir(parents=True, exist_ok=True)
    arguments.output.write_text(
        json.dumps(run, indent=2, sort_keys=True, allow_nan=False) + "\n"
    )
    return 0 if not failures else 1


if __name__ == "__main__":
    raise SystemExit(main())
