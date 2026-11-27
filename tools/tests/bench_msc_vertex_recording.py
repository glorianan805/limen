#!/usr/bin/env python3
"""Measure CPU vertex command recording; never submit or claim pixel correctness.
Assisted-by: LLM. Run only the explicit --record-only self-authored fixture mode.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries, verify_compiler_selection


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "fixture", "output"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--draws", type=int, default=10000)
    p.add_argument("--repetitions", type=int, default=3)
    a = p.parse_args()
    if not 1 <= a.draws <= 100000 or not 1 <= a.repetitions <= 10:
        p.error("draws must be 1..100000 and repetitions 1..10")
    d, c, f, out = [getattr(a, name).resolve() for name in
                    ("driver", "converter", "fixture", "output")]
    out.mkdir(parents=True, exist_ok=False)
    files = [d / "lib/libvulkan_kosmickrisp.dylib", d / "build.lock", c,
             f / "msc-vertex-robustness", f / "build-manifest.json",
             f / "active.vert.spv", f / "color.frag.spv", Path(__file__).resolve(),
             Path(__file__).resolve().parents[1] / "msc_host_common.py"]
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))}
    env.update(DYLD_LIBRARY_PATH=f"{d}/lib:{d}/loader/lib",
               DYLD_PRINT_LIBRARIES="1",
               VK_DRIVER_FILES=str(d / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
               LIMEN_KK_MSC_DYLIB=str(c), LIMEN_KK_MSC_COMPARE="1",
               LIMEN_KK_CACHE_LOG="0", LIMEN_KK_GPL="1")
    inputs = {"scope": "CPU command recording only; no queue submission or pixel check",
              "output_verified": False, "draws": a.draws,
              "repetitions": a.repetitions,
              "commands": "Same bindVertexBuffers2 + draw each iteration; range64 stable or64/48 alternating",
              "driver_build": (d / "build.lock").read_text(),
              "sha256": {str(x): hashlib.sha256(x.read_bytes()).hexdigest() for x in files}}
    (out / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    rows = []

    def run(mode, vary, repeat, diagnostic=False):
        tag = f"{mode}-{'changed' if vary else 'stable'}-{repeat}"
        run_env = dict(env, LIMEN_KK_SHADER_COMPILER=mode,
                       LIMEN_KK_MSC_VERTEX_LOG="1" if diagnostic else "0",
                       MESA_SHADER_CACHE_DIR=str(out / mode / "mesa"),
                       LIMEN_KK_METAL_CACHE_DIR=str(out / mode / "metal"))
        draws = 16 if diagnostic else a.draws
        cmd = [str(f / "msc-vertex-robustness"), str(f / "active.vert.spv"),
               str(f / "color.frag.spv"), "valid", "--record-only", f"--draw-repeats={draws}"]
        if vary:
            cmd.append("--vary-binding")
        proc = subprocess.run(cmd, env=run_env, text=True, capture_output=True, timeout=60)
        (out / (tag + ".stdout")).write_text(proc.stdout)
        (out / (tag + ".stderr")).write_text(proc.stderr)
        result = json.loads(proc.stdout) if proc.stdout.strip() else {}
        loaded = verify_loaded_libraries(proc.stderr, d, c, mode)
        selection = verify_compiler_selection(proc.stderr)
        uploads = proc.stderr.count("LIMEN_KK_MSC_VERTEX metadata=upload ")
        reuses = proc.stderr.count("LIMEN_KK_MSC_VERTEX metadata=reuse")
        success = (proc.returncode == 0 and loaded["verified"] and
                   result.get("mode") == "record-only" and
                   result.get("output_verified") is False and
                   result.get("draws") == draws and
                   result.get("binding_changes") == vary and
                   result.get("recording_ns", 0) > 0)
        if mode == "msc":
            success = success and selection["verified"]
            if diagnostic:
                success = success and uploads == (draws if vary else 1) and reuses == (0 if vary else draws - 1)
        else:
            success = success and not selection["paths"].get("msc") and not selection["paths"].get("failed")
        row = dict(tag=tag, mode=mode, binding_changes=vary, repeat=repeat,
                   diagnostic=diagnostic, command=cmd, exit=proc.returncode,
                   measurement=result, loader=loaded, selection=selection,
                   uploads=uploads, reuses=reuses, success=bool(success))
        rows.append(row)
        (out / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
        print(json.dumps({k: row[k] for k in ("tag", "measurement", "uploads", "reuses", "success")}), flush=True)
        if not success:
            raise SystemExit(f"recording control failed: {tag}; see preserved logs")

    # Warm both compiler paths and verify state-change diagnostics before timing.
    for vary in (False, True):
        for mode in ("msl", "msc"):
            run(mode, vary, "diagnostic", diagnostic=True)
    for repeat in range(a.repetitions):
        modes = ("msc", "msl") if repeat % 2 else ("msl", "msc")
        for vary in (False, True):
            for mode in modes:
                run(mode, vary, repeat)
    measurements = {}
    for vary in (False, True):
        label = "changed" if vary else "stable"
        measurements[label] = {}
        for mode in ("msl", "msc"):
            values = [x["measurement"]["ns_per_draw"] for x in rows
                      if not x["diagnostic"] and x["binding_changes"] == vary and x["mode"] == mode]
            measurements[label][mode] = {"median_ns_per_draw": statistics.median(values),
                                         "min_ns_per_draw": min(values), "max_ns_per_draw": max(values)}
        measurements[label]["msc_to_msl_ratio"] = (
            measurements[label]["msc"]["median_ns_per_draw"] /
            measurements[label]["msl"]["median_ns_per_draw"])
    summary = dict(scope=inputs["scope"], output_verified=False, processes=len(rows),
                   timed_draws=4 * a.repetitions * a.draws, measurements=measurements)
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary), flush=True)


if __name__ == "__main__":
    main()
