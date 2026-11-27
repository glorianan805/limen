#!/usr/bin/env python3
"""Run the portable draw fixture against explicit native host ICDs.

Offscreen throughput includes fence draining; recording CPU time excludes GPU
waits. Never interpret either as displayed FPS. Assisted-by: LLM.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import statistics
import subprocess

from msc_host_common import verify_loaded_libraries


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--kk", type=Path, required=True)
    p.add_argument("--moltenvk", type=Path, required=True)
    p.add_argument("--fixture", type=Path, required=True)
    p.add_argument("--shaders", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--repeats", type=int, default=3)
    p.add_argument("--frames", type=int, default=10)
    p.add_argument("--draw-counts", type=int, nargs="+", default=[100, 1000, 10000, 50000])
    p.add_argument("--reuse", choices=("0", "1"))
    p.add_argument("--arms", nargs="+", choices=("kk", "moltenvk"), default=["kk", "moltenvk"])
    a = p.parse_args()
    if not 1 <= a.repeats <= 10 or not 1 <= a.frames <= 10000:
        p.error("repeats or frames outside limits")
    if any(not 1 <= n <= 100000 for n in a.draw_counts):
        p.error("draw counts must be 1..100000")
    kk, mvk, fixture, shaders, out = [x.resolve() for x in
        (a.kk, a.moltenvk, a.fixture, a.shaders, a.output)]
    out.mkdir(parents=True, exist_ok=False)
    manifest = out / "moltenvk.json"
    manifest.write_text(json.dumps({"file_format_version": "1.0.0", "ICD": {
        "library_path": str(mvk / "libMoltenVK.dylib"),
        "api_version": "1.4.0", "is_portability_driver": True}}) + "\n")
    base = {k: v for k, v in os.environ.items() if not k.startswith(
        ("DYLD_", "VK_", "MESA_", "LIMEN_", "MTL_")) and k != "DISPLAY"}
    converter = kk / "lib/libmetalirconverter.dylib"
    common = dict(DYLD_PRINT_LIBRARIES="1",
        DYLD_LIBRARY_PATH=f"{kk}/lib:{kk}/loader/lib",
        MESA_SHADER_CACHE_DIR=str(out / "mesa"),
        LIMEN_KK_METAL_CACHE_DIR=str(out / "metal"),
        LIMEN_KK_SHADER_COMPILER="msc", LIMEN_KK_MSC_COMPARE="1",
        LIMEN_KK_MSC_LEAN="1", LIMEN_KK_MSC_PRUNE="1",
        LIMEN_KK_MSC_OBSERVED="1", LIMEN_KK_QUERY_AUDIT="0",
        LIMEN_KK_MSC_WARM_WORKERS="1", LIMEN_KK_MSC_WORKERS="4",
        LIMEN_KK_FUTURE_WAIT_IDLE="1", LIMEN_KK_COMPILE_QOS="1",
        LIMEN_KK_GPL="1", MESA_KK_EXPERIMENTAL="custom_border")
    if a.reuse is not None:
        common["LIMEN_KK_DRAW_UPLOAD_REUSE"] = a.reuse
    rows = []
    inputs = [fixture, shaders / "draw.vert.spv", shaders / "draw.frag.spv",
              kk / "lib/libvulkan_kosmickrisp.dylib", kk / "build.lock",
              mvk / "libMoltenVK.dylib", mvk / "build.lock", Path(__file__)]
    (out / "inputs.json").write_text(json.dumps({
        "sha256": {str(x): hashlib.sha256(x.read_bytes()).hexdigest() for x in inputs},
        "environment": common, "nice": os.getpriority(os.PRIO_PROCESS, 0),
        "scope": "offscreen microbenchmark, no VM or presentation"}, indent=2) + "\n")
    if os.getpriority(os.PRIO_PROCESS, 0) != 0:
        raise SystemExit("timing requires nice 0")
    for repeat in range(a.repeats):
        for draws in a.draw_counts:
            for variant, cbs, period in [
                ("same", 1, 16), ("push", 1, 16), ("descriptor", 1, 16),
                ("vertex", 1, 16), ("pipeline", 1, 1), ("pipeline", 1, 16),
                ("dynamic", 1, 16), ("indexed", 1, 16), ("same", min(draws, 64), 16)]:
                for arm in (a.arms if repeat % 2 == 0 else list(reversed(a.arms))):
                    tag = f"{arm}-{repeat}-{draws}-{variant}-{cbs}-{period}"
                    env = dict(base, **common, VK_DRIVER_FILES=str(
                        kk / "icd.d/kosmickrisp_mesa_icd.aarch64.json" if arm == "kk" else manifest))
                    cmd = list(map(str, [fixture, shaders / "draw.vert.spv", shaders / "draw.frag.spv",
                        variant, draws, a.frames, cbs, period]))
                    proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=180)
                    (out / (tag + ".stdout")).write_text(proc.stdout)
                    (out / (tag + ".stderr")).write_text(proc.stderr)
                    measurement = json.loads(proc.stdout) if proc.stdout.strip() else {}
                    if arm == "kk":
                        loader = verify_loaded_libraries(proc.stderr, kk, converter, "msc")
                    else:
                        expected = (mvk / "libMoltenVK.dylib").resolve()
                        loaded = {Path(path).resolve() for path in re.findall(
                            r"^dyld\[\d+\]:\s+(?:<[^>]+>\s+)?(/[^\n]+)$",
                            proc.stderr, re.M)}
                        actual = {path for path in loaded if path.name == "libMoltenVK.dylib"}
                        loader_hash = hashlib.sha256((kk / "loader/lib/libvulkan.dylib").read_bytes()).digest()
                        actual_loaders = {path for path in loaded if re.match(r"libvulkan(?:\.[0-9]+)*\.dylib$", path.name)}
                        loader = {"verified": actual == {expected} and bool(actual_loaders) and all(
                            path.parent == kk / "loader/lib" and
                            hashlib.sha256(path.read_bytes()).digest() == loader_hash
                            for path in actual_loaders) and not any(
                            path.name == "libvulkan_kosmickrisp.dylib" for path in loaded),
                            "expected": str(expected), "actual": sorted(map(str, actual)),
                            "loaders": sorted(map(str, actual_loaders))}
                    passed = proc.returncode == 0 and measurement.get("output_verified") and loader["verified"]
                    rows.append(dict(tag=tag, arm=arm, repeat=repeat, command=cmd,
                        measurement=measurement, loader=loader, exit=proc.returncode, passed=bool(passed)))
                    (out / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
                    print(tag, measurement.get("cpu_ns_per_draw"), measurement.get("drained_ns_per_draw"), passed, flush=True)
                    if not passed:
                        raise SystemExit(f"failed {tag}; inspect saved logs")
    summary = []
    for row in rows:
        m = row["measurement"]
        key = (row["arm"], m["draws"], m["variant"], m["command_buffers"], m["pipeline_period"])
        if any(s["key"] == list(key) for s in summary):
            continue
        group = [r["measurement"] for r in rows if (r["arm"], r["measurement"]["draws"],
            r["measurement"]["variant"], r["measurement"]["command_buffers"], r["measurement"]["pipeline_period"]) == key]
        summary.append({"key": list(key), "samples": len(group), **{
            field: statistics.median(g[field] for g in group) for field in
            ("cpu_ns_per_draw", "record_ns_per_draw", "drained_ns_per_draw", "draws_per_second")}})
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    main()
