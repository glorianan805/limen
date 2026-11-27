#!/usr/bin/env python3
"""Readback regression for MSC admission of vertex-only transform feedback.

Reuses the existing four-buffer XFB fixture and its value/counter/guard checks.
Assisted-by: LLM.
"""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--expect-regression", action="store_true",
                        help="Require the pre-fix MSC capture failure and passing MSL controls")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    driver, converter, output = [getattr(args, key).resolve()
                                 for key in ("driver", "converter", "output")]
    output.mkdir(parents=True, exist_ok=False)
    fixture = output / "fixture"
    fixture.mkdir()
    executable = fixture / "msc-transform-feedback"
    source_dir = root / "tools/tests"
    sources = [source_dir / name for name in
               ("geometry_xfb.c", "vertex_xfb_four.vert", "geometry_xfb_four.geom",
                "xfb_indirect_count.vert")]
    commands = [
        ["xcrun", "clang", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror",
         "-I" + str(driver / "loader"), str(sources[0]),
         "-L" + str(driver / "loader/lib"), "-lvulkan",
         "-Wl,-rpath," + str(driver / "loader/lib"), "-o", str(executable)]]
    for source, name in zip(sources[1:], ("vertex", "geometry", "count")):
        commands.append(["glslangValidator", "-V", str(source),
                         "-o", str(fixture / (name + ".spv"))])
    with (output / "build.log").open("w") as build_log:
        for command in commands:
            subprocess.run(command, check=True, stdout=build_log,
                           stderr=subprocess.STDOUT, timeout=60)

    base = {key: value for key, value in os.environ.items()
            if not key.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "LIMEN_TEST_"))}
    base.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib",
                DYLD_PRINT_LIBRARIES="1", VK_LOADER_DEBUG="driver",
                VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_MSC_DYLIB=str(converter),
                LIMEN_KK_CACHE_LOG="1", MESA_SHADER_CACHE_DISABLE="true")
    files = [*sources, executable, *sorted(fixture.glob("*.spv")),
             driver / "lib/libvulkan_kosmickrisp.dylib", driver / "build.lock",
             converter, Path(__file__).resolve(), root / "tools/msc_host_common.py"]
    inputs = {
        "scope": "Vertex-only four-buffer stream output: exact captured floats, independent counters and guard words; pause/resume across render passes",
        "expect_regression": args.expect_regression,
        "commands": commands,
        "environment": {key: value for key, value in base.items()
                        if key.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))},
        "sha256": {str(path): hashlib.sha256(path.read_bytes()).hexdigest()
                   for path in files},
    }
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    rows = []
    reason = "transform feedback requires MSL emulation"
    success_marker = "point transform-feedback counter resume passed"

    def run(mode, paused=False, strict=False):
        tag = mode + ("-pause-resume" if paused else "-capture") + ("-strict" if strict else "")
        environment = dict(base, LIMEN_KK_SHADER_COMPILER=mode,
                           LIMEN_KK_MSC_COMPARE="1" if strict else "0",
                           MESA_SHADER_CACHE_DIR=str(output / tag / "mesa"),
                           LIMEN_KK_METAL_CACHE_DIR=str(output / tag / "metal"))
        command = [str(executable), str(fixture / "vertex.spv"),
                   str(fixture / "geometry.spv"), str(fixture / "count.spv"),
                   "--vertex-only", "--geometry-only", "--four-buffers"]
        if paused:
            command.append("--pause-resume")
        proc = subprocess.run(command, env=environment, text=True,
                              capture_output=True, timeout=90)
        (output / (tag + ".stdout")).write_text(proc.stdout)
        (output / (tag + ".stderr")).write_text(proc.stderr)
        paths = Counter(re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", proc.stderr))
        require_converter = args.expect_regression and mode == "msc"
        loaded = verify_loaded_libraries(proc.stderr, driver, converter,
                                         "msc" if require_converter else "msl")
        capture_failed = bool(re.search(r"XFB(?:\[| buffer \d+ record| End counter)", proc.stderr))
        compiled = "ordinary-module geometry pipeline compiled" in proc.stdout
        readback_passed = proc.returncode == 0 and success_marker in proc.stdout
        if mode == "msl":
            passed = (readback_passed and not paths.get("msc") and not paths.get("failed"))
        elif args.expect_regression:
            passed = (proc.returncode == 1 and compiled and capture_failed and
                      paths.get("msc", 0) > 0 and not paths.get("msl") and
                      not paths.get("failed") and reason not in proc.stderr)
        elif strict:
            passed = (proc.returncode == 1 and not compiled and
                      "vkCreateGraphicsPipelines" in proc.stderr and
                      paths.get("failed", 0) > 0 and reason in proc.stderr and
                      not paths.get("msc") and not paths.get("msl") and
                      "LIMEN_KK_MSC_CACHE kind=" not in proc.stderr)
        else:
            passed = (readback_passed and paths.get("msl", 0) > 0 and
                      reason in proc.stderr and not paths.get("msc") and
                      not paths.get("failed") and
                      "LIMEN_KK_MSC_CACHE kind=" not in proc.stderr)
        row = {
            "tag": tag, "command": command, "exit": proc.returncode,
            "compiler_paths": dict(paths), "loader": loaded,
            "pipeline_created": compiled, "readback_passed": readback_passed,
            "capture_failure_detected": capture_failed,
            "expected_end_counters": [168, 56, 84, 112] if paused else [96, 32, 48, 64],
            "xfb_records_per_buffer": 6 if paused else 3,
            "success": bool(passed and loaded["verified"]),
        }
        rows.append(row)
        (output / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
        print(json.dumps({key: row[key] for key in
                          ("tag", "exit", "compiler_paths", "readback_passed", "success")}),
              flush=True)
        if not row["success"]:
            raise RuntimeError(f"{tag} did not meet its control: {proc.stderr[-2400:]}")

    run("msl")
    run("msc")
    run("msl", paused=True)
    run("msc", paused=True)
    if not args.expect_regression:
        run("msc", strict=True)
    summary = {"processes": len(rows), "successful_controls": sum(row["success"] for row in rows),
               "readback_passes": sum(row["readback_passed"] for row in rows),
               "verified_pre_fix_capture_failures": sum(row["capture_failure_detected"] for row in rows)
                   if args.expect_regression else 0,
               "expected_strict_rejections": 0 if args.expect_regression else 1}
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print("MSC_TRANSFORM_FEEDBACK_OK " + json.dumps(summary), flush=True)


if __name__ == "__main__":
    main()
