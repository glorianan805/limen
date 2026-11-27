#!/usr/bin/env python3
"""Compare actual Vulkan texture-transfer correctness and warm GPU sampling cost."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--size", type=int, default=4096)
    parser.add_argument("--rounds", type=int, default=20)
    parser.add_argument("--pairs", type=int, default=4)
    args = parser.parse_args()
    if not 1 <= args.pairs <= 12:
        parser.error("--pairs must be 1..12")
    root = Path(__file__).resolve().parents[2]
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    drivers = {"baseline": args.baseline.resolve(), "candidate": args.candidate.resolve()}
    executable, shader = output / "texture-usage-bench", output / "texture-usage-bench.spv"
    source = root / "tools/tests/texture_usage_bench.c"
    shader_source = root / "tools/tests/texture_usage_bench.comp"
    loader = drivers["baseline"] / "loader"
    commands = [
        ["clang", "-O2", "-Wall", "-Wextra", "-Werror", "-Wno-unused-function",
         "-I" + str(loader), str(source), "-L" + str(loader / "lib"), "-lvulkan",
         "-Wl,-rpath," + str(loader / "lib"), "-o", str(executable)],
        ["glslangValidator", "-V", "--target-env", "vulkan1.2",
         str(shader_source), "-o", str(shader)],
    ]
    with (output / "build.log").open("w") as log:
        for command in commands:
            subprocess.run(command, check=True, stdout=log, stderr=subprocess.STDOUT, timeout=60)
    inputs = {
        "commands": commands, "size": args.size, "rounds": args.rounds,
        "pairs": args.pairs, "warmup_dispatches": 32,
        "scope": "Native Vulkan via KosmicKrisp/MSC. Warm GPU timestamps exclude pipeline creation and image upload; not game FPS.",
        "sources": {str(p.relative_to(root)): hashlib.sha256(p.read_bytes()).hexdigest()
                    for p in (source, shader_source, Path(__file__).resolve())},
        "drivers": {label: {"path": str(driver),
                    "sha256": hashlib.sha256((driver / "lib/libvulkan_kosmickrisp.dylib").read_bytes()).hexdigest(),
                    "build_lock": (driver / "build.lock").read_text()}
                    for label, driver in drivers.items()},
    }
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    rows = []
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_"))}

    def run(label, pattern, pair, size, rounds):
        driver = drivers[label]
        tag = f"{pattern}-{pair}-{label}"
        converter = driver / "lib/libmetalirconverter.dylib"
        env = dict(base, DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib",
                   DYLD_PRINT_LIBRARIES="1", VK_LOADER_DEBUG="driver",
                   VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                   LIMEN_KK_SHADER_COMPILER="msc", LIMEN_KK_MSC_COMPARE="1",
                   LIMEN_KK_MSC_DYLIB=str(converter),
                   MESA_SHADER_CACHE_DIR=str(output / "cache" / label / "mesa"),
                   LIMEN_KK_METAL_CACHE_DIR=str(output / "cache" / label / "metal"))
        command = [str(executable), str(shader), str(size), pattern, str(rounds)]
        proc = subprocess.run(command, env=env, capture_output=True, text=True, timeout=90)
        (output / (tag + ".stdout")).write_text(proc.stdout)
        (output / (tag + ".stderr")).write_text(proc.stderr)
        if proc.returncode:
            raise RuntimeError(f"{tag}: exit {proc.returncode}\n{proc.stdout}\n{proc.stderr[-3000:]}")
        records = [json.loads(line) for line in proc.stdout.splitlines() if line.startswith("{")]
        loaded = verify_loaded_libraries(proc.stderr, driver, converter,
                                        "msl" if pattern == "rgb9e5" else "msc")
        if not loaded["verified"]:
            raise RuntimeError(f"{tag}: incorrect loaded libraries: {loaded}")
        copies = [r for r in records if r["kind"] == "copy"]
        if len(copies) != 1 or copies[0]["mismatches"]:
            raise RuntimeError(f"{tag}: copy readback failed")
        values = [r["gpu_ms"] for r in records if r["kind"] == "sample"]
        result = next((r for r in records if r["kind"] == "output"), None)
        if pattern != "rgb9e5":
            if (len(values) != rounds or not result or result["mismatches"] or
                    "LIMEN_KK_SHADER_COMPILER path=msc stages=1" not in proc.stderr):
                raise RuntimeError(f"{tag}: missing native output/timing proof")
        row = {"tag": tag, "label": label, "pattern": pattern, "pair": pair,
               "command": command, "loader": loaded, "records": records,
               "median_gpu_ms": statistics.median(values) if values else None}
        rows.append(row)
        (output / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
        print(json.dumps({"tag": tag, "median_gpu_ms": row["median_gpu_ms"],
                          "output": result, "copy_words": copies[0]["words"]}), flush=True)

    for label in drivers:
        run(label, "rgb9e5", 0, 256, 1)
    for pattern in ("blocks", "noise"):
        for pair in range(args.pairs):
            order = ("baseline", "candidate") if pair % 2 == 0 else ("candidate", "baseline")
            for label in order:
                run(label, pattern, pair, args.size, args.rounds)
    summary = {"scope": inputs["scope"], "patterns": {}, "all_readbacks_correct": True}
    for pattern in ("blocks", "noise"):
        selected = [r for r in rows if r["pattern"] == pattern]
        hashes = {record["hash"] for row in selected for record in row["records"]
                  if record["kind"] == "output"}
        if len(hashes) != 1:
            raise RuntimeError(f"{pattern}: different output across drivers or repetitions")
        by_label = {label: [row["median_gpu_ms"] for row in selected if row["label"] == label]
                    for label in drivers}
        deltas = [100 * (by_label["candidate"][i] / by_label["baseline"][i] - 1)
                  for i in range(args.pairs)]
        summary["patterns"][pattern] = {
            "process_medians_ms": by_label,
            "median_process_gpu_ms": {k: statistics.median(v) for k, v in by_label.items()},
            "paired_candidate_time_change_percent": deltas,
            "median_paired_time_change_percent": statistics.median(deltas),
            "output_hash": next(iter(hashes)),
        }
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
