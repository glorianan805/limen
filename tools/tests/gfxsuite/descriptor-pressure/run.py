#!/usr/bin/env python3
"""Bounded OFF/ON/MoltenVK descriptor-pressure diagnostic; run only in a quiet slot.
Generated-by: LLM
Assisted-by: LLM
"""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import statistics
import sys
import time
sys.dont_write_bytecode = True
canonical = Path(__file__).resolve().parents[1] / "run.py"
spec = importlib.util.spec_from_file_location("gfxsuite_canonical_runner", canonical)
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)

p = argparse.ArgumentParser(description=__doc__)
for name in ("binary", "spv", "kk", "mvk", "out"):
    p.add_argument("--" + name, type=Path, required=True)
p.add_argument("--descriptors", default="1,16")
p.add_argument("--draws", type=int, default=128)
p.add_argument("--frames", type=int, default=300)
p.add_argument("--rounds", type=int, default=3)
p.add_argument("--warmup-ms", type=int, default=750)
p.add_argument("--budget-seconds", type=float, default=55)
p.add_argument("--save-readbacks", action="store_true")
a = p.parse_args()
counts = [int(x) for x in a.descriptors.split(",")]
if not counts or any(not 1 <= x <= 64 for x in counts) or len(set(counts)) != len(counts):
    p.error("descriptor counts must be distinct values in [1,64]")
if not 1 <= a.draws <= 128 or not 8 <= a.frames <= 300 or not 1 <= a.rounds <= 3 or not 0 <= a.warmup_ms <= 750 or not 1 <= a.budget_seconds <= 60:
    p.error("draws1..128, frames8..300, rounds1..3, warmup0..750, and budget1..60 are required")
binary, spv, kk, mvk, out = (getattr(a, n).resolve() for n in ("binary", "spv", "kk", "mvk", "out"))
if (out / "manifest.json").exists():
    p.error("choose an unused output directory")
out.mkdir(parents=True, exist_ok=True)
generated_source = binary.parent / "gfxsuite-descriptor-pressure.c"
source_receipt = binary.parent / "source-receipt.json"
build_receipt = binary.parent / "build-receipt.json"
generator = Path(__file__).with_name("generate.py")
for path in (binary, generated_source, source_receipt, build_receipt):
    if not path.is_file():
        p.error(f"missing source/build provenance: {path}")
sr, br = json.loads(source_receipt.read_text()), json.loads(build_receipt.read_text())
if (sr.get("output_sha256") != runner.sha(generated_source) or
        sr.get("generator_sha256") != runner.sha(generator) or
        br.get("compiler_exit") != 0 or not br.get("inputs_stable") or br.get("gpu_execution") is not False or
        br.get("source_sha256") != runner.sha(generated_source) or
        br.get("source_receipt_sha256") != runner.sha(source_receipt) or
        br.get("generator_sha256") != runner.sha(generator) or
        br.get("binary_sha256") != runner.sha(binary) or
        br.get("loader_sha256") != runner.sha(kk / "loader/lib/libvulkan.1.dylib")):
    p.error("source, generator, build receipt, binary, or loader provenance changed; regenerate/rebuild")
manifests = list((kk / "icd.d").glob("*.json"))
if len(manifests) != 1:
    p.error("expected exactly one pinned KK ICD")
icd = out / "mvk_icd.json"
icd.write_text(json.dumps({"file_format_version": "1.0.0", "ICD": {
    "library_path": str(mvk), "api_version": "1.2.0", "is_portability_driver": True}}, indent=2) + "\n")
base = {k: v for k, v in os.environ.items() if not k.startswith(runner.PREFIXES)}
loader = str(kk / "loader/lib")
a_flags = {"LIMEN_KK_" + key: "1" for key in ("ARG_SHADOW", "MSC_BIND_SKIP", "MSC_FIRST_USE_CLOCK",
          "MSC_PARTIAL_BIND", "MSC_VERTEX_LAYOUT_REUSE", "MSC_BIND_INPUTS_ONLY")}
kk_env = dict(base, DYLD_LIBRARY_PATH=f"{kk}/lib:{loader}", DYLD_PRINT_LIBRARIES="1",
              VK_DRIVER_FILES=str(manifests[0]), LIMEN_KK_MSC_DYLIB=str(kk / "lib/libmetalirconverter.dylib"),
              LIMEN_KK_SHADER_COMPILER="msc", MESA_SHADER_CACHE_DIR=str(out / "cache/mesa"),
              LIMEN_KK_METAL_CACHE_DIR=str(out / "cache/metal"), **a_flags)
mvk_env = dict(base, DYLD_LIBRARY_PATH=loader, DYLD_PRINT_LIBRARIES="1", VK_DRIVER_FILES=str(icd))
paths = [binary, generated_source, source_receipt, build_receipt,
         *sorted(spv.glob("*.spv")), mvk, canonical, Path(__file__).resolve(),
         generator, Path(__file__).with_name("build.py"), kk / "lib/libvulkan_kosmickrisp.dylib",
         kk / "lib/libmetalirconverter.dylib", kk / "lib/libSPIRV-Tools.dylib",
         kk / "loader/lib/libvulkan.1.dylib"]
manifest = {"diagnostic": "descriptor_pressure", "counts": counts, "draws": a.draws,
            "frames": a.frames, "rounds": a.rounds, "warmup_ms": a.warmup_ms, "budget_seconds": a.budget_seconds,
            "a_flags": a_flags, "timestamps": False,
            "measurement": "bounded diagnostic rounds with rotated mode/count order; not the canonical50 acceptance run",
            "sha256": {str(path): runner.sha(path) for path in paths}}
(out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
start = time.monotonic()
rows, error = [], None
orders = (("kk_off", "kk_on", "mvk"), ("kk_on", "mvk", "kk_off"), ("mvk", "kk_off", "kk_on"))
schedule = [(count, False, round_index, orders[(round_index - 1) % len(orders)])
            for round_index in range(1, a.rounds + 1)
            for count in (counts if round_index % 2 else list(reversed(counts)))]
schedule += [(count, True, 0, orders[0]) for count in counts]
for count, validate, round_index, arm_order in schedule:
    got = {}
    for arm in arm_order:
        remaining = a.budget_seconds - (time.monotonic() - start)
        if remaining <= 0:
            error = "overall diagnostic budget exhausted"
            break
        env = dict(mvk_env if arm == "mvk" else kk_env)
        env.update(GFXSUITE_PRESSURE_DESCRIPTORS=str(count), GFXSUITE_PRESSURE_DRAWS=str(a.draws))
        if arm != "mvk":
            env.update(LIMEN_KK_COMPUTE_OVERLAP="1" if arm == "kk_on" else "0",
                       LIMEN_KK_COMPUTE_OVERLAP_STATS="1" if validate and arm == "kk_on" else "0",
                       LIMEN_KK_COMPUTE_OVERLAP_TRACE="1" if validate and arm == "kk_on" else "0")
        suffix = "validation" if validate else f"timing-r{round_index}"
        prefix = out / "raw" / f"n{count}-{arm}-{suffix}"
        expected = mvk if arm == "mvk" else kk / "lib/libvulkan_kosmickrisp.dylib"
        result = runner.execute(binary, spv, "descriptor_pressure", 8 if validate else a.frames,
                                env, prefix, expected, "MoltenVK" if arm == "mvk" else "KosmicKrisp",
                                [kk, mvk.parent], validate=validate, timestamps=False,
                                warmup_ms=0 if validate else a.warmup_ms,
                                readbacks=validate and a.save_readbacks, timeout=max(0.1, min(15, remaining)))
        entry = {"descriptors": count, "arm": arm, "validation": validate,
                 "round": round_index, "arm_order": list(arm_order), "result": result}
        rows.append(entry); got[arm] = result
        metadata = result.get("descriptor_pressure", {})
        if not result.get("ok") or metadata.get("sampled_descriptors_per_set") != count or metadata.get("draws_per_frame") != a.draws:
            error = f"{prefix.name}: failed execution, proof, or workload metadata"
            break
        if set(result["checksums"]) != {"storage", "depth"}:
            error = f"{prefix.name}: missing compute/render output checksums"
            break
        if validate and arm == "kk_on":
            stderr = prefix.with_suffix(".stderr").read_text()
            stats = []
            for line in stderr.splitlines():
                if "LIMEN_KK_COMPUTE_OVERLAP mode=1 " in line:
                    stats.append({k: int(v) for k, v in re.findall(r"\b([a-z_]+)=(\d+)", line)})
            entry["overlap_stats"] = stats
            expected_candidates = result["frames"] + result["warm_frames"]
            if len(stats) != 1 or stats[0].get("candidates", 0) < expected_candidates or stats[0].get("guarded") != 0:
                error = f"{prefix.name}: pending independent path not proved (fallback or unexpected guard)"
                break
        (out / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
    if error:
        break
    if not all(r["checksums"] == got["mvk"]["checksums"] for r in got.values()):
        error = f"n{count} round {round_index}: {'validation' if validate else 'timing'} output mismatch"
        break
(out / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
requested = len(counts) * 3 * (a.rounds + 1)
passed = error is None and len(rows) == requested
timing_stats = {}
for count in counts:
    modes = timing_stats.setdefault(str(count), {})
    for arm in orders[0]:
        runs = [row["result"] for row in rows if row["descriptors"] == count and row["arm"] == arm and not row["validation"] and row["result"].get("ok")]
        metrics = {"completed_rounds": len(runs)}
        for key in runner.METRICS:
            values = [r.get(key) for r in runs]
            if values and all(isinstance(v, (int, float)) for v in values):
                metrics[key] = {"values": values, "median": statistics.median(values), "min": min(values), "max": max(values)}
        modes[arm] = metrics
summary = {"passed": passed, "diagnostic_harness_and_output_pass": passed, "performance_acceptance": None,
           "error": error, "arms_completed": len(rows), "arms_requested": requested,
           "timing_rounds_requested": a.rounds, "warmup_ms": a.warmup_ms,
           "seconds": time.monotonic() - start, "timing_statistics": timing_stats,
           "note": "Diagnostic only: bounded descriptor workload, 300 frames and three alternating rounds by default, no acceptance threshold. Timing arms keep STATS/TRACE/timestamps off; separate validation arms prove the candidate path and output. Statistics are descriptive medians/ranges, not confidence intervals."}
(out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
print(json.dumps({k: v for k, v in summary.items() if k != "timing_statistics"}, indent=2))
raise SystemExit(0 if passed else 1)
