#!/usr/bin/env python3
"""Compare sparse texel offset/update/remap/alias output on the pinned compilers."""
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

PHASES = ["mapped-offset", "descriptor-update", "unmapped-same-view",
          "remapped-same-view", "alias-write-visible"]
FEATURE_LINE = ("LIMEN_SPARSE_TEXEL_FEATURES sparseBinding=1 sparseResidencyBuffer=1 "
                "sparseResidencyAliased=1 shaderResourceResidency=1 robustBufferAccess=1 "
                "texelBufferAlignment=1 all_other_features=0")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "build", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--status", choices=("ordinary", "status", "all", "capability-only", "colour-only"), default="all")
    parser.add_argument("--mode", choices=("msl", "msc", "both"), default="both")
    parser.add_argument("--allow-fallback", action="store_true",
                        help="Require explicit normal-request MSL fallback for live sparse status")
    parser.add_argument("--observed-emulation", action="store_true")
    args = parser.parse_args()
    driver, converter, build, output = [getattr(args, name).resolve()
                                       for name in ("driver", "converter", "build", "output")]
    output.mkdir(parents=True, exist_ok=False)
    executable = build / "msc-sparse-texel-rebind"
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "LIMEN_TEST_", "DXIL_"))}
    base.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib", DYLD_PRINT_LIBRARIES="1",
                VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="0" if args.allow_fallback else "1",
                LIMEN_KK_CACHE_LOG="1", MESA_SHADER_CACHE_DISABLE="false")
    if args.observed_emulation:
        base.update(LIMEN_KK_MSC_OBSERVED='1', LIMEN_KK_MSC_LEAN='1',
                    LIMEN_KK_MSC_PRUNE='1', LIMEN_KK_COMPILE_QOS='1')
    unused_status = args.status in ("capability-only", "colour-only")
    if unused_status:
        base["DXIL_DEBUG"] = "dump_module"
    files = [driver / "lib/libvulkan_kosmickrisp.dylib", driver / "build.lock",
             driver / "lib/libSPIRV-Tools.dylib", driver / "loader/lib/libvulkan.1.dylib",
             converter, executable, build / "build-inputs.json", Path(__file__).resolve(),
             *sorted(build.glob("*.spv"))]
    inputs = {
        "measurement": "defined texel data, explicit residency status, descriptor lifetime and sparse alias visibility",
        "status_selection": args.status, "compiler_selection": args.mode,
        "strict_msc": not args.allow_fallback,
        "default_feature_profile": True, "nonresident_zero_guarantee_required": False,
        "environment": {k: v for k, v in base.items()
                        if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_", "DXIL_"))},
        "sha256": {str(path): digest(path) for path in files}}
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    variants = ("ordinary", "status") if args.status == "all" else (args.status,)
    modes = ("msl", "msc") if args.mode == "both" else (args.mode,)
    results = []
    for variant in variants:
        status = int(variant == "status")
        for rgba in (0, 1):
            for storage in (0, 1):
                shader_tag = ("rgba32" if rgba else "r32") + ("-storage" if storage else "-uniform")
                shader_tag += "-" + variant
                for mode in modes:
                    tag = mode + "-" + shader_tag
                    env = dict(base, LIMEN_KK_SHADER_COMPILER=mode,
                               MESA_SHADER_CACHE_DIR=str(output / tag / "mesa"),
                               LIMEN_KK_METAL_CACHE_DIR=str(output / tag / "metal"))
                    command = [str(executable), str(build / (shader_tag + ".spv")),
                               str(rgba), str(storage), str(status)]
                    timed_out = False
                    try:
                        proc = subprocess.run(command, env=env, text=True,
                                              capture_output=True, timeout=45)
                        stdout, stderr, returncode = proc.stdout, proc.stderr, proc.returncode
                    except subprocess.TimeoutExpired as error:
                        def text(value):
                            return value.decode(errors="replace") if isinstance(value, bytes) else value or ""
                        stdout, stderr, returncode = text(error.stdout), text(error.stderr), None
                        timed_out = True
                    (output / (tag + ".stdout")).write_text(stdout)
                    (output / (tag + ".stderr")).write_text(stderr)
                    parse_error = None
                    try:
                        records = [json.loads(line) for line in stdout.splitlines() if line.strip()]
                    except (ValueError, TypeError) as error:
                        records, parse_error = [], str(error)
                    profile = [row for row in records if row.get("kind") == "profile"]
                    phases = [row for row in records if row.get("kind") == "phase"]
                    summary = [row for row in records if row.get("kind") == "summary"]
                    unsupported = [row for row in records if row.get("kind") == "unsupported"]
                    loaded = verify_loaded_libraries(stderr, driver, converter, mode)
                    paths = dict(Counter(re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", stderr)))
                    expected_msc = {"msl": 1} if args.allow_fallback and status else {"msc": 1}
                    checks = {
                        "completed": returncode == 0 and not timed_out,
                        "valid_json": parse_error is None,
                        "loaded_libraries": loaded["verified"],
                        "compiler_path": (paths == expected_msc if mode == "msc" else
                                          not paths and not loaded["loaded"]["converter"]),
                        "fallback_reason": mode != "msc" or expected_msc != {"msl": 1} or
                            "reason=native sparse residency status unsupported by converter" in stderr,
                        "unused_sparse_status_removed": not unused_status or mode == "msl" or
                            ("dx.op.bufferLoad" in stderr and "dx.op.checkAccessFullyMapped" not in stderr),
                        "enabled_features": stderr.count(FEATURE_LINE) == 1,
                        "exact_records": len(records) == 7 and len(profile) == 1 and len(summary) == 1,
                        "exact_phases": [row.get("name") for row in phases] == PHASES,
                        "profile": len(profile) == 1 and
                            profile[0].get("storage") == bool(storage) and
                            profile[0].get("residency_instructions") == bool(status) and
                            profile[0].get("texel_bytes") == (16 if rgba else 4) and
                            isinstance(profile[0].get("nonresident_strict_advertised"), bool),
                        "summary": len(summary) == 1 and summary[0] == {
                            "kind": "summary", "phases": 5, "checked_words": 97,
                            "guard_words": 1135, "residency_checks": 28 if status else 0,
                            "mismatches": 0, "output_verified": True, "nonresident_zero_checked": False}}
                    texel_bytes = 16 if rgba else 4
                    checks["phase_details"] = len(phases) == 5 and all(
                        row == {"kind": "phase", "name": PHASES[i],
                                "view_offset": 65536 - (texel_bytes if i else 2 * texel_bytes),
                                "texel_count": 6 if i else 4,
                                "checked_words": [17, 25, 5, 25, 25][i],
                                "guard_words": 225 if i else 235,
                                "residency_checks": (6 if i else 4) if status else 0,
                                "undefined_hole_texels": 5 if i == 2 else 0,
                                "descriptor_generation": 2 if i else 1, "mismatches": 0}
                        for i, row in enumerate(phases))
                    row = {"tag": tag, "mode": mode, "variant": variant, "status": bool(status), "rgba": bool(rgba),
                           "storage": bool(storage), "command": command, "exit": returncode,
                           "compiler_environment": {"LIMEN_KK_SHADER_COMPILER": mode,
                                                    "LIMEN_KK_MSC_COMPARE": base["LIMEN_KK_MSC_COMPARE"]},
                           "timeout": timed_out, "parse_error": parse_error, "profile": profile,
                           "phases": phases, "summary": summary, "unsupported": unsupported,
                           "loader": loaded, "compiler_paths": paths, "checks": checks,
                           "success": all(checks.values())}
                    results.append(row)
                    (output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
                    print(json.dumps({"tag": tag, "exit": returncode, "success": row["success"],
                                      "failed_checks": [key for key, value in checks.items() if not value]}),
                          flush=True)
    report = {"processes": len(results), "passed": sum(row["success"] for row in results),
              "unsupported": sum(row["exit"] == 77 for row in results),
              "failed": sum(not row["success"] for row in results),
              "ordinary": {"total": sum(row["variant"] == "ordinary" for row in results),
                           "passed": sum(row["success"] and row["variant"] == "ordinary" for row in results)},
              "explicit_status": {"total": sum(row["status"] for row in results),
                                  "passed": sum(row["success"] and row["status"] for row in results)},
              "unused_status": {"total": sum(row["variant"] in ("capability-only", "colour-only") for row in results),
                                "passed": sum(row["success"] and row["variant"] in ("capability-only", "colour-only") for row in results)},
              "nonresident_zero_checked": False}
    (output / "summary.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report), flush=True)
    return 0 if report["failed"] == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
