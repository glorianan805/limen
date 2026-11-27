#!/usr/bin/env python3
"""Run an explicitly selected Proton graphics profile on owned, bounded VM clones."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
TOOLS = Path(__file__).resolve().parent
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from disk_lease import DiskLease, DiskLeaseError  # noqa: E402
from ext4_image import Ext4ImageError, finish_vm_session, require_verified_clean  # noqa: E402
from graphics_backends import (  # noqa: E402
    configure_host_vulkan_environment,
    host_vulkan_identity,
    required_host_vulkan_artifacts,
    verify_host_vulkan_lane,
)
from process_control import request_shutdown_then_kill, spawn_with_disk_lease  # noqa: E402
from validation_interaction import (  # noqa: E402
    InteractionExecutionError,
    JsonlRecorder,
    MacOSInteractionBackend,
    execute_script,
    parse_script,
)
from qualification_evidence import (  # noqa: E402
    build_validation_evidence,
    write_evidence,
)
from vmm_host import ensure_adhoc_signed  # noqa: E402


@dataclass(frozen=True)
class ValidationBackend:
    name: str
    graphics_profile: str
    host_vulkan_lane: str
    measurement_backend: str
    translator: str
    abi_marker: str
    execution_path: str
    supported_modes: tuple[str, ...] = ("smoke", "benchmark", "window", "ordering")
    extra_markers: tuple[str, ...] = ()
    dxmt: bool = False
    wined3d: bool = False


VALIDATION_BACKENDS = {
    "dxvk-moltenvk": ValidationBackend(
        name="dxvk-moltenvk",
        graphics_profile="dxvk-moltenvk",
        host_vulkan_lane="moltenvk",
        measurement_backend="venus-molten-vk",
        translator="dxvk",
        abi_marker="LIMEN_PROTON_DXVK_ABI:arm64ec-chpe",
        execution_path="LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-arm64ec-dxvk",
    ),
    "dxvk-kosmickrisp": ValidationBackend(
        name="dxvk-kosmickrisp",
        graphics_profile="dxvk-kosmickrisp",
        host_vulkan_lane="kosmickrisp",
        measurement_backend="venus-kosmickrisp",
        translator="dxvk",
        abi_marker="LIMEN_PROTON_DXVK_ABI:arm64ec-chpe",
        execution_path="LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-arm64ec-dxvk",
    ),
    "dxvk-lavapipe": ValidationBackend(
        name="dxvk-lavapipe",
        graphics_profile="vulkan-software",
        host_vulkan_lane="moltenvk",
        measurement_backend="lavapipe",
        translator="dxvk",
        abi_marker="LIMEN_PROTON_DXVK_ABI:arm64ec-chpe",
        execution_path="LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-arm64ec-dxvk-lavapipe",
        # This establishes a CPU diagnostic control. It deliberately cannot
        # emit benchmark/window data that a result reader could mistake for a
        # hardware comparison.
        supported_modes=("smoke",),
        extra_markers=("LIMEN_VULKAN_SOFTWARE_DEVICE:",),
    ),
    "dxmt": ValidationBackend(
        name="dxmt",
        graphics_profile="dxmt",
        host_vulkan_lane="moltenvk",
        measurement_backend="neptune-dxmt",
        translator="dxmt",
        abi_marker="LIMEN_PROTON_DXMT_ABI:arm64ec-chpe",
        execution_path="LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-arm64ec-neptune-dxmt",
        extra_markers=("LIMEN_DXMT_PREFIX_READY:arm64ec-neptune",),
        dxmt=True,
    ),
    "wined3d-gl": ValidationBackend(
        name="wined3d-gl",
        graphics_profile="wined3d-gl",
        host_vulkan_lane="moltenvk",
        measurement_backend="virgl-angle",
        translator="wined3d",
        abi_marker="LIMEN_PROTON_WINED3D_ABI:aarch64-wine-builtin",
        execution_path="LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-arm64ec-wined3d-virgl-angle",
        supported_modes=("window",),
        extra_markers=("LIMEN_WINED3D_LOADED",),
        wined3d=True,
    ),
    "wined3d-llvmpipe": ValidationBackend(
        name="wined3d-llvmpipe",
        graphics_profile="wined3d-llvmpipe",
        host_vulkan_lane="moltenvk",
        measurement_backend="llvmpipe",
        translator="wined3d",
        abi_marker="LIMEN_PROTON_WINED3D_ABI:aarch64-wine-builtin",
        execution_path="LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-arm64ec-wined3d-llvmpipe",
        # LLVMpipe is a CPU diagnostic control. It can establish that the
        # selected WineD3D path loads and draws, but never a hardware result.
        supported_modes=("smoke",),
        extra_markers=("LIMEN_WINED3D_LOADED",),
        wined3d=True,
    ),
    "wined3d-zink-kosmickrisp": ValidationBackend(
        name="wined3d-zink-kosmickrisp",
        graphics_profile="wined3d-zink-kosmickrisp",
        host_vulkan_lane="kosmickrisp",
        measurement_backend="zink-venus-kosmickrisp",
        translator="wined3d",
        abi_marker="LIMEN_PROTON_WINED3D_ABI:aarch64-wine-builtin",
        execution_path="LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-arm64ec-wined3d-zink-venus-kosmickrisp",
        supported_modes=("window",),
        extra_markers=("LIMEN_WINED3D_LOADED",),
        wined3d=True,
    ),
}


D3D12_CANDIDATE_PROFILES = {
    "moltenvk": "vkd3d-moltenvk-candidate",
    "kosmickrisp": "vkd3d-kosmickrisp-candidate",
}
D3D12_CANDIDATE_EXECUTION_PATHS = {
    "moltenvk": "LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-arm64ec-vkd3d-proton-3.0.1-venus-moltenvk",
    "kosmickrisp": "LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-arm64ec-vkd3d-proton-3.0.1-venus-kosmickrisp",
}


def validation_vm_success_marker(legacy_api: str | None) -> str:
    """Return the VM lifecycle goal independently of workload correctness."""

    return (
        "LIMEN_RUNTIME_ROOT_READONLY"
        if legacy_api
        else "LIMEN_RUNTIME_COMPLETE"
    )


def pe32_mouse_consumed(text: str) -> bool:
    """Require Win32 receipt, beyond host posting or virtio delivery."""
    return all(marker in text for marker in (
        "LIMEN_WINDOW_MOUSE:move", "LIMEN_WINDOW_MOUSE:button=down",
        "LIMEN_WINDOW_MOUSE:button=up",
    ))


@dataclass(frozen=True)
class HostLaunchArtifacts:
    """Immutable artifacts used by one validation launch.

    A normal validation run uses the development build tree.  A bundle run
    instead uses the exact files signed into ``Limen.app``.  Keeping this
    data together prevents a seemingly bundled test from accidentally taking
    its VMM, render server, or Vulkan driver from the checkout.
    """

    label: str
    vmm: Path
    renderer: Path
    kernel: Path
    initrd: Path
    seed_disk: Path
    frameworks: Path
    bundle: Path | None = None

    def vulkan_library(self, lane: str) -> Path:
        names = {
            "moltenvk": "libMoltenVK.dylib",
            "kosmickrisp": "libvulkan_kosmickrisp.dylib",
        }
        try:
            return self.frameworks / names[lane]
        except KeyError as error:
            raise ValueError(f"unsupported bundled host Vulkan lane: {lane}") from error

    @property
    def dxmt_library(self) -> Path:
        return self.frameworks / "libdxmt-native.dylib"


def development_runtime_paths(runtime_variant: str) -> tuple[Path, Path]:
    """Return the sealed developer disk and Venus artifacts for one variant.

    A candidate must never borrow the baseline's guest Vulkan library after its
    disk has been selected.  The host-side driver remains a separately recorded
    choice in ``ValidationBackend``; this pair identifies only the guest lane.
    """

    variants = {
        "baseline": (
            ROOT / "build/guest/runtime-dev.ext4",
            ROOT / "build/runtime/venus-guest",
        ),
        "mesa-26.2.3": (
            ROOT / "build/guest/mesa-26.2.3/runtime-dev.ext4",
            ROOT / "build/runtime/venus-guest-26.2.3",
        ),
        "vkd3d-3.0.1": (
            ROOT / "build/guest/vkd3d-3.0.1/runtime-dev.ext4",
            ROOT / "build/runtime/venus-guest",
        ),
    }
    try:
        return variants[runtime_variant]
    except KeyError as error:
        raise ValueError(f"unsupported development runtime variant: {runtime_variant}") from error


def development_host_artifacts(runtime_variant: str = "baseline") -> HostLaunchArtifacts:
    """Return the explicitly pinned development-tree launch layout."""

    seed_disk, _venus_runtime = development_runtime_paths(runtime_variant)

    return HostLaunchArtifacts(
        label=f"development-tree:{runtime_variant}",
        vmm=ROOT / "target/release/limen-vmm",
        renderer=ROOT / "build/upstream/virglrenderer/build-limen/server/virgl_render_server",
        kernel=ROOT / "build/boot/linux-6.18.52-4k/Image",
        initrd=ROOT / "build/boot/alpine-3.24.2/initramfs-limen",
        seed_disk=seed_disk,
        frameworks=ROOT / "build/runtime",
    )


def bundled_host_artifacts(bundle: Path) -> HostLaunchArtifacts:
    """Resolve the fixed standard layout of a signed Limen.app bundle."""

    bundle = bundle.resolve()
    contents = bundle / "Contents"
    artifacts = HostLaunchArtifacts(
        label="application-bundle",
        vmm=contents / "MacOS/limen-vmm",
        renderer=contents / "MacOS/virgl_render_server",
        kernel=contents / "Resources/runtime/kernel/Image",
        initrd=contents / "Resources/runtime/initrd/initramfs-limen",
        seed_disk=contents / "Resources/runtime/guest-seed/runtime-root.ext4",
        frameworks=contents / "Frameworks",
        bundle=bundle,
    )
    required = [
        artifacts.vmm,
        artifacts.renderer,
        artifacts.kernel,
        artifacts.initrd,
        artifacts.seed_disk,
        artifacts.vulkan_library("moltenvk"),
        artifacts.vulkan_library("kosmickrisp"),
        artifacts.dxmt_library,
    ]
    missing = [str(path) for path in required if not path.is_file()]
    if missing:
        raise FileNotFoundError(
            "incomplete Limen.app bundle (missing launch artifacts):\n  "
            + "\n  ".join(missing)
        )
    return artifacts


def validation_backend(name: str) -> ValidationBackend:
    return VALIDATION_BACKENDS[name]


def supports_i386_nonlegacy(backend_name: str, mode: str) -> bool:
    """Return whether a backend has a deterministic non-legacy PE32 fixture."""
    supported = {
        "dxvk-moltenvk": {"smoke", "window", "ordering"},
        "dxvk-kosmickrisp": {"smoke", "window", "ordering"},
        "dxmt": {"smoke", "window"},
    }
    return mode in supported.get(backend_name, set())


HOST_FAILURE_PATTERNS = {
    "host:renderer-fence-timeout": re.compile(r"renderer fence \d+ timed out"),
    "host:neptune-dispatch-error": re.compile(r"npt: dispatch error"),
    "host:map-blob-failure": re.compile(r"(?:MAP_BLOB|map blob).*failed", re.IGNORECASE),
    "host:fatal-renderer-worker": re.compile(r"fatal ring command stream error; terminating worker"),
}


def host_failure_markers(text: str) -> list[str]:
    return [name for name, pattern in HOST_FAILURE_PATTERNS.items() if pattern.search(text)]


def dxmt_wsi_pixmap_count(text: str) -> int | None:
    matches = re.findall(r"LIMEN_DXMT_WSI_READY:pixmaps=(\d+)", text)
    return int(matches[-1]) if matches else None


def checked(command: list[str], **kwargs) -> str:
    return subprocess.check_output(command, text=True, timeout=30, **kwargs).strip()


def verify_bundle_signature(bundle: Path) -> None:
    """Refuse an altered app before asking its code to start a VM."""

    subprocess.run(
        ["codesign", "--verify", "--deep", "--strict", "--verbose=2", str(bundle)],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def sample_host(
    pid: int, elapsed: float, samples, processes, seen: set[tuple[int, str]]
) -> None:
    output = checked(["ps", "-axo", "pid=,ppid=,pcpu=,rss=,comm="])
    rows = {}
    for line in output.splitlines():
        parts = line.strip().split(None, 4)
        if len(parts) == 5:
            rows[int(parts[0])] = (
                int(parts[1]),
                float(parts[2]),
                int(parts[3]),
                parts[4],
            )
    if pid not in rows:
        return
    owned = {pid}
    while True:
        expanded = owned | {key for key, value in rows.items() if value[0] in owned}
        if expanded == owned:
            break
        owned = expanded
    vmm_cpu = rows[pid][1]
    renderer_cpu = sum(rows[key][1] for key in owned - {pid})
    resident = sum(rows[key][2] * 1024 for key in owned)
    memory = checked(["/usr/bin/memory_pressure", "-Q"], stderr=subprocess.DEVNULL)
    match = re.search(r"System-wide memory free percentage:\s*(\d+)%", memory)
    available = match[1] if match else "-"
    samples.write(
        f"{elapsed * 1000:.3f}\t{vmm_cpu}\t{renderer_cpu}\t{resident}\t{available}\t-\n"
    )
    samples.flush()
    for key in sorted(owned):
        path = rows[key][3]
        if (key, path) in seen:
            continue
        seen.add((key, path))
        kind = checked(["file", "-b", path]) if Path(path).is_file() else "unavailable"
        processes.write(f"{key}\t{path}\t{kind}\n")
        processes.flush()
        if "Mach-O" in kind and (
            "x86_64" in kind or "universal" in kind or "Intel" in kind
        ):
            raise RuntimeError(f"non-ARM64 host artifact: {path}: {kind}")


def bundle_processes_seen(process_path: Path, artifacts: HostLaunchArtifacts) -> list[str]:
    """Return bundled executable paths absent from a live owned-process trace."""

    if artifacts.bundle is None:
        return []
    observed = {
        row.split("\t", 2)[1]
        for row in process_path.read_text(errors="replace").splitlines()
        if len(row.split("\t", 2)) == 3
    }
    return [
        str(path)
        for path in (artifacts.vmm, artifacts.renderer)
        if str(path) not in observed
    ]


def uses_host_window_fixture(arguments) -> bool:
    """Match the guest's proton_window32 --host-test selection."""
    return (
        arguments.workload_abi == "i386"
        and arguments.mode == "window"
        and not arguments.legacy_api
    )


def run_one(
    arguments,
    result_dir: Path,
    disk: Path,
    cache: str,
    bundle_id: str,
    configuration_id: str,
    host: HostLaunchArtifacts,
    disk_lease: DiskLease,
) -> int:
    log = result_dir / f"{cache}.log"
    host_log = result_dir / f"{cache}-host.log"
    pidfile = result_dir / f"{cache}.pid"
    sample_path = result_dir / f"{cache}-resources.tsv"
    process_path = result_dir / f"{cache}-processes.tsv"
    vmm = host.vmm
    if host.bundle is None:
        ensure_adhoc_signed(vmm, ROOT / "config/limen-vmm.entitlements")
    mode = arguments.mode
    boot_mode = (
        "d3d12smoke"
        if arguments.d3d12_candidate
        else "d3d9smoke"
        if arguments.legacy_d3d9
        else "legacy_window"
        if arguments.legacy_api
        else "window32"
        if arguments.workload_abi == "i386" and mode == "window"
        else "ordering"
        if mode == "ordering"
        else "smoke32"
        if arguments.workload_abi == "i386"
        else mode
    )
    backend = validation_backend(arguments.backend)
    graphics_profile = (
        D3D12_CANDIDATE_PROFILES[backend.host_vulkan_lane]
        if arguments.d3d12_candidate
        else backend.graphics_profile
    )
    command_line = (
        "console=ttyAMA0 loglevel=3 root=/dev/vda rootfstype=ext4 rw "
        "init=/sbin/limen-runtime-init arm64.nosve arm64.nosme "
        "limen.control=1 limen.runtime_control=1"
    )
    # The immutable user seed deliberately excludes developer workloads. A
    # bundle launch audit therefore proves the bundled host process tree with
    # the guest desktop, rather than knowingly failing on a missing test EXE.
    command_line += (
        " limen.linux_shell=1 limen.linux_shell_test=1"
        if arguments.host_launch_audit
        else f" limen.proton_{boot_mode}=1"
    )
    command_line += (
        f" limen.graphics_profile={graphics_profile}"
        f" limen.vulkan_lane={backend.host_vulkan_lane}"
        " limen.vulkan_lane_qualified=1"
        " limen.require_ntsync=1"
        f" limen.fex_cache={arguments.fex_cache_mode}"
        f" limen.cache_key={configuration_id.removeprefix('sha256-')}"
    )
    if mode == "ordering":
        command_line += f" limen.ordering_abi={arguments.workload_abi}"
    if arguments.legacy_api:
        command_line += (
            f" limen.legacy_api={arguments.legacy_api}"
            f" limen.legacy_abi={arguments.workload_abi}"
        )
        if arguments.legacy_stream_output_only:
            command_line += " limen.legacy_stream_output_only=1"
    if arguments.dxvk_compat:
        command_line += " limen.dxvk_compat=1"
    if arguments.graphics_debug:
        command_line += " limen.graphics_debug=1"
    if arguments.window_benchmark:
        command_line += " limen.window_benchmark=1"
    if backend.dxmt and arguments.workload_abi == "i386" and mode == "smoke":
        # Qualification-only syscall evidence for the real PE32 virtgpu map.
        # Keep this on the deterministic offscreen smoke: tracing the sustained
        # window path delays swapchain readiness enough to race host input, while
        # the smoke already proves the unchanged 0001-0005 Unixlib mapping path.
        command_line += " limen.neptune_pe32_map_trace=1"
    # A legacy graphics failure can still be a clean VM lifecycle result. Let the
    # VMM observe the read-only root boundary and wait for SYSTEM_OFF; the
    # validator below independently decides whether the graphics workload passed.
    vm_success_marker = validation_vm_success_marker(arguments.legacy_api)
    command = [
        str(vmm),
        "hvf-boot",
        "--kernel",
        str(host.kernel),
        "--initrd",
        str(host.initrd),
        "--disk",
        str(disk),
        "--gpu",
        "--graphics",
        "--control",
        "--keep-control-session",
        "--cpus",
        "4",
        "--memory-mib",
        "4096",
        "--command-line",
        command_line,
        "--success-marker",
        vm_success_marker,
        "--wait-for-poweroff",
    ]
    if mode == "window":
        command.extend(["--display", "--input"])
    env = dict(os.environ)
    env["DYLD_PRINT_LIBRARIES"] = "1"
    env["RENDER_SERVER_EXEC_PATH"] = str(host.renderer)
    if host.bundle is None:
        renderer = ROOT / "build/upstream/virglrenderer/build-limen"
        env["DYLD_FRAMEWORK_PATH"] = str(ROOT / "build/runtime/angle/lib")
        env["DYLD_LIBRARY_PATH"] = ":".join(
            [
                str(ROOT / "build/runtime/angle/lib"),
                str(ROOT / "build/runtime/epoxy-angle/lib"),
                str(renderer / "src"),
                "/opt/homebrew/opt/libslirp/lib",
                "/opt/homebrew/opt/glib/lib",
                "/opt/homebrew/opt/gettext/lib",
            "/opt/homebrew/opt/pcre2/lib",
            ]
        )
        configure_host_vulkan_environment(env, ROOT, backend.host_vulkan_lane)
    else:
        # This mirrors the app controller: direct driver selection and the
        # signed bundle's rpaths, never a loader or library from the checkout.
        env["VIRGL_VULKAN_LIBRARY"] = str(host.vulkan_library(backend.host_vulkan_lane))
        env.pop("VK_ICD_FILENAMES", None)
        env.pop("VK_DRIVER_FILES", None)
        env["DYLD_LIBRARY_PATH"] = str(host.frameworks)
    if backend.dxmt:
        env["NPT_BACKEND"] = "dxmt"
        dxmt_library = (
            host.dxmt_library
            if host.bundle is not None
            else ROOT / "build/runtime/dxmt/lib/libdxmt-native.dylib"
        )
        env["NPT_D3D11_LIBRARY_PATH"] = str(dxmt_library)
        env["NPT_DXGI_LIBRARY_PATH"] = str(dxmt_library)
        env["DYLD_LIBRARY_PATH"] = ":".join(
            [str(dxmt_library.parent), env["DYLD_LIBRARY_PATH"]]
        )
    if arguments.graphics_debug:
        env["LIMEN_GRAPHICS_TRACE"] = "1"
    else:
        env.pop("LIMEN_GRAPHICS_TRACE", None)
    if arguments.window_benchmark:
        env["LIMEN_PRESENTATION_TRACE"] = "1"
    else:
        env.pop("LIMEN_PRESENTATION_TRACE", None)
    # The guest selects --host-test for every non-legacy PE32 window, not
    # just Neptune. Without host input DXVK keeps presenting until timeout.
    pe32_host_window = uses_host_window_fixture(arguments)
    if pe32_host_window:
        env["LIMEN_INPUT_TRACE"] = "1"
    else:
        env.pop("LIMEN_INPUT_TRACE", None)
    if arguments.drawable_count is not None:
        env["LIMEN_MAX_DRAWABLES"] = str(arguments.drawable_count)
    else:
        env.pop("LIMEN_MAX_DRAWABLES", None)
    disk_lease.begin_session(f"validation {cache} VMM session active")
    started = time.monotonic()
    with sample_path.open("w") as samples, process_path.open("w") as processes:
        wrapper = spawn_with_disk_lease(
            [
                sys.executable,
                str(ROOT / "tools/run_bounded.py"),
                "--timeout",
                "165",
                "--log",
                str(log),
                "--stderr-log",
                str(host_log),
                "--pid-file",
                str(pidfile),
                "--",
                *command,
            ],
            disk_lease,
            env=env,
        )
        interaction_thread = None
        interaction_result: dict[str, object] = {}
        if pe32_host_window:
            interaction_script = parse_script(
                {
                    "schema_version": 1,
                    "actions": [
                        {"action": "wait-window", "timeout_ms": 20000},
                        *([
                            # Reviewed clear-only fixture image, before any
                            # keys. A black boot frame becoming magenta is
                            # readiness, not a response to Space.
                            {"action": "wait-visual-state", "checkpoint": "pe32-ready", "dhash": "5858585858000000", "ahash": "00f8f8f8f0000000", "max_distance": 2, "max_ahash_distance": 2, "timeout_ms": 25000},
                        ] if backend.translator == "dxvk" else []),
                        {"action": "focus-window"},
                        {"action": "pointer-move", "x_milli": 250, "y_milli": 250},
                        {"action": "pointer-click", "button": "left", "count": 1},
                        {"action": "delay", "duration_ms": 500},
                        {"action": "capture", "checkpoint": "pe32-before-input"},
                        {"action": "key-press", "key": "space"},
                        {"action": "key-release", "key": "space"},
                        {"action": "wait-visual-transition", "checkpoint": "pe32-before-input", "timeout_ms": 5000, "min_changed_milli": 50, "qualification_role": "gameplay-input-response"},
                        {"action": "key-press", "key": "r"},
                        {"action": "key-release", "key": "r"},
                        {"action": "delay", "duration_ms": 500},
                        {"action": "key-press", "key": "r"},
                        {"action": "key-release", "key": "r"},
                        {"action": "delay", "duration_ms": 5000},
                        {"action": "capture", "checkpoint": "pe32-after-resize"},
                        {"action": "focus-window"},
                        {"action": "pointer-click", "button": "left", "count": 1},
                        {"action": "key-press", "key": "escape"},
                        {"action": "key-release", "key": "escape"},
                    ],
                }
            )
            interaction_trace = result_dir / f"{cache}-interaction.jsonl"
            interaction_captures = result_dir / f"{cache}-captures"

            def run_pe32_host_interaction() -> None:
                recorder = JsonlRecorder(interaction_trace)
                deadline = time.monotonic() + 30.0
                try:
                    while time.monotonic() < deadline:
                        if pidfile.is_file() and log.is_file() and "LIMEN_PROTON_LAUNCH:" in log.read_text(errors="replace"):
                            break
                        time.sleep(0.05)
                    else:
                        raise InteractionExecutionError("PE32 window launch marker timed out")
                    interaction_result["summary"] = execute_script(
                        interaction_script,
                        MacOSInteractionBackend(int(pidfile.read_text().strip()), interaction_captures, host_log),
                        recorder,
                    )
                except Exception as error:
                    interaction_result["error"] = str(error)

            interaction_thread = threading.Thread(target=run_pe32_host_interaction, daemon=True)
            interaction_thread.start()
        try:
            next_sample = started
            seen: set[tuple[int, str]] = set()
            while wrapper.poll() is None:
                now = time.monotonic()
                if pidfile.exists() and now >= next_sample:
                    sample_host(
                        int(pidfile.read_text()),
                        now - started,
                        samples,
                        processes,
                        seen,
                    )
                    next_sample = time.monotonic() + 1
                time.sleep(0.05)
            status = wrapper.wait()
            if interaction_thread is not None:
                interaction_thread.join(timeout=2)
                if interaction_thread.is_alive():
                    interaction_result["error"] = "PE32 host interaction did not stop after guest exit"
                if "error" in interaction_result:
                    print(f"PE32 host interaction failed: {interaction_result['error']}", file=sys.stderr)
                    status = status or 2
        finally:
            if wrapper.poll() is None:
                request_shutdown_then_kill(wrapper, grace_seconds=20)
    status = finish_vm_session(
        disk_lease,
        disk,
        status,
        result_dir / f"{cache}-fsck.log",
    )
    text = log.read_text(errors="replace")
    if pe32_host_window:
        if not pe32_mouse_consumed(text):
            print(f"{cache}: guest did not confirm host mouse consumption; see {log}", file=sys.stderr)
            return status or 1
    if arguments.host_launch_audit:
        # This is deliberately narrower than a graphics or game qualification.
        # The immutable release seed excludes developer-only workloads, so the
        # check proves what macOS code actually launched and nothing about a
        # game's correctness or performance.
        missing = [
            marker
            for marker in (
                "LIMEN_RUNTIME_ARCH:aarch64",
                "LIMEN_LINUX_SHELL_READY",
                "LIMEN_LINUX_XTERM_OK",
                "LIMEN_RUNTIME_COMPLETE",
            )
            if marker not in text
        ]
        missing.extend(host_failure_markers(host_log.read_text(errors="replace")))
        missing.extend(
            f"host:bundled executable absent from process trace: {path}"
            for path in bundle_processes_seen(process_path, host)
        )
        if missing or not process_path.stat().st_size:
            print(
                f"{cache}: host launch audit missing: {missing}; see {log}",
                file=sys.stderr,
            )
            return status or 1
        print(
            f"{cache}: bundled ARM64 launch trace passed; "
            "this is not a graphics or game qualification"
        )
        return status
    required = [
        "LIMEN_RUNTIME_ARCH:aarch64",
        "LIMEN_NTSYNC_OK",
        "LIMEN_WINE_SYNC_MODE:ntsync",
        "LIMEN_X11_READY:1",
        "LIMEN_RUNTIME_ROOT_READONLY",
        "completion: workload completed and guest powered off",
        f"LIMEN_GRAPHICS_PROFILE:{graphics_profile}",
        (
            "LIMEN_PROTON_VKD3D_ABI:arm64ec-chpe"
            if arguments.d3d12_candidate
            else "LIMEN_PROTON_WINED3D_ABI:i386-wine-builtin-wow64"
            if arguments.legacy_api and arguments.workload_abi == "i386"
            else backend.abi_marker
            if arguments.legacy_api
            else "LIMEN_PROTON_DXVK_D3D9_I386_ABI:i386-pe"
            if arguments.legacy_d3d9
            else "LIMEN_PROTON_DXMT_ABI:i386-pe32-wow64"
            if backend.dxmt and arguments.workload_abi == "i386"
            else "LIMEN_PROTON_DXVK_I386_ABI:i386-pe"
            if arguments.workload_abi == "i386"
            else backend.abi_marker
        ),
        (
            D3D12_CANDIDATE_EXECUTION_PATHS[backend.host_vulkan_lane]
            if arguments.d3d12_candidate
            else (
                "LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-wow64-fex-i386-wined3d-zink-venus-kosmickrisp"
                if arguments.backend == "wined3d-zink-kosmickrisp"
                else "LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-wow64-fex-i386-wined3d-virgl-angle"
            )
            if arguments.legacy_api and arguments.workload_abi == "i386"
            else backend.execution_path
            if arguments.legacy_api
            else "LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-wow64-fex-i386-neptune-dxmt"
            if backend.dxmt and arguments.workload_abi == "i386"
            else "LIMEN_EXECUTION_PATH:proton-native-aarch64-wine-wow64-fex-i386-dxvk"
            if arguments.workload_abi == "i386"
            else backend.execution_path
        ),
        *(
            ("LIMEN_DXMT_PREFIX_READY:pe32-wow64-neptune",)
            if backend.dxmt and arguments.workload_abi == "i386"
            else backend.extra_markers
        ),
    ]
    if arguments.d3d12_candidate:
        required.extend(
            [
                "LIMEN_VKD3D_VARIANT:3.0.1-experimental-candidate",
                "LIMEN_VKD3D_CAPABILITY_GATE_OK:vkd3d-proton-3.0.1-3b10bd7a",
                "LIMEN_VKD3D_PREFIX_READY:3.0.1-arm64ec",
                "LIMEN_VKD3D_CANDIDATE_LOADED:1",
                "LIMEN_PROTON_VKD3D_D3D12_SHA256:",
                "LIMEN_PROTON_VKD3D_D3D12CORE_SHA256:",
            ]
        )
    if arguments.dxvk_compat:
        required.append(
            "LIMEN_DXVK_CAPABILITY_GATE_OK:dxvk-3.1.1-b1a1c99a"
        )
    # Standalone Linux FEX is useful environment telemetry, but it does not
    # establish the mode used by Proton's integrated ARM64EC/WoW64 bridge.
    # Keep the expectation separate and never rank graphics backends by it.
    required.append(
        f"LIMEN_STANDALONE_FEX_GPR_TSO:{arguments.expect_standalone_fex_gpr_tso}"
        if arguments.expect_standalone_fex_gpr_tso
        else "LIMEN_STANDALONE_FEX_GPR_TSO:"
    )
    required.extend(
        [
            # The signed runtime manifest/build.lock is the SSOT for the exact
            # embedded FEX revision. Require the runtime to report its version
            # rather than duplicating a release string in this validator.
            "LIMEN_PROTON_FEX_VERSION:",
            (
                "LIMEN_PROTON_FEX_ABI:wow64"
                if arguments.workload_abi == "i386"
                else "LIMEN_PROTON_FEX_ABI:arm64ec"
            ),
            "LIMEN_PROTON_FEX_UNIX_SHA256:",
            "LIMEN_PROTON_FEX_WINDOWS_SHA256:",
            "LIMEN_PROTON_FEX_TSO_REQUEST:enabled",
            "LIMEN_PROTON_FEX_LOADED:1",
            "LIMEN_PROTON_FEX_GPR_TSO:",
        ]
    )
    required.append(
        "LIMEN_FEX_CACHE:disabled"
        if arguments.fex_cache_mode == "disabled"
        else "LIMEN_FEX_CACHE:ephemeral-bounded:size_mib=256:"
    )
    if backend.dxmt and arguments.mode == "window":
        required.append("LIMEN_DXMT_WSI_PRESENTED:1")
    if arguments.mode == "smoke":
        if arguments.d3d12_candidate:
            required.extend(
                [
                    "d3d12-smoke feature-level=0x",
                    "shader-model=0x",
                    "bytes=4096 hash=406208e429e24325",
                    "LIMEN_PROTON_D3D12_OK",
                ]
            )
        else:
            required.append("pixels=4096 hash=08e6fc36af9ca325")
        if arguments.workload_abi == "i386" and not arguments.d3d12_candidate:
            required.extend(
                [
                    "LIMEN_PROTON_WORKLOAD_ABI:i386",
                    (
                        "LIMEN_PROTON_D3D9_I386_OK"
                        if arguments.legacy_d3d9
                        else "LIMEN_PROTON_D3D11_I386_OK"
                    ),
                ]
            )
        if not arguments.graphics_debug and not arguments.d3d12_candidate:
            if arguments.workload_abi != "i386":
                required.append("LIMEN_PROTON_D3D11_OK")
    if arguments.mode == "ordering":
        required.extend(
            [
                "LIMEN_FEX_ORDERING_OK:iterations=",
                "mp_forbidden=0",
                "fenced_sb_forbidden=0",
                "LIMEN_PROTON_FEX_TSO_SEMANTICS:validated",
            ]
        )
    if arguments.mode == "window":
        if arguments.legacy_api:
            required.extend(
                [
                    "LIMEN_PROTON_LEGACY_OK",
                    f"LIMEN_PROTON_WINED3D_API:{arguments.legacy_api}",
                    "LIMEN_PROTON_WINED3D_API_DLL:",
                    "LIMEN_PROTON_WINED3D_API_SHA256:",
                    "LIMEN_PROTON_WINED3D_CORE:",
                    "LIMEN_PROTON_WINED3D_CORE_SHA256:",
                    f"LIMEN_WINED3D_LOADED:{arguments.legacy_api}",
                    "LIMEN_WINED3D_COMPONENTS:",
                    f"LIMEN_PROTON_WORKLOAD_ABI:{arguments.workload_abi}",
                ]
            )
            if not arguments.legacy_stream_output_only:
                required.append(
                    "LIMEN_WINDOW_OK:frames=180"
                    if arguments.legacy_api == "d3d11"
                    else f"LIMEN_{arguments.legacy_api.upper()}_WINDOW_OK:frames=180"
                )
            if arguments.legacy_api in {"d3d8", "d3d9", "d3d10"}:
                required.extend(
                    [
                        "LIMEN_RUNTIME_DLLS_OK:role=main",
                        "LIMEN_SYSTEM_DLL:name=ntdll.dll path=",
                        "LIMEN_SYSTEM_DLL:name=kernel32.dll path=",
                        (
                            "LIMEN_PROCESS_ARCH:role=main pointer_bits=32 process=x86"
                            if arguments.workload_abi == "i386"
                            else "LIMEN_PROCESS_ARCH:role=main pointer_bits=64 process=x86-64"
                        ),
                    ]
                )
                if not arguments.legacy_stream_output_only:
                    required.append(
                        f"LIMEN_{arguments.legacy_api.upper()}_TEXTURE_READBACK_OK:"
                    )
            if arguments.legacy_api == "d3d10":
                required.append("LIMEN_D3D10_STREAM_OUTPUT_OK:vertices=4 stride=16")
                if arguments.legacy_stream_output_only:
                    required.append("LIMEN_D3D10_STREAM_OUTPUT_ONLY_OK")
            if arguments.legacy_api == "d3d9" and arguments.workload_abi == "x86_64":
                required.extend(
                    [
                        "LIMEN_PROCESS_ARCH:role=helper pointer_bits=32 process=x86",
                        "LIMEN_HELPER_WINDOW_OK:arch=x86",
                        "LIMEN_LEGACY_HELPER_OK:arch=x86",
                        "LIMEN_MIXED_BITNESS_OK:parent=x86-64 child=x86",
                        "LIMEN_INSTALLER_PATTERN_OK:bootstrap=x86-64 helper=x86 child_window=1",
                    ]
                )
        else:
            required.append(
                "LIMEN_WINDOW_BENCHMARK_OK:frames=600"
                if arguments.window_benchmark
                else "LIMEN_WINDOW_OK:frames="
                if pe32_host_window
                else "LIMEN_WINDOW_OK:frames=180"
            )
            if not arguments.graphics_debug:
                required.append("LIMEN_PROTON_WINDOW_OK")
            if pe32_host_window:
                required.append("LIMEN_WINDOW_HOST_INPUT_OK:frames=")
    pe32_window_failure = None
    if pe32_host_window:
        match = re.search(
            r"LIMEN_WINDOW_HOST_INPUT_OK:frames=(\d+) keys=(\d+) host_resizes=(\d+) "
            r"size1=(\d+)x(\d+) size2=(\d+)x(\d+)",
            text,
        )
        if match is not None:
            frames, keys, resizes, w1, h1, w2, h2 = map(int, match.groups())
            if frames < 180:
                pe32_window_failure = f"guest:PE32 window presented only {frames} frames"
            elif keys < 1:
                pe32_window_failure = "guest:PE32 host key input was not observed"
            elif resizes < 2 or not all((w1, h1, w2, h2)) or (w1, h1) == (w2, h2):
                pe32_window_failure = "guest:PE32 did not observe two distinct host-driven resizes"
    missing = [marker for marker in required if marker not in text]
    host_text = host_log.read_text(errors="replace")
    missing.extend(host_failure_markers(host_text))
    missing.extend(
        f"host:bundled executable absent from process trace: {path}"
        for path in bundle_processes_seen(process_path, host)
    )
    if backend.dxmt:
        if "loaded D3D11 library:" not in host_text or "libdxmt-native.dylib" not in host_text:
            missing.append("host:loaded D3D11 library: libdxmt-native.dylib")
        if "LIMEN_DXMT_WSI_FAILED:" in text:
            missing.append("guest:DXMT WSI reported failure")
        if arguments.mode == "window":
            pixmaps = dxmt_wsi_pixmap_count(text)
            if pixmaps is None or pixmaps < 3:
                missing.append("guest:DXMT imported fewer than three WSI pixmaps")
    if pe32_window_failure is not None:
        missing.append(pe32_window_failure)
    if missing or not process_path.stat().st_size:
        status = status or 1
        print(f"{cache}: validation missing: {missing}; see {log}", file=sys.stderr)
    if arguments.mode == "benchmark" or arguments.window_benchmark:
        if arguments.window_benchmark:
            profile = "limen-d3d11-window-benchmark"
            workload_marker = "LIMEN_WINDOW_BENCHMARK_OK:frames=600"
            proton_marker = "LIMEN_PROTON_WINDOW_OK"
        else:
            profile = (
                "limen-d3d11-loop-compat"
                if arguments.dxvk_compat
                else "limen-d3d11-loop"
            )
            workload_marker = "LIMEN_D3D11_LOOP_OK"
            proton_marker = "LIMEN_PROTON_BENCHMARK_OK"
        output = result_dir / f"{cache}.json"
        parsed = subprocess.run(
            [
                sys.executable,
                str(ROOT / "tools/measurement_from_log.py"),
                "--log",
                str(log),
                "--host-log",
                str(host_log),
                "--samples",
                str(sample_path),
                "--output",
                str(output),
                "--run-id",
                f"{result_dir.name}-{cache}",
                "--configuration-id",
                configuration_id,
                "--cache-state",
                cache,
                "--backend",
                backend.measurement_backend,
                "--translator",
                backend.translator,
                "--exit-status",
                str(status),
                "--profile-id",
                profile,
                "--runtime-bundle",
                bundle_id,
                "--workload-marker",
                workload_marker,
                "--proton-marker",
                proton_marker,
                *(["--presented-window"] if arguments.window_benchmark else []),
                "--power-note",
                "No privileged collector was run. See docs/POWER_MEASUREMENT.md.",
            ],
            check=False,
            timeout=20,
        )
        status = status or parsed.returncode
        summary = subprocess.run(
            [
                str(ROOT / "target/release/limen"),
                "metrics",
                "summarize",
                str(output),
                "--json",
            ],
            capture_output=True,
            text=True,
            check=False,
            timeout=20,
        )
        (result_dir / f"{cache}-summary.json").write_text(summary.stdout)
        print(summary.stdout or summary.stderr)
        status = status or summary.returncode
    else:
        for line in text.splitlines():
            if line.startswith(
                (
                    "d3d11-smoke",
                    "d3d12-smoke",
                    "LIMEN_WINDOW_",
                    "LIMEN_PROTON_D3D11",
                    "LIMEN_PROTON_D3D12",
                    "LIMEN_PROTON_VKD3D",
                    "LIMEN_VKD3D_",
                    "LIMEN_PROTON_WINDOW",
                    "LIMEN_PROTON_LEGACY",
                    "LIMEN_D3D8_",
                    "LIMEN_D3D9_",
                    "LIMEN_D3D10_",
                    "LIMEN_PROCESS_ARCH:",
                    "LIMEN_MIXED_BITNESS_",
                    "LIMEN_INSTALLER_PATTERN_",
                    "completion:",
                )
            ):
                print(line)
    return status


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--mode", choices=("smoke", "benchmark", "window", "ordering"), required=True
    )
    parser.add_argument(
        "--backend",
        choices=tuple(VALIDATION_BACKENDS),
        default="dxvk-moltenvk",
        help="explicit guest/host graphics path to validate",
    )
    parser.add_argument(
        "--workload-abi",
        choices=("x86_64", "i386"),
        default="x86_64",
        help=(
            "Windows workload ABI to validate; i386 is a distinct native "
            "AArch64 Wine/WoW64/FEX smoke and never reuses x86-64 evidence"
        ),
    )
    parser.add_argument(
        "--legacy-d3d9",
        action="store_true",
        help=(
            "run the separate i386 D3D9 smoke; a development-only ABI probe, "
            "not a legacy-game support or performance claim"
        ),
    )
    parser.add_argument(
        "--legacy-api",
        choices=("d3d8", "d3d9", "d3d10", "d3d11"),
        help=(
            "run the deterministic legacy window fixture through WineD3D; "
            "requires a WineD3D backend and --mode window"
        ),
    )
    parser.add_argument(
        "--legacy-stream-output-only",
        action="store_true",
        help=(
            "run only the D3D10 stream-output correctness gate inside the "
            "legacy fixture; requires --legacy-api d3d10"
        ),
    )
    parser.add_argument(
        "--dxvk-compat",
        action="store_true",
        help="Explicitly use the experimental ARM64EC DXVK 3.1.1 candidate instead of the patched Proton-bundled DLLs",
    )
    parser.add_argument(
        "--d3d12-candidate",
        action="store_true",
        help=(
            "run the isolated VKD3D-Proton 3.0.1 ARM64EC D3D12 smoke over "
            "the selected Venus host lane; this is a developer qualification lane, not a "
            "user-selectable backend"
        ),
    )
    parser.add_argument("--graphics-debug", action="store_true")
    parser.add_argument(
        "--fex-cache-mode",
        choices=("disabled", "ephemeral-bounded"),
        default="disabled",
        help=(
            "FEX JIT-cache policy: disabled for reproducible runs, or a 256 MiB "
            "boot-local diagnostic cache that never survives a shutdown"
        ),
    )
    parser.add_argument(
        "--expect-standalone-fex-gpr-tso",
        "--expect-fex-gpr-tso",
        dest="expect_standalone_fex_gpr_tso",
        choices=("hardware", "software"),
        help=(
            "assert standalone Linux FEXGetConfig telemetry only; the legacy "
            "--expect-fex-gpr-tso spelling is retained for compatibility and "
            "does not describe Proton-integrated FEX"
        ),
    )
    parser.add_argument(
        "--window-benchmark",
        action="store_true",
        help="Run the real window path for 600 steady-state presented frames; requires --mode window",
    )
    parser.add_argument("--result-dir", type=Path)
    parser.add_argument(
        "--qualification-title-id",
        help="stable semantic title ID; defaults to a synthetic validation workload ID",
    )
    parser.add_argument(
        "--qualification-game-build",
        help="game/workload build identity; defaults to the selected workload artifact hash",
    )
    parser.add_argument(
        "--no-qualification-write",
        action="store_true",
        help="run validation without persisting QualificationEvidence",
    )
    parser.add_argument(
        "--host-bundle",
        type=Path,
        metavar="LIMEN.APP",
        help=(
            "launch only the signed VMM, renderer, drivers, kernel, initrd, "
            "and immutable seed inside this Limen.app bundle"
        ),
    )
    parser.add_argument(
        "--runtime-variant",
        choices=("baseline", "mesa-26.2.3", "vkd3d-3.0.1"),
        default="baseline",
        help=(
            "sealed development guest runtime to validate; candidates stay "
            "separate from the baseline and are never a user-facing version choice"
        ),
    )
    parser.add_argument(
        "--host-launch-audit",
        action="store_true",
        help=(
            "prove the signed bundle launches only traced ARM64 host code; "
            "not a graphics or game qualification"
        ),
    )
    parser.add_argument(
        "--drawable-count",
        type=int,
        choices=(2, 3),
        help="CAMetalLayer drawable pool size for window-mode A/B measurements",
    )
    args = parser.parse_args()
    if args.qualification_title_id is not None and not args.qualification_title_id.strip():
        parser.error("--qualification-title-id must not be empty")
    if args.qualification_game_build is not None and not args.qualification_game_build.strip():
        parser.error("--qualification-game-build must not be empty")
    backend = validation_backend(args.backend)
    if args.host_launch_audit and args.host_bundle is None:
        parser.error("--host-launch-audit requires --host-bundle")
    if args.host_launch_audit and args.mode != "window":
        parser.error("--host-launch-audit requires --mode window to start the renderer")
    if args.host_bundle is not None and args.runtime_variant != "baseline":
        parser.error("--runtime-variant is only available for an explicit development-tree validation")
    if args.window_benchmark and args.mode != "window":
        parser.error("--window-benchmark requires --mode window")
    if args.window_benchmark and args.dxvk_compat:
        parser.error("--window-benchmark currently validates the patched Proton-bundled DXVK path only")
    if args.d3d12_candidate and args.mode != "smoke":
        parser.error("--d3d12-candidate currently supports --mode smoke only")
    if args.d3d12_candidate and args.backend not in ("dxvk-moltenvk", "dxvk-kosmickrisp"):
        parser.error("--d3d12-candidate requires a dxvk-moltenvk or dxvk-kosmickrisp Venus host route")
    if args.d3d12_candidate and args.workload_abi != "x86_64":
        parser.error("--d3d12-candidate requires --workload-abi x86_64")
    if args.d3d12_candidate and args.dxvk_compat:
        parser.error("--d3d12-candidate cannot be combined with --dxvk-compat")
    if args.d3d12_candidate and args.legacy_d3d9:
        parser.error("--d3d12-candidate cannot be combined with --legacy-d3d9")
    if args.d3d12_candidate and args.runtime_variant != "vkd3d-3.0.1":
        parser.error("--d3d12-candidate requires --runtime-variant vkd3d-3.0.1")
    if args.runtime_variant == "vkd3d-3.0.1" and not args.d3d12_candidate:
        parser.error("--runtime-variant vkd3d-3.0.1 is reserved for --d3d12-candidate")
    if args.d3d12_candidate and args.host_bundle is not None:
        parser.error("--d3d12-candidate is development-only and cannot use --host-bundle")
    if args.legacy_api:
        if args.mode != "window":
            parser.error("--legacy-api requires --mode window")
        if not backend.wined3d:
            parser.error("--legacy-api requires a WineD3D backend")
        if args.dxvk_compat:
            parser.error("--legacy-api cannot be combined with --dxvk-compat")
        if args.d3d12_candidate:
            parser.error("--legacy-api cannot be combined with --d3d12-candidate")
        if args.legacy_d3d9:
            parser.error("--legacy-api cannot be combined with --legacy-d3d9")
        if args.window_benchmark:
            parser.error("--legacy-api is a correctness qualification, not a benchmark")
        if args.host_bundle is not None:
            parser.error("--legacy-api uses developer-only deterministic fixtures and cannot use --host-bundle")
    if args.legacy_stream_output_only and args.legacy_api != "d3d10":
        parser.error("--legacy-stream-output-only requires --legacy-api d3d10")
    if args.dxvk_compat and args.backend != "dxvk-moltenvk":
        parser.error("--dxvk-compat is qualified only with --backend dxvk-moltenvk")
    if (
        args.workload_abi == "i386"
        and not args.legacy_api
        and not supports_i386_nonlegacy(args.backend, args.mode)
    ):
        parser.error(
            "--workload-abi i386 supports smoke/window/ordering on dxvk-moltenvk, "
            "dxvk-kosmickrisp and dxmt outside the legacy WineD3D lane"
        )
    if args.workload_abi == "i386" and args.dxvk_compat:
        parser.error("--workload-abi i386 cannot use the x86-64-only --dxvk-compat overlay")
    if args.legacy_d3d9 and args.workload_abi != "i386":
        parser.error("--legacy-d3d9 requires --workload-abi i386")
    if args.legacy_d3d9 and args.mode != "smoke":
        parser.error("--legacy-d3d9 currently supports --mode smoke only")
    if args.legacy_d3d9 and args.backend != "dxvk-moltenvk":
        parser.error("--legacy-d3d9 is currently qualified only with --backend dxvk-moltenvk")
    if args.legacy_d3d9 and args.dxvk_compat:
        parser.error("--legacy-d3d9 cannot use the x86-64-only --dxvk-compat overlay")
    if args.mode not in backend.supported_modes:
        parser.error(
            f"--backend {args.backend} does not support --mode {args.mode}; "
            f"supported modes: {', '.join(backend.supported_modes)}"
        )
    try:
        host = (
            bundled_host_artifacts(args.host_bundle)
            if args.host_bundle is not None
            else development_host_artifacts(args.runtime_variant)
        )
        if host.bundle is None:
            verify_host_vulkan_lane(ROOT, backend.host_vulkan_lane)
        else:
            verify_bundle_signature(host.bundle)
            if not host.vulkan_library(backend.host_vulkan_lane).is_file():
                raise FileNotFoundError(
                    f"missing bundled {backend.host_vulkan_lane} Vulkan library"
                )
    except (subprocess.CalledProcessError, FileNotFoundError, RuntimeError, ValueError, json.JSONDecodeError) as error:
        parser.error(f"host launch path is not usable: {error}")
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ")
    directory = (
        args.result_dir or ROOT / "build/results" / f"proton-{args.mode}-{stamp}"
    )
    directory = directory.resolve()
    directory.mkdir(parents=True, exist_ok=False)
    paths = [host.seed_disk, host.kernel, host.initrd, host.vmm, host.renderer]
    if host.bundle is None:
        _seed_disk, venus_runtime = development_runtime_paths(args.runtime_variant)
        paths.extend([
            ROOT / "build/runtime/angle/lib/EGL.framework/Versions/A/EGL",
            ROOT / "build/runtime/angle/lib/GLESv2.framework/Versions/A/GLESv2",
            ROOT / "build/runtime/epoxy-angle/lib/libepoxy.0.dylib",
            ROOT / "build/upstream/virglrenderer/build-limen/src/libvirglrenderer.1.dylib",
            ROOT / "build/runtime/proton-arm64/build.lock",
            ROOT / "build/runtime/proton-arm64/artifacts.lock",
            venus_runtime / "lib/libvulkan_virtio.so",
            ROOT / "build/runtime/d3d11-smoke/ordering-smoke.exe",
            ROOT / "build/runtime/d3d11-smoke/ordering-smoke-i386.exe",
            venus_runtime / "icd.d/virtio_icd.json",
            venus_runtime / "build.lock",
            venus_runtime / "artifacts.sha256",
        ])
        if args.legacy_api:
            legacy_dir = ROOT / "build/runtime/legacy-compat"
            selected_legacy = (
                ROOT / "build/runtime/d3d11-smoke/d3d11-window.exe"
                if args.legacy_api == "d3d11" and args.workload_abi == "x86_64"
                else legacy_dir / f"{args.legacy_api}-window-{args.workload_abi}.exe"
            )
            paths.extend(
                [
                    selected_legacy,
                    legacy_dir / "build.lock",
                    legacy_dir / "artifacts.sha256",
                ]
            )
            if args.legacy_api == "d3d9" and args.workload_abi == "x86_64":
                paths.append(legacy_dir / "legacy-helper-i386.exe")
            wine_arch = "i386-windows" if args.workload_abi == "i386" else "aarch64-windows"
            wine_root = ROOT / "build/runtime/proton-arm64/files/lib/wine" / wine_arch
            paths.extend(
                [
                    wine_root / f"{args.legacy_api}.dll",
                    wine_root / "wined3d.dll",
                    ROOT / "build/runtime/proton-arm64/files/bin-arm64/wine",
                ]
            )
            if args.legacy_api == "d3d10":
                paths.extend([wine_root / "d3d10core.dll", wine_root / "dxgi.dll"])
            elif args.legacy_api == "d3d11":
                paths.append(wine_root / "dxgi.dll")
            if args.workload_abi == "i386":
                paths.extend(
                    [
                        ROOT / "build/runtime/proton-arm64/files/lib/wine/aarch64-unix/libwow64fex.so",
                        ROOT / "build/runtime/proton-arm64/files/lib/wine/aarch64-windows/libwow64fex.dll",
                    ]
                )
            else:
                paths.extend(
                    [
                        ROOT / "build/runtime/proton-arm64/files/lib/wine/aarch64-unix/libarm64ecfex.so",
                        ROOT / "build/runtime/proton-arm64/files/lib/wine/aarch64-windows/libarm64ecfex.dll",
                    ]
                )
        elif args.workload_abi == "i386":
            if args.mode == "window" and supports_i386_nonlegacy(args.backend, "window"):
                legacy_dir = ROOT / "build/runtime/legacy-compat"
                paths.extend(
                    [
                        legacy_dir / "d3d11-window-i386.exe",
                        legacy_dir / "build.lock",
                        legacy_dir / "artifacts.sha256",
                    ]
                )
            else:
                paths.append(ROOT / "build/runtime/d3d11-smoke/d3d11-smoke-i386.exe")
            paths.extend(
                [
                    ROOT / "build/runtime/proton-arm64/files/lib/wine/aarch64-unix/libwow64fex.so",
                    ROOT / "build/runtime/proton-arm64/files/lib/wine/aarch64-windows/libwow64fex.dll",
                ]
            )
        if args.legacy_d3d9:
            paths.append(ROOT / "build/runtime/d3d11-smoke/d3d9-smoke-i386.exe")
        if args.d3d12_candidate:
            candidate = ROOT / "build/runtime/vkd3d-proton-3.0.1-arm64ec"
            paths.extend(
                [
                    ROOT / "build/runtime/d3d12-smoke/d3d12-smoke.exe",
                    ROOT / "build/runtime/d3d12-smoke/build.lock",
                    ROOT / "build/runtime/d3d12-smoke/artifacts.sha256",
                    candidate / "build.lock",
                    candidate / "artifacts.sha256",
                    candidate / "VP_D3D12_VKD3D_PROTON_profile.json",
                    candidate / "lib/wine/vkd3d-proton/aarch64-windows/d3d12.dll",
                    candidate / "lib/wine/vkd3d-proton/aarch64-windows/d3d12core.dll",
                    ROOT / "guest/runtime/graphics-contract-preflight.py",
                    ROOT / "config/graphics-catalogue.toml",
                ]
            )
        paths.extend(required_host_vulkan_artifacts(ROOT, backend.host_vulkan_lane))
    else:
        paths.extend([
            host.frameworks / "EGL.framework/Versions/A/EGL",
            host.frameworks / "GLESv2.framework/Versions/A/GLESv2",
            host.frameworks / "libepoxy.0.dylib",
            host.vulkan_library(backend.host_vulkan_lane),
        ])
    if args.dxvk_compat:
        paths.extend(
            [
                ROOT / "build/runtime/dxvk-compat/artifacts.sha256",
                ROOT / "guest/runtime/graphics-contract-preflight.py",
                ROOT / "config/graphics-catalogue.toml",
            ]
        )
    if backend.dxmt:
        if host.bundle is None:
            neptune_runtime = (
                ROOT / "build/runtime/neptune-pe32"
                if args.workload_abi == "i386"
                else ROOT / "build/runtime/neptune-arm64ec"
            )
            paths.extend([
                ROOT / "build/runtime/dxmt/lib/libdxmt-native.dylib",
                neptune_runtime / "d3d11.dll",
                neptune_runtime / "dxgi.dll",
                neptune_runtime / "nptunix.dll",
                neptune_runtime / "nptunix.so",
                neptune_runtime / "build.lock",
                neptune_runtime / "artifacts.sha256",
            ])
        else:
            paths.append(host.dxmt_library)
    missing = [str(path) for path in paths if not path.is_file()]
    if missing:
        parser.error("missing validation artifacts:\n  " + "\n  ".join(missing))
    unique_paths = list(dict.fromkeys(path.resolve() for path in paths))
    def identity_key(path: Path) -> str:
        try:
            return str(path.relative_to(ROOT.resolve()))
        except ValueError:
            return str(path)

    hashes = {identity_key(path): sha256(path) for path in unique_paths}
    identity = json.dumps(hashes, sort_keys=True).encode()
    bundle = "sha256-" + hashlib.sha256(identity).hexdigest()
    metadata = {
        "configuration_schema_version": 1,
        "bundle": bundle,
        "artifacts": hashes,
        "backend": D3D12_CANDIDATE_PROFILES[backend.host_vulkan_lane] if args.d3d12_candidate else args.backend,
        "workload_abi": args.workload_abi,
        "workload_api": (
            args.legacy_api
            if args.legacy_api
            else "d3d12"
            if args.d3d12_candidate
            else "d3d9"
            if args.legacy_d3d9
            else "d3d11"
        ),
        "helper_bitness": ["x86"] if args.legacy_api == "d3d9" and args.workload_abi == "x86_64" else [],
        "installer_bitness": ["x86"] if args.legacy_api == "d3d9" and args.workload_abi == "x86_64" else [],
        "legacy_fixture": bool(args.legacy_api),
        "legacy_stream_output_only": args.legacy_stream_output_only,
        "guest_runtime_variant": args.runtime_variant,
        "graphics_profile": (
            D3D12_CANDIDATE_PROFILES[backend.host_vulkan_lane]
            if args.d3d12_candidate
            else backend.graphics_profile
        ),
        "measurement_backend": backend.measurement_backend,
        "translator": "vkd3d-proton" if args.d3d12_candidate else backend.translator,
        "host_vulkan_lane": (
            host_vulkan_identity(ROOT, backend.host_vulkan_lane)
            if host.bundle is None
            else {
                "lane": backend.host_vulkan_lane,
                "driver": backend.host_vulkan_lane,
                "library": {
                    "path": str(host.vulkan_library(backend.host_vulkan_lane)),
                    "sha256": sha256(host.vulkan_library(backend.host_vulkan_lane)),
                },
                "manifest": None,
                "artifacts": {},
            }
        ),
        "host_launch": {
            "source": host.label,
            "bundle": str(host.bundle) if host.bundle is not None else None,
            "bundle_signature_verified": host.bundle is not None,
            "vmm": str(host.vmm),
            "renderer": str(host.renderer),
        },
        "dxvk_variant": (
            None
            if args.d3d12_candidate
            else
            "3.1.1-compat-shared-clear-fix"
            if args.dxvk_compat
            else "proton-bundled"
            if backend.translator == "dxvk"
            else None
        ),
        "vkd3d_variant": "3.0.1-candidate" if args.d3d12_candidate else None,
        "qualification_contract": (
            "vkd3d-proton-3.0.1-3b10bd7a"
            if args.d3d12_candidate
            else "dxvk-3.1.1-b1a1c99a"
            if args.dxvk_compat
            else None
        ),
        "macos": checked(["sw_vers"]),
        "machine": checked(["uname", "-m"]),
        "host_build": "release-with-symbols",
        "cpus": 4,
        "memory_mib": 4096,
        "cpu_policy": ["arm64.nosve", "arm64.nosme"],
        "graphics_debug": args.graphics_debug,
        "mode": args.mode,
        "fex_cache_mode": args.fex_cache_mode,
        "expected_standalone_fex_gpr_tso": args.expect_standalone_fex_gpr_tso,
        "window_benchmark": args.window_benchmark,
        "drawable_count": args.drawable_count or 3,
        "display_width": 1280,
        "display_height": 720,
        "display_scale_milli": 2000,
        "fullscreen": False,
        "cpu_sampling": "ps pcpu sampled about once per second; OS-decayed percentage, not a per-interval energy measurement",
        "memory_sampling": "sum of VMM and descendant RSS; shared physical pages may be counted more than once",
        "sample_scope": "VM boot, workload, and clean shutdown; not workload-only CPU averages",
        "cold_scope": "fresh guest prefix/cache disk; FEX cache is disabled or boot-local as recorded; host file and driver caches are not forcibly purged",
        "warm_scope": "same writable guest disk and runtime after clean cold shutdown; the FEX cache does not persist",
    }
    # Cold and warm samples belong to this same resolved launch. Their cache
    # state is a measured condition, not a second graphics configuration.
    configuration_id = "sha256-" + hashlib.sha256(
        json.dumps(metadata, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    metadata["configuration_id"] = configuration_id
    (directory / "inputs.json").write_text(
        json.dumps(metadata, indent=2, sort_keys=True) + "\n"
    )
    disk = directory / "runtime.ext4"
    try:
        with DiskLease(disk) as disk_lease:
            disk_lease.ensure_reusable()
            disk_lease.assert_owns(disk)
            subprocess.run(
                ["cp", "-c", str(host.seed_disk), str(disk)],
                check=True,
                timeout=30,
            )
            require_verified_clean(
                disk,
                directory / "preflight-fsck.log",
                description="validation seed clone",
            )
            caches = (
                ["cold", "warm"]
                if (
                    args.mode == "benchmark"
                    or args.d3d12_candidate
                    or args.window_benchmark
                    or args.legacy_api
                    or (
                        uses_host_window_fixture(args)
                    )
                )
                else ["cold"]
            )
            for cache in caches:
                status = run_one(
                    args,
                    directory,
                    disk,
                    cache,
                    bundle,
                    configuration_id,
                    host,
                    disk_lease,
                )
                if not args.no_qualification_write and not args.host_launch_audit:
                    guest_text = (directory / f"{cache}.log").read_text(errors="replace")
                    host_text = (directory / f"{cache}-host.log").read_text(errors="replace")
                    evidence = build_validation_evidence(
                        metadata=metadata,
                        guest_text=guest_text,
                        host_text=host_text,
                        fsck_path=directory / f"{cache}-fsck.log",
                        cache_label=cache,
                        status=status,
                        title_id=args.qualification_title_id,
                        game_build=args.qualification_game_build,
                    )
                    write_evidence(evidence)
                if status:
                    print(f"validation failed: {directory}", file=sys.stderr)
                    return status
    except (DiskLeaseError, Ext4ImageError) as error:
        parser.error(str(error))
    print(f"validated results: {directory}")
    return 0


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda _sig, _frame: sys.exit(143))
    raise SystemExit(main())
