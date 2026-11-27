#!/usr/bin/env python3
"""Prepare frozen A2 inputs or qualify them on native AArch64 Linux.

This tool never starts a VM or container. Lane 0 supplies the isolated builder.
The native checks exercise the Linux ELF loader and existing synthetic CPU
controls; they do not prove Vulkan-loader/device operation or game capture.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import struct
import subprocess
import sys
from datetime import datetime, timezone

LAYER_SHA256 = "eada47e2f01827bd22bad315b9a1c81f4a50b840adf0c39b0fef537dace9727d"
REGISTRY_SHA256 = "264d0d7350e37d70c82407fb430d085040fc01a9a961d43dec8c2d6ed1dfd183"
HEADERS_COMMIT = "e3b1eec08173d6b825cd3ac88c885a63b621504a"
SDK_IMAGE = ("registry.gitlab.steamos.cloud/proton/steamrt4/sdk/arm64-llvm"
             "@sha256:99db33ac7a587feb12e91150787b5e7ca5380d5506ae019574b44d3c7b611f7a")
TOOLS = (
    "msc_guest_profile_layer.c", "msc_guest_profile.py",
    "msc_fossilize_host.py", "msc_host_common.py",
    "tests/msc_guest_profile_symbols.c", "tests/msc_guest_profile_mock.c",
    "tests/test_msc_guest_profile.py", "tests/msc_guest_profile_arm64.py",
)
CAPTURE = (
    "msc_guest_profile_registry.h", "VkLayer_LIMEN_msc_device_capture.json",
    "preparation.json",
)


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def write_json(path, value):
    Path(path).write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")


def git_head(path):
    return subprocess.check_output(
        ["git", "-C", str(path), "rev-parse", "HEAD"], text=True).strip()


def inventory(root):
    result = {}
    for path in sorted(root.rglob("*")):
        if path.is_symlink():
            raise ValueError(f"bundle symlink is not allowed: {path}")
        if path.is_file() and path.name != "bundle.json":
            result[str(path.relative_to(root))] = digest(path)
    return result


def prepare(args):
    project, capture, headers = (p.resolve() for p in
                                 (args.project, args.capture, args.headers))
    if digest(project / "tools/msc_guest_profile_layer.c") != LAYER_SHA256:
        raise ValueError("capture-layer source differs from the reviewed A2 source")
    if digest(capture / "msc_guest_profile_layer.c") != LAYER_SHA256:
        raise ValueError("prepared capture source differs from the reviewed A2 source")
    if git_head(headers) != HEADERS_COMMIT:
        raise ValueError("Vulkan-Headers checkout differs from the reviewed pin")
    if digest(headers / "registry/vk.xml") != REGISTRY_SHA256:
        raise ValueError("Vulkan registry differs from the reviewed pin")
    prep = json.loads((capture / "preparation.json").read_text())
    if (prep["source_sha256"], prep["registry_sha256"]) != (LAYER_SHA256, REGISTRY_SHA256):
        raise ValueError("capture preparation provenance differs from the reviewed pin")
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    for name in TOOLS:
        target = output / "tools" / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(project / "tools" / name, target)
    for name in CAPTURE:
        target = output / "capture" / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(capture / name, target)
    shutil.copytree(headers / "include", output / "headers/include")
    (output / "headers/registry").mkdir()
    shutil.copyfile(headers / "registry/vk.xml", output / "headers/registry/vk.xml")
    value = dict(schema=1, prepared_at=datetime.now(timezone.utc).isoformat(),
                 project_commit=git_head(project), headers_commit=HEADERS_COMMIT,
                 layer_sha256=LAYER_SHA256, registry_sha256=REGISTRY_SHA256,
                 sdk_image=SDK_IMAGE, native_build_run=False,
                 vulkan_loader_device_run=False, game_capture_run=False,
                 files=inventory(output))
    write_json(output / "bundle.json", value)
    print(json.dumps({"bundle": str(output), "files": len(value["files"]),
                      "manifest_sha256": digest(output / "bundle.json"),
                      "native_build_run": False}, sort_keys=True))


def verify(bundle):
    manifest = json.loads((bundle / "bundle.json").read_text())
    if manifest["schema"] != 1 or manifest["sdk_image"] != SDK_IMAGE:
        raise ValueError("unsupported bundle or SDK identity")
    if manifest["files"] != inventory(bundle):
        raise ValueError("bundle inventory changed")
    for path, expected in [
        (bundle / "tools/msc_guest_profile_layer.c", LAYER_SHA256),
        (bundle / "headers/registry/vk.xml", REGISTRY_SHA256),
    ]:
        if digest(path) != expected:
            raise ValueError(f"reviewed input changed: {path}")
    return manifest


def native(args):
    bundle = args.bundle.resolve()
    manifest = verify(bundle)
    if platform.system() != "Linux" or platform.machine() not in ("aarch64", "arm64"):
        raise ValueError("native checks require Linux AArch64; no cross-build fallback")
    output = args.output.resolve()
    if output == bundle or bundle in output.parents:
        raise ValueError("native output must be outside the read-only bundle")
    output.mkdir(parents=True, exist_ok=False)
    (output / "tmp").mkdir()
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1", TMPDIR=str(output / "tmp"),
               CCACHE_DISABLE="1")
    for key in ("LD_PRELOAD", "LD_LIBRARY_PATH", "LD_DEBUG", "PYTHONPATH"):
        env.pop(key, None)
    commands = []
    summary = dict(
        schema=1, scope="Native AArch64 Linux ELF and synthetic CPU controls only",
        started_at=datetime.now(timezone.utc).isoformat(),
        bundle_manifest_sha256=digest(bundle / "bundle.json"),
        project_commit=manifest["project_commit"], sdk_image_expected=SDK_IMAGE,
        sdk_image_identity_requires_lane0_inspect=True,
        machine=platform.machine(), system=platform.system(),
        native_cpu_pass=False, vulkan_loader_device_run=False,
        game_capture_run=False, gpu_run=False,
    )

    def run(label, argv, *, extra_env=None, required=True):
        command_env = dict(env)
        command_env.update(extra_env or {})
        row = dict(label=label, argv=[str(x) for x in argv])
        try:
            result = subprocess.run(row["argv"], cwd=bundle, env=command_env,
                                    capture_output=True, text=True, timeout=60)
            row.update(exit=result.returncode, stdout=result.stdout, stderr=result.stderr)
        except subprocess.TimeoutExpired as error:
            row.update(exit=None, timeout_seconds=60,
                       stdout=(error.stdout or b"").decode(errors="replace")
                       if isinstance(error.stdout, bytes) else (error.stdout or ""),
                       stderr=(error.stderr or b"").decode(errors="replace")
                       if isinstance(error.stderr, bytes) else (error.stderr or ""))
            commands.append(row)
            write_json(output / "commands.json", commands)
            raise RuntimeError(f"{label} exceeded its 60-second bound") from error
        commands.append(row)
        write_json(output / "commands.json", commands)
        if required and result.returncode:
            raise RuntimeError(f"{label} failed; inspect commands.json")
        return result.stdout, result.stderr

    try:
        original_cc = shutil.which("gcc")
        if not original_cc:
            raise RuntimeError("pinned SDK has no gcc-compatible compiler invocation")
        # Preserve argv[0]: ccache and LLVM tools dispatch using the invoked name.
        # Hashing a resolved path must never replace the invocation path.
        original_version, _ = run("compiler-path-version", [original_cc, "--version"])
        original_real = Path(original_cc).resolve()
        cc = original_cc
        if original_real.name == "ccache":
            cc = None
            for directory in env.get("PATH", "").split(os.pathsep):
                if not directory:
                    continue
                candidate = Path(directory) / Path(original_cc).name
                if not candidate.is_file() or not os.access(candidate, os.X_OK):
                    continue
                if candidate.resolve() == original_real:
                    continue
                version, _ = run("compiler-direct-version", [candidate, "--version"])
                if version == original_version:
                    cc = str(candidate)
                    break
            if cc is None:
                raise RuntimeError("cannot identify the exact compiler behind ccache")
        compiler_real = Path(cc).resolve()
        if compiler_real.name == "ccache":
            raise RuntimeError("compiler identity still resolves only to ccache")
        if "clang version" in original_version.lower():
            compiler_family = "clang"
        elif "gcc" in original_version.lower() or "free software foundation" in original_version.lower():
            compiler_family = "gcc"
        else:
            raise RuntimeError("compiler family is not reviewed Clang or GCC")
        tool_paths = {"compiler": cc}
        for name in ("readelf", "nm", "ld"):
            found = shutil.which(name)
            if not found:
                raise RuntimeError(f"pinned SDK has no {name}")
            tool_paths[name] = found
            run(name + "-version", [found, "--version"])
        target, _ = run("compiler-target", [cc, "-dumpmachine"])
        if not target.strip().startswith("aarch64") or "linux" not in target:
            raise RuntimeError("compiler is not native AArch64 Linux")
        if compiler_family == "clang":
            run("clang-resource-dir", [cc, "-print-resource-dir"])
            run("clang-search-dirs", [cc, "-print-search-dirs"])
            # -### prints effective driver/cc1/linker options without executing them.
            run("clang-driver-options", [cc, "-###", "-x", "c", "/dev/null",
                                         "-o", str(output / "metadata-not-built")])
            if (output / "metadata-not-built").exists():
                raise RuntimeError("metadata-only driver probe created an artifact")
        else:
            run("gcc-sysroot", [cc, "-print-sysroot"])
            cc1, _ = run("gcc-cc1", [cc, "-print-prog-name=cc1"])
            cc1_path = Path(cc1.strip())
            if cc1_path.is_file():
                tool_paths["cc1"] = str(cc1_path)
        run("package-versions", ["dpkg-query", "-W", "gcc", "binutils", "ccache",
                                "libc6", "libc6-dev", "python3"], required=False)
        summary["compiler_selection"] = dict(
            family=compiler_family, target=target.strip(),
            original_invocation=original_cc, original_resolved=str(original_real),
            original_resolved_sha256=digest(original_real),
            selected_invocation=cc, compiler_binary=str(compiler_real),
            compiler_binary_sha256=digest(compiler_real),
            bypassed_ccache=original_real.name == "ccache")
        summary["tools"] = {
            name: dict(invocation=path, resolved=str(Path(path).resolve()),
                       sha256=digest(path)) for name, path in tool_paths.items()}
        for path in (Path("/etc/os-release"), Path("/proc/self/mountinfo")):
            shutil.copyfile(path, output / path.name)
        layer = output / "liblimen_msc_device_capture.so"
        symbols = output / "msc-guest-profile-symbols"
        mock = output / "msc-guest-profile-mock"
        common = [cc, "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror",
                  "-I", str(bundle / "headers/include"), "-I", str(bundle / "capture")]
        run("build-layer", common + ["-fvisibility=hidden", "-fPIC", "-shared",
            "-pthread", str(bundle / "tools/msc_guest_profile_layer.c"), "-o", str(layer)])
        run("build-symbol-control", common + ["-rdynamic",
            str(bundle / "tools/tests/msc_guest_profile_symbols.c"), "-ldl", "-o", str(symbols)])
        run("build-native-control", common + ["-pthread",
            str(bundle / "tools/tests/msc_guest_profile_mock.c"), "-o", str(mock)])
        for path in (layer, symbols, mock):
            raw = path.read_bytes()[:64]
            if raw[:6] != b"\x7fELF\x02\x01" or struct.unpack_from("<H", raw, 18)[0] != 183:
                raise RuntimeError(f"not a little-endian ELF64 AArch64 artifact: {path}")
        if struct.unpack_from("<H", layer.read_bytes(), 16)[0] != 3:
            raise RuntimeError("capture layer is not an ELF shared object")
        exports, _ = run("layer-exports", [tool_paths["nm"], "-D", "--defined-only", str(layer)])
        names = [line.split()[-1] for line in exports.splitlines() if line.strip()]
        if names != ["vkNegotiateLoaderLayerInterfaceVersion"]:
            raise RuntimeError(f"unexpected public layer symbols: {names}")
        run("layer-elf", [tool_paths["readelf"], "-h", str(layer)])
        dynamic, _ = run("layer-dynamic", [tool_paths["readelf"], "-dW", str(layer)])
        if re.search(r"NEEDED.*(?:vulkan|vulkan_)", dynamic, re.I):
            raise RuntimeError("CPU control must not link a Vulkan loader or ICD")
        program, _ = run("symbol-program-headers", [tool_paths["readelf"], "-lW", str(symbols)])
        match = re.search(r"Requesting program interpreter: ([^\]]+)\]", program)
        if not match:
            raise RuntimeError("ELF interpreter was not recorded")
        interpreter = Path(match.group(1))
        summary["elf_interpreter"] = dict(path=str(interpreter),
            resolved=str(interpreter.resolve()), sha256=digest(interpreter))
        stdout, trace = run("elf-private-callbacks", [symbols, layer, "private"],
                            extra_env={"LD_DEBUG": "libs,files"})
        callback = json.loads(stdout)
        if not (callback["matched"] and callback["private_callbacks"] == 6
                and callback["exported_callbacks"] == 0):
            raise RuntimeError("ELF callback-private control failed")
        if "calling init: " + str(layer) not in trace:
            raise RuntimeError("dynamic-loader trace does not prove the tested layer was loaded")
        if re.search(r"calling init: .*libvulkan", trace, re.I):
            raise RuntimeError("unexpected Vulkan loader/ICD in CPU-only control")
        summary["elf_callbacks"] = callback
        _, test_log = run("native-existing-tests", [sys.executable, "-m", "unittest",
            "discover", "-s", str(bundle / "tools/tests"), "-p", "test_msc_guest_profile.py", "-v"],
            extra_env={
                "LIMEN_MSC_GUEST_PROFILE_NATIVE": str(mock),
                "LIMEN_MSC_GUEST_PROFILE_REGISTRY": str(bundle / "headers/registry/vk.xml"),
                "LIMEN_MSC_GUEST_PROFILE_TMP": str(output / "tmp"),
            })
        if not re.search(r"Ran 27 tests\b", test_log) or re.search(r"skipped|FAILED|ERROR", test_log):
            raise RuntimeError("expected all 27 existing tests with no skipped native controls")
        shutil.copyfile(bundle / "capture/VkLayer_LIMEN_msc_device_capture.json",
                        output / "VkLayer_LIMEN_msc_device_capture.json")
        summary["artifacts"] = {path.name: digest(path) for path in (layer, symbols, mock)}
        summary["native_cpu_pass"] = True
    except Exception as error:
        summary["error"] = str(error)
        raise
    finally:
        summary["finished_at"] = datetime.now(timezone.utc).isoformat()
        write_json(output / "summary.json", summary)
        print(json.dumps(summary, sort_keys=True))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    prep = commands.add_parser("prepare", help="freeze input files; no native compilation")
    prep.add_argument("--project", type=Path, required=True)
    prep.add_argument("--capture", type=Path, required=True)
    prep.add_argument("--headers", type=Path, required=True)
    prep.add_argument("--output", type=Path, required=True)
    prep.set_defaults(action=prepare)
    check = commands.add_parser("verify", help="verify the frozen bundle without compilation")
    check.add_argument("--bundle", type=Path, required=True)
    check.set_defaults(action=lambda a: print(json.dumps({
        "verified_files": len(verify(a.bundle.resolve())["files"]),
        "native_build_run": False})))
    run = commands.add_parser("native", help="run only inside lane 0's native ARM64 Linux builder")
    run.add_argument("--bundle", type=Path, required=True)
    run.add_argument("--output", type=Path, required=True)
    run.set_defaults(action=native)
    args = parser.parse_args()
    try:
        args.action(args)
    except (ValueError, RuntimeError, OSError) as error:
        parser.exit(1, f"msc_guest_profile_arm64: {error}\n")


if __name__ == "__main__":
    main()
