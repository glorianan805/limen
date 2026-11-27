#!/usr/bin/env python3
"""Queued A4 descriptor-ABI qualification; one format, two descriptor classes.

The coordinator owns execution. Frozen driver inputs stay unchanged.
Null data/query zeros are normative; the null Boolean is Limen/MSL parity policy.
The v2 failed oracle and v3 failed count gate remain preserved in separate evidence.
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

FEATURE_LINE = ("LIMEN_SPARSE_STATUS_DESCRIPTOR_FEATURES sparseBinding=1 sparseResidencyBuffer=1 "
                "shaderResourceResidency=1 robustBufferAccess=1 texelBufferAlignment=1 "
                "nullDescriptor=1 push_descriptor_extension=1 all_other_features=0")
NAMES = ["copy-mapped-high-page", "copy-unmapped-high-page", "copy-sparse-to-dense",
         "copy-sparse-to-null", "push-mapped-high-page", "push-unmapped-high-page",
         "push-sparse-to-dense", "push-sparse-to-null"]
CONVERTER_SHA256 = "cc487a757f431c83483346c06a3ae8558910ecc510ce59b1e4f905d5d6d72bd4"


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def execute(command, env):
    proc = subprocess.Popen(command, env=env, text=True, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, start_new_session=True)
    timed_out = False
    signals = []
    try:
        stdout, stderr = proc.communicate(timeout=45)
    except subprocess.TimeoutExpired:
        timed_out = True
        for signum in (signal.SIGTERM, signal.SIGKILL):
            try:
                os.killpg(proc.pid, signum)
                signals.append(signum.name)
            except ProcessLookupError:
                pass
            try:
                stdout, stderr = proc.communicate(timeout=2)
                break
            except subprocess.TimeoutExpired:
                if signum == signal.SIGKILL:
                    raise
    return stdout, stderr, proc.returncode, timed_out, proc.pid, signals


def expected_cases(native_null_red=False):
    result = []
    for i, name in enumerate(NAMES):
        kind = i % 4
        result.append({"kind": "case", "name": name, "defined_words": 1 if kind == 1 else 9,
                       "guard_words": 245, "residency_checks": 2,
                       "undefined_texels": 2 if kind == 1 else 0,
                       "residency": [1, 1] if kind == 3 and native_null_red else
                           ([0, 0] if kind in (1, 3) else [1, 1]),
                       "size": 0 if kind == 3 else 2,
                       "mismatches": 2 if kind == 3 and native_null_red else 0,
                       "residency_semantics": "limen_msl_null_parity" if kind == 3 else
                           "vulkan_mapped_residency"})
    return result


def compiler_phases(stderr, mode):
    """Use emitted API-phase markers to distinguish fill, layouts and dispatches."""
    expected = ["fill", "ordinary_pipeline", "push_pipeline", "dispatches"]
    phases = {name: {"paths": [], "worker_requests": []} for name in expected}
    active, seen, errors, outside = None, [], [], []
    for line in stderr.splitlines():
        marker = re.fullmatch(r"LIMEN_SPARSE_STATUS_PHASE (begin|end)=(\w+)", line)
        if marker:
            action, name = marker.groups()
            if action == "begin":
                if active is not None or name not in phases or name in seen:
                    errors.append("invalid phase begin: " + line)
                active = name
                seen.append(name)
            else:
                if active != name:
                    errors.append("unmatched phase end: " + line)
                active = None
            continue
        event = re.search(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", line)
        request = re.search(r"LIMEN_KK_MSC worker_request pid=(\d+) bytes=(\d+)", line)
        if event or request:
            if active not in phases:
                outside.append(line)
            elif event:
                phases[active]["paths"].append(event.group(1))
            else:
                phases[active]["worker_requests"].append(
                    {"pid": int(request.group(1)), "bytes": int(request.group(2))})
    valid = not errors and not outside and active is None and seen == expected
    for name, data in phases.items():
        wanted = ["msc"] if mode == "msc" and name != "dispatches" else []
        valid = valid and data["paths"] == wanted
        if name == "dispatches" or mode == "msl":
            valid = valid and not data["worker_requests"]
    return {"verified": valid, "phases": phases, "order": seen,
            "errors": errors, "outside_events": outside, "unfinished": active}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "build", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--mode", choices=("msl", "msc"), required=True)
    parser.add_argument("--msl-output", type=Path)
    parser.add_argument("--descriptor-class", choices=("uniform", "storage"), required=True)
    parser.add_argument("--expect-null-parity-red", action="store_true")
    args = parser.parse_args()
    if args.expect_null_parity_red and args.mode != "msc":
        parser.error("only the unchanged native v1 candidate may be an expected null-parity red")
    if (args.mode == "msc") != (args.msl_output is not None):
        parser.error("native qualification requires exactly one successful MSL reference")
    driver, converter, build, output = [getattr(args, name).resolve()
                                       for name in ("driver", "converter", "build", "output")]
    build_inputs = json.loads((build / "build-inputs.json").read_text())
    assert build_inputs["complete"] and build_inputs["runtime_run"] is False
    assert digest(converter) == CONVERTER_SHA256
    executable = build / "msc-sparse-status-descriptors"
    assert digest(executable) == build_inputs["binary_sha256"]
    assert digest(Path(__file__)) == build_inputs["runner_sha256"]
    assert digest(Path(__file__).with_name("msc_sparse_status_descriptors.c")) == build_inputs["source_sha256"]
    selected_pins = build_inputs["drivers"][args.mode]
    assert str(driver) == selected_pins["path"]
    for relative, wanted in selected_pins["sha256"].items():
        assert digest(driver / relative) == wanted, relative
    for shader, wanted in build_inputs["spirv_sha256"].items():
        assert digest(build / shader) == wanted
    reference = None
    if args.msl_output:
        reference_root = args.msl_output.resolve()
        reference_summary = json.loads((reference_root / "summary.json").read_text())
        assert reference_summary["complete"] and reference_summary["passed"] == 1
        assert reference_summary["descriptor_class"] == args.descriptor_class
        reference_inputs = json.loads((reference_root / "inputs.json").read_text())
        assert reference_inputs["mode"] == "msl"
        assert reference_inputs["sha256"][str(executable)] == digest(executable)
        reference = json.loads((reference_root / "results.json").read_text())
        assert all(x["success"] for x in reference)
    output.mkdir(parents=True, exist_ok=False)
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "LIMEN_TEST_", "DXIL_"))}
    base.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib", DYLD_PRINT_LIBRARIES="1",
                VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1",
                LIMEN_KK_CACHE_LOG="1", MESA_SHADER_CACHE_DISABLE="false")
    if args.mode == "msc":
        base["DXIL_DEBUG"] = "dump_module"
    files = [driver / rel for rel in selected_pins["sha256"]]
    files += [converter, executable, build / "build-inputs.json", Path(__file__).resolve(),
              Path(__file__).with_name("msc_sparse_status_descriptors.c"),
              *sorted(build.glob("*-status.spv"))]
    inputs = {"scope": "MSC-A4 texel metadata copy/push/clear controls only",
              "diagnostic_label": build_inputs["diagnostic_label"],
              "mode": args.mode, "strict_msc": True, "format": "RGBA32_UINT",
              "descriptor_classes": [args.descriptor_class], "first_pages": [4095, 4096],
              "null_residency_policy": "limen_msl_false_not_vulkan_conformance",
              "expected_native_null_parity_red": args.expect_null_parity_red,
              "compiler_phase_markers": ["fill", "ordinary_pipeline", "push_pipeline", "dispatches"],
              "initial_resident_data": "zero", "physical_source_pages": 1,
              "nullDescriptor": True, "push_descriptor_extension": True,
              "timeout_seconds_per_process": 45, "timeout_cleanup_seconds": 4,
              "environment": {k: v for k, v in base.items()
                              if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_", "DXIL_"))},
              "sha256": {str(path.resolve()): digest(path) for path in files}}
    if reference is not None:
        inputs["msl_reference"] = {"path": str(reference_root),
                                  "results_sha256": digest(reference_root / "results.json")}
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    results = []
    wanted_summary = {"kind": "summary", "cases": 8, "defined_words": 56,
                      "guard_words": 1960, "residency_checks": 16,
                      "mismatches": 4 if args.expect_null_parity_red else 0,
                      "output_verified": not args.expect_null_parity_red,
                      "nonresident_zero_checked": False,
                      "descriptor_templates_executed": False,
                      "normative_residency_checks": 12, "null_parity_checks": 4,
                      "null_residency_policy": "limen_msl_false_not_vulkan_conformance"}
    for storage in (int(args.descriptor_class == "storage"),):
        tag = args.mode + "-rgba32-" + ("storage" if storage else "uniform")
        env = dict(base, LIMEN_KK_SHADER_COMPILER=args.mode,
                   MESA_SHADER_CACHE_DIR=str(output / tag / "mesa"),
                   LIMEN_KK_METAL_CACHE_DIR=str(output / tag / "metal"))
        shader = "rgba32-" + ("storage" if storage else "uniform") + "-status.spv"
        command = [str(executable), str(build / shader), str(storage)]
        stdout, stderr, code, timed_out, pid, signals = execute(command, env)
        (output / (tag + ".stdout")).write_text(stdout)
        (output / (tag + ".stderr")).write_text(stderr)
        parse_error = None
        try:
            records = [json.loads(line) for line in stdout.splitlines() if line.strip()]
        except (ValueError, TypeError) as error:
            records, parse_error = [], str(error)
        profile = [x for x in records if x.get("kind") == "profile"]
        cases = [x for x in records if x.get("kind") == "case"]
        summary = [x for x in records if x.get("kind") == "summary"]
        unsupported = [x for x in records if x.get("kind") == "unsupported"]
        loaded = verify_loaded_libraries(stderr, driver, converter, args.mode)
        paths = dict(Counter(re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", stderr)))
        phase_proof = compiler_phases(stderr, args.mode)
        checks = {
            "completed": code == (1 if args.expect_null_parity_red else 0) and not timed_out,
            "valid_json": parse_error is None,
            "loaded_libraries": loaded["verified"],
            "enabled_features": stderr.count(FEATURE_LINE) == 1,
            "profile": len(profile) == 1 and profile[0].get("format") == 107 and
                profile[0].get("storage") == bool(storage) and
                profile[0].get("first_pages") == [4095, 4096] and
                profile[0].get("resident_data_zero") is True and
                profile[0].get("null_descriptor") is True and
                profile[0].get("push_snapshots_in_one_command_buffer") == 4 and
                profile[0].get("copy_operations") == 5 and profile[0].get("push_operations") == 5 and
                isinstance(profile[0].get("nonresident_strict_advertised"), bool) and
                profile[0].get("driver_id") == 28,
            "no_feature_unsupported": not unsupported,
            "compiler_path_by_phase": phase_proof["verified"] and
                (args.mode == "msc" or not loaded["loaded"]["converter"]),
            "native_feedback_removed": args.mode != "msc" or
                ("dx.op.bufferLoad" in stderr and "dx.op.textureLoad" in stderr and
                 "dx.op.checkAccessFullyMapped" not in stderr),
            "exact_records": len(records) == 10,
            "expected_data_status_and_guards": cases == expected_cases(args.expect_null_parity_red),
            "summary": summary == [wanted_summary],
            "msl_control_valid": reference is None or reference[0]["cases"] == expected_cases(),
            "parity_or_precise_expected_red": reference is None or
                (cases == expected_cases(args.expect_null_parity_red) and
                 (args.expect_null_parity_red or reference[0]["summary"] == summary)),
        }
        row = {"tag": tag, "command": command, "exit": code, "pid": pid,
               "dyld_pids": sorted({int(p) for p in re.findall(r"dyld\[(\d+)\]", stderr)}),
               "signals_sent": signals, "timeout": timed_out, "parse_error": parse_error,
               "profile": profile, "cases": cases, "summary": summary, "unsupported": unsupported,
               "loader": loaded, "compiler_paths": paths, "compiler_phases": phase_proof, "checks": checks,
               "success": all(checks.values()),
               "output_qualified": all(checks.values()) and not args.expect_null_parity_red,
               "expected_red_detected": all(checks.values()) and args.expect_null_parity_red}
        results.append(row)
        (output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
        print(json.dumps({"tag": tag, "exit": code, "success": row["success"],
                          "failed_checks": [k for k, v in checks.items() if not v]}), flush=True)
        if not row["success"]:
            break
    result = {"processes": len(results), "passed": sum(x["success"] for x in results),
              "failed": sum(not x["success"] for x in results),
              "complete": len(results) == 1 and all(x["success"] for x in results),
              "descriptor_class": args.descriptor_class,
              "null_residency_policy": "limen_msl_false_not_vulkan_conformance",
              "output_qualified": len(results) == 1 and all(x["output_qualified"] for x in results),
              "expected_red_detected": len(results) == 1 and all(x["expected_red_detected"] for x in results),
              "nonresident_zero_checked": False, "descriptor_templates_executed": False,
              "game_execution": False}
    (output / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result), flush=True)
    return 0 if result["complete"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
