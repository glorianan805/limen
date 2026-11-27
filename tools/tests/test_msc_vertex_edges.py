#!/usr/bin/env python3
"""Verify logical vertex tails, unaligned attributes and large mapped offsets."""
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
    for name in ("driver", "converter", "fixture", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--grouped-vertex-fetch", choices=("0", "1"),
                        help="set the switch when testing a grouped-fetch diagnostic driver")
    parser.add_argument("--driver-env", action="append", default=[], help="explicit runtime switch NAME=VALUE")
    args = parser.parse_args()
    driver, converter, fixture, output = [getattr(args, name).resolve()
                                         for name in ("driver", "converter", "fixture", "output")]
    output.mkdir(parents=True, exist_ok=False)
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "LIMEN_TEST_"))}
    base.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib", DYLD_PRINT_LIBRARIES="1",
                VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1",
                LIMEN_KK_CACHE_LOG="1", LIMEN_KK_MSC_VERTEX_LOG="1",
                MESA_SHADER_CACHE_DISABLE="false")
    for setting in args.driver_env:
        name, sep, value = setting.partition("=")
        if not sep or not name.startswith("LIMEN_KK_"):
            parser.error("--driver-env requires LIMEN_KK_NAME=VALUE")
        base[name] = value
    if args.grouped_vertex_fetch is not None:
        base["LIMEN_KK_MSC_VERTEX_GROUPED"] = args.grouped_vertex_fetch
    files = [driver / "lib/libvulkan_kosmickrisp.dylib", driver / "build.lock",
             converter, fixture / "msc-vertex-robustness", fixture / "build-manifest.json",
             Path(__file__).resolve(), *sorted(fixture.glob("*.spv"))]
    inputs = {"scope": "valid/short/null vertex input, logical tails, word-crossing RGBA, mapped high offsets",
              "environment": {k: v for k, v in base.items()
                              if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))},
              "sha256": {str(path): hashlib.sha256(path.read_bytes()).hexdigest() for path in files}}
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    rows = []
    cases = [("baseline", None, 0, "valid")]
    cases += [(name, option, value, profile) for name, option, value in
              (("tail8", "logical-tail", 8), ("tail16", "logical-tail", 16),
               ("unaligned8", "unaligned", 8), ("unaligned16", "unaligned", 16),
               ("offset2g", "large-offset", 2), ("offset4g", "large-offset", 4))
              for profile in ("valid", "range", "null")]
    for name, option, value, profile in cases:
        tail = value if option == "logical-tail" else 0
        unaligned = value if option == "unaligned" else 0
        gib = value if option == "large-offset" else 0
        component_bytes = (tail or unaligned) // 8
        attribute_offset = component_bytes if unaligned else 4 if tail else 16
        size = 128
        if component_bytes:
            size = attribute_offset + (4 if unaligned else 1) * component_bytes
        if gib:
            size = (gib << 30) + 65536
        for mode in ("msl", "msc"):
            tag = f"{mode}-{name}-{profile}"
            env = dict(base, LIMEN_KK_SHADER_COMPILER=mode,
                       MESA_SHADER_CACHE_DIR=str(output / tag / "mesa"),
                       LIMEN_KK_METAL_CACHE_DIR=str(output / tag / "metal"))
            command = [str(fixture / "msc-vertex-robustness"), str(fixture / "active.vert.spv"),
                       str(fixture / "color.frag.spv"), profile]
            if option:
                command.append(f"--{option}={value}")
            timed_out = False
            try:
                proc = subprocess.run(command, env=env, text=True, capture_output=True, timeout=45)
                stdout, stderr, returncode = proc.stdout, proc.stderr, proc.returncode
            except subprocess.TimeoutExpired as error:
                def text(value):
                    return value.decode(errors="replace") if isinstance(value, bytes) else value or ""
                stdout, stderr, returncode = text(error.stdout), text(error.stderr), None
                timed_out = True
            (output / (tag + ".stdout")).write_text(stdout)
            (output / (tag + ".stderr")).write_text(stderr)
            try:
                pixels = json.loads(stdout)
            except (ValueError, TypeError):
                pixels = {}
            loaded = verify_loaded_libraries(stderr, driver, converter, mode)
            paths = dict(Counter(re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", stderr)))
            robust, null = int(profile == "range"), int(profile == "null")
            expected_features = {"robustBufferAccess": robust, "robustBufferAccess2": robust,
                                 "nullDescriptor": null, "pipelineRobustness": 0,
                                 "graphicsPipelineLibrary": 0, "storageInputOutput16": 0,
                                 "shaderInt16": 0, "sparseBinding": int(bool(gib)),
                                 "sparseResidencyBuffer": int(bool(gib))}
            large = gib << 30
            edge = pixels.get("edge", {})
            checks = {
                "runtime_verification": not re.search(r"LIMEN_KK_[^\n]*(?:mismatch|VERIFY_FAIL)", stderr, re.I),
                "completed": returncode == 0 and not timed_out,
                "loaded_libraries": loaded["verified"],
                "compiler": paths == {"msc": 1} if mode == "msc" else
                            not paths and not loaded["loaded"]["converter"],
                "profile": pixels.get("profile") == profile and pixels.get("no_input") is False and
                           pixels.get("gpl") is False and pixels.get("signed16") is False,
                "features": pixels.get("enabled_features") == expected_features,
                "pixels": pixels.get("pixels_checked") == 1024 and pixels.get("channel_mismatches") == 0,
                "edge": edge.get("logical_tail_bits") == tail and edge.get("unaligned_bits") == unaligned and
                        edge.get("large_offset_gib") == gib and
                        edge.get("vertex_buffer_size") == size and edge.get("first_vertex") == large // 16 and
                        edge.get("padded_tail_poison") == (0xe7 if component_bytes else 0),
                "physical_backing": edge.get("vertex_backing_bytes") == 65536 if gib else
                                    edge.get("vertex_backing_bytes", 0) >= max(8, size)}
            draws = [tuple(map(int, values)) for values in re.findall(
                r"MSC_VERTEX_DRAW region=(\d+) null=(\d+) offset=(\d+) size=(\d+) first_vertex=(\d+) attribute_offset=(\d+)",
                stderr)]
            limits = [tuple(map(int, values)) for values in re.findall(
                r"MSC_VERTEX_LIMITS maxBufferSize=(\d+) sparseAddressSpaceSize=(\d+) residencyNonResidentStrict=(\d+)",
                stderr)]
            checks["advertised_limits"] = (len(limits) == 1 and limits[0][0] >= size and
                                            (not gib or limits[0][1] >= size)) if option else not limits
            expected_draws = []
            if option:
                for region in range(3):
                    is_null = int(region == 1 and null)
                    if component_bytes:
                        offset = component_bytes if region == 1 and robust else 0
                        bound = (1 << 64) - 1
                    else:
                        offset = 0 if is_null else 16
                        bound = large + 16 if region == 1 and robust else size - 16
                    expected_draws.append((region, is_null, offset, bound, large // 16, attribute_offset))
            checks["draw_parameters"] = draws == expected_draws
            row = {"tag": tag, "mode": mode, "case": name, "profile": profile, "exit": returncode,
                    "timeout": timed_out, "command": command, "pixels": pixels, "loader": loaded,
                    "compiler_paths": paths, "draw_parameters": draws, "checks": checks,
                    "advertised_limits": limits,
                    "success": all(checks.values())}
            rows.append(row)
            (output / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
            print(json.dumps({"tag": tag, "exit": returncode, "success": row["success"],
                              "failed_checks": [k for k, v in checks.items() if not v]}), flush=True)
    summary = {"processes": len(rows), "passed": sum(r["success"] for r in rows),
               "pixels_checked": sum(r["pixels"].get("pixels_checked", 0) for r in rows),
               "channel_mismatches": sum(r["pixels"].get("channel_mismatches", 0) for r in rows),
               "unsupported": sum(r["exit"] == 77 for r in rows),
               "failed": sum(not r["success"] for r in rows)}
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary), flush=True)
    return 0 if summary["failed"] == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
