#!/usr/bin/env python3
"""Render native/MSL minLOD controls with live descriptors and a CPU oracle."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries, verify_compiler_selection

PHASES = ["zero", "fractional", "floor-boundary", "base-mip", "live-update",
          "descriptor-copy", "update-back", "null", "restore"]
FEATURES = ("MSC_MIN_LOD_FEATURES minLod={minlod} robustImageAccess2=1 nullDescriptor=1 "
            "samplerAnisotropy={aniso} shaderSampledImageArrayNonUniformIndexing={nonuniform} all_other_features=0")

def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--baseline", action="store_true",
                        help="Require the old native path to fail while MSL passes; preserve actual results.")
    parser.add_argument("--disable-minlod", action="store_true",
                        help="Disable the device feature and set every view clamp to zero.")
    parser.add_argument("--push", action="store_true", help="Exercise minLOD push descriptor snapshots.")
    parser.add_argument("--sampler-clamp", action="store_true", help="Test image clamps above and below sampler LOD 0.25.")
    parser.add_argument("--separate", action="store_true", help="Use independently bound image and sampler arrays.")
    parser.add_argument("--filter-pattern", action="store_true", help="Use nonuniform mip texels and distinct min/mag filters.")
    parser.add_argument("--swap-filter", action="store_true", help="Reverse min/mag filters in the patterned arm.")
    parser.add_argument("--anisotropy", action="store_true", help="Exercise four anisotropic taps with a 4:0.5 footprint.")
    parser.add_argument("--nonuniform", action="store_true", help="Select descriptors independently in adjacent fragment lanes.")
    parser.add_argument("--sampler-churn", action="store_true", help="Cycle 8192 sampler allocations and preserve two deduplicated live samplers for readback.")
    parser.add_argument("--varying-footprint", action="store_true", help="Keep descriptors quad-uniform while implicit footprints cross the view clamp in adjacent lanes.")
    parser.add_argument("--bias-boundary", action="store_true", help="Check aggregate sampler plus shader bias clamping with lambda_base=-15.")
    parser.add_argument("--nonuniform-queries", action="store_true", help="Include the separately tracked nonuniform query control.")
    parser.add_argument("--expect-shared-failure", action="store_true", help="Require both compilers to fail the oracle equally.")
    args = parser.parse_args()
    if args.baseline and args.expect_shared_failure:
        parser.error("baseline modes are mutually exclusive")
    if args.anisotropy and (not args.filter_pattern or args.sampler_clamp):
        parser.error("anisotropy requires filter-pattern without sampler-clamp")
    if args.varying_footprint and (not args.filter_pattern or args.anisotropy or args.nonuniform or args.bias_boundary or args.sampler_clamp):
        parser.error("varying-footprint requires filter-pattern without anisotropy, nonuniform, bias-boundary or sampler-clamp")
    if args.bias_boundary and (not args.filter_pattern or args.anisotropy or args.nonuniform):
        parser.error("bias-boundary requires filter-pattern without anisotropy or nonuniform")
    if args.nonuniform_queries and not args.nonuniform:
        parser.error("nonuniform-queries requires nonuniform")
    if args.swap_filter and not args.filter_pattern:
        parser.error("swap-filter requires filter-pattern")
    flags = ("disable_minlod", "push", "sampler_clamp", "separate", "filter_pattern",
             "swap_filter", "anisotropy", "nonuniform", "nonuniform_queries", "bias_boundary", "varying_footprint", "sampler_churn")
    phases_expected = PHASES.copy()
    if args.push:
        phases_expected[5] = "push-copy-value"
    driver, converter, output = [getattr(args, n).resolve() for n in ("driver", "converter", "output")]
    output.mkdir(parents=True, exist_ok=False)
    build = output / "fixture"
    build.mkdir()
    root = Path(__file__).resolve().parents[2]
    sources = [root / "tools/tests" / name for name in
               ("msc_min_lod.c", "msc_min_lod.frag", "msc_sample_output.vert", "kosmickrisp_geometry_shader.c")]
    compiler = Path("/usr/bin/clang")
    glslang = Path("/opt/homebrew/bin/glslangValidator")
    validator = Path("/opt/homebrew/bin/spirv-val")
    executable = build / "msc-min-lod"
    source_copy=output / "sources"
    source_copy.mkdir()
    for source in [*sources, Path(__file__).resolve()]:
        shutil.copy2(source, source_copy / source.name)
    commands = []
    def build_run(command):
        p = subprocess.run([str(x) for x in command], text=True, capture_output=True)
        commands.append({"command": [str(x) for x in command], "exit": p.returncode,
                         "stdout": p.stdout, "stderr": p.stderr})
        (output / "build.json").write_text(json.dumps(commands, indent=2) + "\n")
        if p.returncode:
            raise RuntimeError(p.stdout + p.stderr)
    build_run([compiler, "-arch", "arm64", "-O2", "-Wall", "-Wextra",
               "-I" + str(root / "build/upstream/vulkan-headers/include"), sources[0],
               "-L" + str(driver / "loader/lib"), "-lvulkan.1",
               "-Wl,-rpath," + str(driver / "loader/lib"), "-o", executable])
    spirv = []
    for source in (sources[2], sources[1]):
        target = build / (source.name + ".spv")
        defines = [name for name, enabled in (("SEPARATE", args.separate), ("FILTER_PATTERN", args.filter_pattern),
                                              ("NONUNIFORM", args.nonuniform), ("NONUNIFORM_QUERIES", args.nonuniform_queries), ("BIAS_BOUNDARY", args.bias_boundary), ("VARYING_FOOTPRINT", args.varying_footprint)) if enabled] if source == sources[1] else []
        build_run([glslang, "-V", "--target-env", "vulkan1.2",
                   *["-D" + name + "=1" for name in defines], source, "-o", target])
        build_run([validator, "--target-env", "vulkan1.2", target])
        spirv.append(target)
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "DXIL_"))}
    base.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib", DYLD_PRINT_LIBRARIES="1",
                VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1",
                LIMEN_KK_CACHE_LOG="1", LIMEN_KK_METAL_CACHE_DIR="0", MESA_SHADER_CACHE_DISABLE="true")
    files = [*sources, Path(__file__).resolve(), executable, *spirv, converter,
             driver / "build.lock", driver / "lib/libvulkan_kosmickrisp.dylib",
             driver / "lib/libSPIRV-Tools.dylib", driver / "loader/lib/libvulkan.1.dylib"]
    sampler_lods = ([.25, .75 if args.separate else .25] if args.sampler_clamp else
                    [0, 0] if args.filter_pattern else [0, 3])
    inputs = {"baseline": args.baseline, "expect_shared_failure": args.expect_shared_failure,
              "feature_minlod_enabled": not args.disable_minlod,
              "strict_msc": True, "single_pipeline_reused": True, "push_descriptors": args.push,
              "fixture_flags": {name: getattr(args, name) for name in flags},
              "sampler_lod_intervals": ([[0, .25], [0, .25]] if args.bias_boundary else
                                        [[0, 3], [0, 3]] if args.varying_footprint else
                                        [[value, value] for value in sampler_lods]
                                        if args.sampler_clamp or args.filter_pattern else [[0, 3], [0, 3]]),
              "varying_footprint_oracle": "view minimum raised to base+1.5; intervals 0..3; x2/x3 lanes straddle clamp" if args.varying_footprint else None,
              "sampler_bias": 15 if args.bias_boundary else 0,
              "bias_query_control": "constant output; ordinary arms retain query checks" if args.bias_boundary else None,
              "nonuniform_implicit_lod_defined": False if args.nonuniform_queries else None,
              "nonuniform_sample_operation": "explicit Grad (quadDivergentImplicitLod=false)" if args.nonuniform else None,
              "sampling_oracle": "Vulkan sampler clamp then image view clamp; min/mag uses pre-view lambda",
              "pattern_mip_weights": "exact eighths (0.1/1.1 view minima replaced only in pattern arms by 0.125/1.125)",
              "anisotropy_oracle": "four equal taps at original major-axis offsets -.3, -.1, .1, .3" if args.anisotropy else None,
              "sha256": {str(f): digest(f) for f in files},
              "environment": {k: v for k, v in base.items()
                              if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))}}
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    results = []
    for mode in ("msl", "msc"):
        env = dict(base, LIMEN_KK_SHADER_COMPILER=mode)
        command = [str(executable), *map(str, spirv)]
        command.extend("--" + name.replace("_", "-") for name in flags if getattr(args, name))
        try:
            p = subprocess.run(command, env=env, text=True, capture_output=True, timeout=90)
            stdout, stderr, code = p.stdout, p.stderr, p.returncode
        except subprocess.TimeoutExpired as error:
            def text(value):
                return value.decode(errors="replace") if isinstance(value, bytes) else value or ""
            stdout, stderr, code = text(error.stdout), text(error.stderr), "timeout"
        (output / (mode + ".stdout")).write_text(stdout)
        (output / (mode + ".stderr")).write_text(stderr)
        try:
            records = [json.loads(line) for line in stdout.splitlines() if line.strip()]
        except ValueError:
            records = []
        phases = [r for r in records if "phase" in r]
        summary = [r for r in records if r.get("summary")]
        loaded = verify_loaded_libraries(stderr, driver, converter, mode)
        selection = verify_compiler_selection(stderr)
        checks = {"complete": code in (0, 1) and len(records) == 10 and len(summary) == 1,
                  "exact_phases": [r["phase"] for r in phases] == phases_expected,
                  "exact_values": len(phases) == 9 and all(len(r.get("values", [])) == 96 for r in phases),
                  "loaded_libraries": loaded["verified"],
                  "compiler": selection["verified"] if mode == "msc" else not loaded["loaded"]["converter"],
                  "features": stderr.count(FEATURES.format(minlod=int(not args.disable_minlod),
                                                           aniso=int(args.anisotropy), nonuniform=int(args.nonuniform))) == 1,
                  "sampler_churn": ("MSC_MIN_LOD_SAMPLER_CHURN transient_allocations=8192 duplicate_acquires=4098 final_live_duplicates=2" in stderr) if args.sampler_churn else True,
                  "derivative_contract": not args.nonuniform_queries,
                  "reported_properties": stderr.count("MSC_MIN_LOD_PROPERTIES quadDivergentImplicitLod=0 maxSamplerLodBias=15") == 1,
                  "anisotropy_sensitivity": ("MSC_MIN_LOD_ORACLE anisotropic_vs_single_tap=" in stderr) if args.anisotropy else True,
                  "binding": stderr.count("MSC_MIN_LOD_BINDING mode=" + ("push" if args.push else "set")) == 1,
                  "guards": len(phases) == 9 and all(r["guard_mismatches"] == 0 for r in phases),
                  "totals": len(summary) == 1 and summary[0]["checked_components"] == 864
                            and summary[0]["guard_words"] == 144 and summary[0]["pipelines"] == 1,
                  "output": code == 0 and len(summary) == 1 and summary[0]["mismatches"] == 0}
        row = {"mode": mode, "exit": code, "command": command, "checks": checks,
               "phases": phases, "summary": summary, "loader": loaded, "compiler_selection": selection,
               "success": all(checks.values())}
        results.append(row)
        (output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
        print(json.dumps({"mode": mode, "exit": code, "success": row["success"],
                          "failed_checks": [k for k, v in checks.items() if not v],
                          "summary": summary}), flush=True)
    comparable = all(len(r["phases"]) == 9 for r in results)
    difference = max((abs(a-b) for x, y in zip(results[0]["phases"], results[1]["phases"])
                      for a, b in zip(x["values"], y["values"])), default=0) if comparable else None
    success = all(r["success"] for r in results) and difference is not None and difference <= .001
    baseline_sensitive = args.baseline and results[0]["success"] and not results[1]["success"] and all(
        value for key, value in results[1]["checks"].items() if key != "output") and results[1]["exit"] == 1
    shared_sensitive = args.expect_shared_failure and difference == 0 and all(
        r["exit"] == 1 and not r["checks"]["output"] and
        all(value for key, value in r["checks"].items() if key != "output") for r in results)
    report = {"native_output_passed": results[1]["success"], "msl_output_passed": results[0]["success"],
              "msl_native_max_difference": difference, "comparison_passed": success,
              "baseline_sensitivity_passed": baseline_sensitive, "shared_failure_sensitivity_passed": shared_sensitive,
              "gpu_output_checked": comparable,
              "success": baseline_sensitive if args.baseline else shared_sensitive if args.expect_shared_failure else success}
    (output / "summary.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report), flush=True)
    return 0 if report["success"] else 1

if __name__ == "__main__":
    raise SystemExit(main())
