#!/usr/bin/env python3
"""Run one queued sparse-texel status profile, derived from the retained rebind runner.

The coordinator owns execution. This script never boots a VM or sends input.
"""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries

PHASES = ["mapped-offset", "descriptor-update", "unmapped-same-view",
          "remapped-same-view", "alias-write-visible"]
FEATURE_LINE = ("LIMEN_SPARSE_STATUS_TEXEL_FEATURES sparseBinding=1 sparseResidencyBuffer=1 "
                "sparseResidencyAliased=1 shaderResourceResidency=1 robustBufferAccess=1 "
                "texelBufferAlignment=1 all_other_features=0")
REJECTION = "native sparse residency status unsupported by converter"
BASE_PAGE = 4095
CONVERTER_SHA256 = "cc487a757f431c83483346c06a3ae8558910ecc510ce59b1e4f905d5d6d72bd4"


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def execute(command, env):
    # Only this process group is ours. The old helper has no bounded protocol.
    proc = subprocess.Popen(command, env=env, text=True, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, start_new_session=True)
    timed_out = False
    try:
        stdout, stderr = proc.communicate(timeout=45)
    except subprocess.TimeoutExpired:
        timed_out = True
        os.killpg(proc.pid, signal.SIGTERM)
        try:
            stdout, stderr = proc.communicate(timeout=2)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            stdout, stderr = proc.communicate(timeout=2)
    return stdout, stderr, proc.returncode, timed_out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "build", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--mode", choices=("msl", "msc"), required=True)
    parser.add_argument("--expect", choices=("pass", "reject"), default="pass")
    parser.add_argument("--diagnostic-label",
                        default="A1c baseline/0104 private candidate with old helper; not integrated build19",
                        help="Provenance label only; does not alter compiler or output requirements")
    args = parser.parse_args()
    if args.expect == "reject" and args.mode != "msc":
        parser.error("the precise rejection control requires strict MSC")
    driver, converter, build, output = [getattr(args, name).resolve()
                                       for name in ("driver", "converter", "build", "output")]
    assert digest(converter) == CONVERTER_SHA256, "converter pin changed"
    output.mkdir(parents=True, exist_ok=False)
    executable = build / "msc-sparse-status-texel"
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "LIMEN_TEST_", "DXIL_"))}
    base.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib", DYLD_PRINT_LIBRARIES="1",
                VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1",
                LIMEN_KK_CACHE_LOG="1", MESA_SHADER_CACHE_DISABLE="false")
    if args.mode == "msc":
        base["DXIL_DEBUG"] = "dump_module"
    files = [driver / "lib/libvulkan_kosmickrisp.dylib", driver / "build.lock",
             driver / "lib/libSPIRV-Tools.dylib", driver / "loader/lib/libvulkan.1.dylib",
             driver / "bin/limen-msc-compile-worker", converter, executable,
             build / "build-inputs.json", Path(__file__).resolve(),
             Path(__file__).with_name("msc_sparse_status_texel.c"),
             *sorted(build.glob("*-status.spv"))]
    inputs = {
        "scope": "MSC-A4 texel-buffer consumed residency; generic image status remains open",
        "diagnostic_label": args.diagnostic_label,
        "mode": args.mode, "expected": args.expect, "strict_msc": True,
        "initial_resident_data": "zero", "virtual_page_boundary": [4095, 4096],
        "physical_source_pages": 3, "default_feature_profile": True,
        "nonresident_zero_guarantee_required": False,
        "timeout_seconds_per_process": 45, "timeout_cleanup_seconds": 4,
        "environment": {k: v for k, v in base.items()
                        if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_", "DXIL_"))},
        "sha256": {str(path): digest(path) for path in files}}
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    results = []
    for rgba in (0, 1):
        for storage in (0, 1):
            tag = args.mode + "-" + ("rgba32" if rgba else "r32") + ("-storage" if storage else "-uniform")
            env = dict(base, LIMEN_KK_SHADER_COMPILER=args.mode,
                       MESA_SHADER_CACHE_DIR=str(output / tag / "mesa"),
                       LIMEN_KK_METAL_CACHE_DIR=str(output / tag / "metal"))
            shader = ("rgba32" if rgba else "r32") + ("-storage" if storage else "-uniform") + "-status.spv"
            command = [str(executable), str(build / shader), str(rgba), str(storage), "1"]
            stdout, stderr, returncode, timed_out = execute(command, env)
            (output / (tag + ".stdout")).write_text(stdout)
            (output / (tag + ".stderr")).write_text(stderr)
            parse_error = None
            try:
                records = [json.loads(line) for line in stdout.splitlines() if line.strip()]
            except (ValueError, TypeError) as error:
                records, parse_error = [], str(error)
            profile = [x for x in records if x.get("kind") == "profile"]
            phases = [x for x in records if x.get("kind") == "phase"]
            summary = [x for x in records if x.get("kind") == "summary"]
            unsupported = [x for x in records if x.get("kind") == "unsupported"]
            loaded = verify_loaded_libraries(stderr, driver, converter, args.mode)
            paths = dict(Counter(re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", stderr)))
            checks = {
                "not_timed_out": not timed_out,
                "valid_json": parse_error is None,
                "loaded_libraries": loaded["verified"],
                "enabled_features": stderr.count(FEATURE_LINE) == 1,
                "profile": len(profile) == 1 and profile[0].get("resident_data_zero") is True and
                    profile[0].get("base_page") == BASE_PAGE and
                    profile[0].get("storage") == bool(storage) and
                    profile[0].get("residency_instructions") is True and
                    profile[0].get("texel_bytes") == (16 if rgba else 4) and
                    isinstance(profile[0].get("nonresident_strict_advertised"), bool),
                "no_feature_unsupported": not unsupported,
            }
            if args.expect == "reject":
                checks.update(
                    expected_creation_failure=returncode == 2 and "vkCreateComputePipelines" in stderr,
                    precise_rejection=REJECTION in stderr and paths == {"failed": 1},
                    no_dispatch_output=len(records) == 1 and not phases and not summary)
            else:
                checks.update(
                    completed=returncode == 0,
                    compiler_path=(paths == {"msc": 1} if args.mode == "msc" else
                                   not paths and not loaded["loaded"]["converter"]),
                    native_feedback_removed=args.mode != "msc" or
                        ("dx.op.bufferLoad" in stderr and "dx.op.textureLoad" in stderr and
                         "dx.op.checkAccessFullyMapped" not in stderr),
                    exact_records=len(records) == 7 and len(summary) == 1,
                    exact_phases=[x.get("name") for x in phases] == PHASES,
                    summary=len(summary) == 1 and summary[0] == {
                        "kind": "summary", "phases": 5, "checked_words": 97,
                        "guard_words": 1135, "residency_checks": 28,
                        "mismatches": 0, "output_verified": True, "nonresident_zero_checked": False})
                texel_bytes = 16 if rgba else 4
                checks["phase_details"] = len(phases) == 5 and all(
                    row == {"kind": "phase", "name": PHASES[i],
                            "view_offset": (BASE_PAGE + 1) * 65536 -
                                (texel_bytes if i else 2 * texel_bytes),
                            "texel_count": 6 if i else 4,
                            "checked_words": [17, 25, 5, 25, 25][i],
                            "guard_words": 225 if i else 235,
                            "residency_checks": 6 if i else 4,
                            "undefined_hole_texels": 5 if i == 2 else 0,
                            "descriptor_generation": 2 if i else 1, "mismatches": 0}
                    for i, row in enumerate(phases))
            row = {"tag": tag, "command": command, "exit": returncode,
                   "expected": args.expect, "timeout": timed_out, "parse_error": parse_error,
                   "profile": profile, "phases": phases, "summary": summary,
                   "unsupported": unsupported, "loader": loaded, "compiler_paths": paths,
                   "checks": checks, "success": all(checks.values())}
            results.append(row)
            (output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
            print(json.dumps({"tag": tag, "exit": returncode, "expected": args.expect,
                              "success": row["success"],
                              "failed_checks": [k for k, v in checks.items() if not v]}), flush=True)
            # A first unexpected result is diagnostic evidence; don't fan out.
            if not row["success"]:
                break
        if results and not results[-1]["success"]:
            break
    report = {"processes": len(results), "passed": sum(x["success"] for x in results),
              "expected": args.expect, "failed": sum(not x["success"] for x in results),
              "complete": len(results) == 4 and all(x["success"] for x in results),
              "nonresident_zero_checked": False, "game_execution": False}
    (output / "summary.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report), flush=True)
    return 0 if report["complete"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
