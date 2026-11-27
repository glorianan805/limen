#!/usr/bin/env python3
"""Check live cube/cube-array minLOD with preserved explicit gradients."""
import argparse
from collections import Counter
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import signal
import struct
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_compiler_selection, verify_loaded_libraries

FEATURE_LINE = "MSC_CUBE_FEATURES minLod=1 imageCubeArray=1 samplerAnisotropy=1 all_other_features=0"
PHASES = [("original-flat", 0, 0, 0), ("forced-integer", 0, 2, 1),
          ("forced-fractional", 0, 2.125, 1), ("base-mip-one", 1, 2.125, 1),
          ("restored-flat", 0, 0, 0)]
TOLERANCE = 0.001


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def save(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def environment():
    return {key: value for key, value in os.environ.items()
            if not key.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "LIMEN_TEST_", "DXIL_"))}


def build_fixture(driver, output):
    root = Path(__file__).resolve().parents[2]
    sources = [root / "tools/tests/msc_cube_gradients.c", root / "tools/tests/msc_cube_gradients.comp",
               Path(__file__).resolve()]
    output.mkdir(parents=True, exist_ok=False)
    snapshot = output / "sources"
    snapshot.mkdir()
    for path in sources:
        shutil.copyfile(path, snapshot / path.name)
    tools = {name: Path("/opt/homebrew/bin") / name for name in ("glslangValidator", "spirv-val", "spirv-dis")}
    tools["clang"] = Path("/usr/bin/clang")
    manifest = {"success": False, "sources": {str(p): digest(p) for p in sources},
                "tools": {name: {"path": str(path), "sha256": digest(path)} for name, path in tools.items()},
                "commands": []}

    def run(args):
        args = [str(x) for x in args]
        result = subprocess.run(args, env=environment(), capture_output=True, text=True, timeout=60)
        manifest["commands"].append({"command": args, "exit": result.returncode,
                                    "stdout": result.stdout, "stderr": result.stderr})
        save(output / "build-inputs.json", manifest)
        if result.returncode:
            raise RuntimeError(f"Build failed: {args}\n{result.stderr}")

    try:
        run([tools["glslangValidator"], "-V", "--target-env", "vulkan1.2", sources[1], "-o", output / "cube.spv"])
        run([tools["spirv-val"], "--target-env", "vulkan1.2", output / "cube.spv"])
        run([tools["spirv-dis"], output / "cube.spv", "-o", output / "cube.spvasm"])
        assembly = (output / "cube.spvasm").read_text()
        if len(re.findall(r"OpImageSampleExplicitLod[^\n]*\bGrad\b", assembly)) != 2:
            raise RuntimeError("Expected exactly two live cube/cube-array Grad operations")
        if len(re.findall(r"OpTypeImage[^\n]*\bCube\b", assembly)) != 2:
            raise RuntimeError("Expected cube and cube-array image types")
        run([tools["clang"], "-O2", "-Wall", "-Wextra", "-Werror", "-I/opt/homebrew/include",
             sources[0], "-L" + str(driver / "loader/lib"), "-lvulkan.1",
             "-Wl,-rpath," + str(driver / "loader/lib"), "-lm", "-o", output / "msc-cube-gradients"])
        outputs = [output / "msc-cube-gradients", output / "cube.spv", output / "cube.spvasm", *snapshot.iterdir()]
        manifest["outputs"] = {str(p): digest(p) for p in outputs}
        manifest["headers"] = {str(p): digest(p) for p in Path("/opt/homebrew/include/vulkan").glob("*.h")}
        manifest["success"] = True
    finally:
        save(output / "build-inputs.json", manifest)
    return output


def validate_build(build):
    manifest = json.loads((build / "build-inputs.json").read_text())
    if manifest.get("success") is not True:
        raise RuntimeError("Incomplete fixture build")
    for name, expected in manifest["outputs"].items():
        if digest(Path(name)) != expected:
            raise RuntimeError(f"Frozen fixture changed: {name}")


def f32(x):
    return struct.unpack("=f", struct.pack("=f", x))[0]


def pixel(cube, face, mip, x, y, pattern):
    side = 64 >> mip
    u, v = (x + 0.5) / side, (y + 0.5) / side
    return [f32(0.0625 * (cube + 1) + 0.03125 * face + 0.015625 * mip +
                ((u * u + v * v) if pattern else 0)),
            f32(0.125 + 0.03125 * mip + (0.0625 * u + 0.03125 * v if pattern else 0)),
            f32(0.0625 * (cube * 6 + face + 1) + (0.125 * u * v if pattern else 0)), 1.0]


def bilinear(cube, face, mip, u, v, pattern):
    side = 64 >> mip
    x, y = u * side - 0.5, v * side - 0.5
    ix, iy = math.floor(x), math.floor(y)
    fx, fy = x - ix, y - iy
    if not (0 <= ix < side - 1 and 0 <= iy < side - 1):
        raise RuntimeError("Oracle footprint crossed an unqualified cube seam")
    values = [0.0] * 4
    for j in range(2):
        for i in range(2):
            weight = (fx if i else 1 - fx) * (fy if j else 1 - fy)
            for c, value in enumerate(pixel(cube, face, mip, ix + i, iy + j, pattern)):
                values[c] += value * weight
    return values


def expected_sample(case, phase, anisotropy, gradient):
    face, kind, footprint = case % 6, (case // 6) % 3, case // 18
    cube = max(kind - 1, 0)
    _, _, minimum, pattern = PHASES[phase]
    lod = minimum if pattern else 0.25
    lower = math.floor(lod)
    fraction = lod - lower
    # The diagnostic deliberately stays in the interior of each cube face.
    # Its explicit gradients vary the homogeneous major coordinate in two arms.
    n = anisotropy if gradient and pattern else 1
    offsets = [(i + 1) / (n + 1) - 0.5 for i in range(n)]
    values = [0.0] * 4
    for offset in offsets:
        s, t, major = f32(0.22), f32(-0.14), 1.0
        if footprint == 1:
            t += 0.8 * offset
        else:
            s += 0.8 * offset
            if footprint >= 2:
                s += 0.5 * f32(0.22) * offset
                t += 0.5 * f32(-0.14) * offset
                major += 0.5 * offset
        u, v = 0.5 * s / major + 0.5, 0.5 * t / major + 0.5
        a = bilinear(cube, face, lower, u, v, pattern)
        b = bilinear(cube, face, lower + 1, u, v, pattern)
        for component in range(4):
            values[component] += ((1 - fraction) * a[component] + fraction * b[component]) / n
    return values


def check_records(records, anisotropy, bias):
    profiles = [x for x in records if x.get("kind") == "profile"]
    phases = [x for x in records if x.get("kind") == "phase"]
    summaries = [x for x in records if x.get("kind") == "summary"]
    checks = {"records": len(records) == 7 and len(profiles) == len(summaries) == 1 and len(phases) == 5}
    checks["profile"] = len(profiles) == 1 and all(profiles[0].get(k) == v for k, v in {
        "anisotropy": anisotropy, "sampler_bias": bias, "sampler_min_lod": 0.25,
        "sampler_max_lod": 0.25, "cases": 72, "pipeline_count": 1}.items())
    checks["summary"] = summaries == [{"kind": "summary", "phases": 5, "pipelines": 1,
        "components": 2880, "guards": 1515, "marker_checks": 5, "guard_mismatches": 0}]
    mismatches = []
    max_error = separation = max_scale_error = 0.0
    shape = len(phases) == 5
    for phase, row in enumerate(phases):
        if phase >= 5:
            shape = False
            break
        name, base, minimum, pattern = PHASES[phase]
        shape &= all(row.get(k) == v for k, v in {"name": name, "base_mip": base,
            "view_min_lod": minimum, "pattern": pattern, "guards": 303,
            "guard_mismatches": 0, "marker": 0x51a7c0de}.items())
        samples = row.get("samples", [])
        shape &= len(samples) == 72
        converted = []
        for case, words in enumerate(samples):
            if case >= 72 or len(words) != 8 or any(type(x) is not int or not 0 <= x <= 0xffffffff for x in words):
                shape = False
                continue
            actual = [struct.unpack("=f", struct.pack("=I", x))[0] for x in words]
            converted.append(actual)
            expected = expected_sample(case, phase, anisotropy, True) + expected_sample(case, phase, anisotropy, False)
            separation = max(separation, max(abs(expected[i] - expected[i + 4]) for i in range(4)))
            for component, (a, e) in enumerate(zip(actual, expected)):
                error = abs(a - e) if math.isfinite(a) else math.inf
                max_error = max(max_error, error)
                if error > TOLERANCE:
                    mismatches.append({"phase": name, "case": case, "component": component, "actual": a, "expected": e})
        if len(converted) == 72:
            for i in range(18):
                max_scale_error = max(max_scale_error, max(abs(a - b) for a, b in zip(converted[36 + i], converted[54 + i])))
    checks.update(shape=bool(shape), oracle=bool(shape) and not mismatches,
                  homogeneous_scale_invariance=bool(shape) and max_scale_error <= TOLERANCE,
                  sensitive_anisotropy_oracle=anisotropy == 1 or separation > 4 * TOLERANCE)
    return checks, {"mismatches": mismatches, "max_error": max_error,
                    "anisotropic_point_separation": separation, "max_scale_error": max_scale_error}


def invoke(command, env, timeout):
    process = subprocess.Popen(command, env=env, text=True, stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE, start_new_session=True)
    timed_out = False
    try:
        stdout, stderr = process.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        stdout, stderr = process.communicate()
    return process.returncode, stdout, stderr, timed_out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--build", type=Path)
    parser.add_argument("--build-only", action="store_true")
    parser.add_argument("--mode", choices=("msl", "msc", "both"), default="both")
    parser.add_argument("--anisotropy", type=int, choices=(1, 4), default=4)
    parser.add_argument("--sampler-bias", type=int, choices=(0, 2), default=0)
    parser.add_argument("--timeout", type=int, default=60)
    args = parser.parse_args()
    if not 1 <= args.timeout <= 120:
        parser.error("--timeout must be 1..120 seconds")
    driver, converter, output = [getattr(args, x).resolve() for x in ("driver", "converter", "output")]
    output.mkdir(parents=True, exist_ok=False)
    build = args.build.resolve() if args.build else build_fixture(driver, output / "build")
    validate_build(build)
    if args.build_only:
        print(json.dumps({"built": True, "gpu_run": False, "build": str(build)}))
        return 0
    env = environment()
    env.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib", DYLD_PRINT_LIBRARIES="1",
               VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
               LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1",
               LIMEN_KK_CACHE_LOG="1", LIMEN_KK_METAL_CACHE_DIR="0", MESA_SHADER_CACHE_DISABLE="true")
    paths = [driver / "lib/libvulkan_kosmickrisp.dylib", driver / "build.lock",
             driver / "lib/libSPIRV-Tools.dylib", driver / "loader/lib/libvulkan.1.dylib", converter,
             build / "build-inputs.json", build / "msc-cube-gradients", build / "cube.spv",
             Path(__file__).resolve(), Path(__file__).resolve().parents[1] / "msc_host_common.py"]
    identities = {str(p): digest(p) for p in paths}
    save(output / "inputs.json", {"driver": str(driver), "build": str(build), "sha256": identities,
        "anisotropy": args.anisotropy, "sampler_bias": args.sampler_bias, "strict_native": True,
        "environment": {k: v for k, v in env.items() if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))}})
    results = []
    for mode in (("msl", "msc") if args.mode == "both" else (args.mode,)):
        run_env = dict(env, LIMEN_KK_SHADER_COMPILER=mode)
        command = [str(build / "msc-cube-gradients"), str(build / "cube.spv"),
                   str(args.anisotropy), str(args.sampler_bias)]
        code, stdout, stderr, timed_out = invoke(command, run_env, args.timeout)
        (output / f"{mode}.stdout").write_text(stdout)
        (output / f"{mode}.stderr").write_text(stderr)
        error = None
        try:
            records = [json.loads(line) for line in stdout.splitlines() if line.strip()]
            if any(not isinstance(row, dict) for row in records):
                raise ValueError("Expected object records")
        except (ValueError, TypeError) as exc:
            records, error = [], str(exc)
        checks, oracle = check_records(records, args.anisotropy, args.sampler_bias)
        loaded = verify_loaded_libraries(stderr, driver, converter, mode)
        selection = verify_compiler_selection(stderr)
        compilers = dict(Counter(re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", stderr)))
        compiler_ok = selection["verified"] and compilers == {"msc": 1} if mode == "msc" else (
            not compilers and not loaded["loaded"]["converter"])
        checks.update(completed=code == 0 and not timed_out, parsed=error is None,
                      loaded_libraries=loaded["verified"], compiler_selection=compiler_ok,
                      enabled_features=stderr.count(FEATURE_LINE) == 1,
                      immutable_inputs=all(digest(Path(p)) == h for p, h in identities.items()))
        row = {"mode": mode, "command": command, "exit": code, "timeout": timed_out,
               "checks": checks, "oracle": oracle, "records": records, "loader": loaded,
               "compiler_paths": compilers, "parse_error": error, "success": all(checks.values())}
        results.append(row)
        save(output / "results.json", results)
        print(json.dumps({"mode": mode, "success": row["success"], "mismatches": len(oracle["mismatches"]),
                          "max_error": oracle["max_error"], "failed_checks": [k for k, v in checks.items() if not v]}), flush=True)
    summary = {"success": all(row["success"] for row in results), "processes": len(results),
               "components_per_process": 2880, "guards_per_process": 1515, "phases_per_process": 5,
               "anisotropy": args.anisotropy, "sampler_bias": args.sampler_bias}
    if len(results) == 2 and all(row["checks"]["shape"] for row in results):
        floats = [[struct.unpack("=f", struct.pack("=I", word))[0]
                   for phase in row["records"] if phase.get("kind") == "phase"
                   for sample in phase["samples"] for word in sample] for row in results]
        summary["max_msl_msc_difference"] = max(abs(a - b) for a, b in zip(*floats))
    save(output / "summary.json", summary)
    return 0 if summary["success"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
