#!/usr/bin/env python3
"""Alternate pinned KK/MoltenVK arms, retain every result, and fail closed.

Timing is separate from visible-output validation. GPU progress timestamps are
optional because they can perturb overlap. See README.md. Assisted-by: LLM.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import statistics
import signal
import subprocess
import sys
import time

METRICS = ("record_ms", "submit_ms", "wait_ms", "frame_ms", "cpu_ms", "gpu_ms",
           "gpu_first_vertex_end_ms", "gpu_first_fragment_end_ms")
PREFIXES = ("DYLD_", "VK_", "MESA_", "LIMEN_", "MVK_", "GFXSUITE_")

def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()

def driver_proof(stderr, result, expected, name, roots, parent_pid):
    # Compile workers share stderr; dyld can interleave their lines byte by byte.
    # Only complete UUID/path records can prove or contradict a loaded library.
    pattern = re.compile(r"^dyld\[(\d+)\]: <[0-9A-Fa-f-]{36}> (/[^<>\r\n]+)$")
    records = [Path(match.group(2)) for line in stderr.splitlines()
               if (match := pattern.fullmatch(line)) and int(match.group(1)) == parent_pid]
    actual = result.get("driver", "").lower().replace(" ", "")
    if expected not in records or name.lower() not in actual:
        raise ValueError(f"loaded-driver proof failed: wanted {expected}, got {result.get('driver')}")
    unexpected = []
    for path in records:
        if not re.search(r"(libvulkan|libMoltenVK|libSPIRV|libLLVM|libmetalirconverter|limen-msc)", path.name):
            continue
        if not any(path == root or root in path.parents for root in roots):
            unexpected.append(str(path))
    if unexpected:
        raise ValueError("unexpected graphics dependencies: " + ", ".join(unexpected))

def execute(binary, spv, case, frames, env, path, expected, name, roots,
            *, validate=False, timestamps=False, warmup_ms=750, readbacks=False, timeout=300):
    path.parent.mkdir(parents=True, exist_ok=True)
    command = [str(binary), str(spv), case, str(frames), "--warmup-ms", str(warmup_ms)]
    if validate:
        command.append("--validate")
    if timestamps:
        command.append("--gpu-timestamps")
    if readbacks:
        directory = path.with_suffix(".pixels")
        directory.mkdir(exist_ok=True)
        command += ["--readback-dir", str(directory)]
    started = time.time()
    try:
        proc = subprocess.Popen(command, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                text=True, start_new_session=True)
        try:
            stdout, stderr = proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired as exc:
            os.killpg(proc.pid, signal.SIGKILL)
            exc.stdout, exc.stderr = proc.communicate()
            raise
        path.with_suffix(".stdout").write_text(stdout)
        path.with_suffix(".stderr").write_text(stderr)
        if proc.returncode:
            raise ValueError(f"process exit {proc.returncode}")
        lines = stdout.strip().splitlines()
        if not lines:
            raise ValueError("missing JSON result")
        result = json.loads(lines[-1])
        if "skipped" in result:
            raise ValueError("unsupported case: " + result["skipped"])
        if result.get("case") != case or result.get("frames") != frames:
            raise ValueError("case/frame identity mismatch")
        if result.get("suite_version") != 2:
            raise ValueError("expected version 2 binary")
        if bool(result.get("validation")) != validate:
            raise ValueError("validation mode mismatch")
        if not result.get("checksums"):
            raise ValueError("missing output checksum")
        driver_proof(stderr, result, expected, name, roots, proc.pid)
        result["pid"] = proc.pid
        if re.search(r"LIMEN_KK_[^\n]*(mismatch|VERIFY_FAIL)", stderr, re.I):
            raise ValueError("driver verification mismatch")
        result["elapsed_seconds"] = time.time() - started
        result["command"] = command
        result["ok"] = True
    except subprocess.TimeoutExpired as exc:
        path.with_suffix(".stdout").write_text((exc.stdout or b"").decode(errors="replace") if isinstance(exc.stdout, bytes) else (exc.stdout or ""))
        path.with_suffix(".stderr").write_text((exc.stderr or b"").decode(errors="replace") if isinstance(exc.stderr, bytes) else (exc.stderr or ""))
        result = {"ok": False, "error": f"timeout after {timeout}s", "command": command}
    except (ValueError, KeyError, TypeError) as exc:
        result = {"ok": False, "error": str(exc), "command": command}
    path.with_suffix(".json").write_text(json.dumps(result, indent=2) + "\n")
    return result

def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("binary", "spv", "kk", "mvk", "out"):
        p.add_argument("--" + key, type=Path, required=True)
    p.add_argument("--rounds", type=int, default=3)
    p.add_argument("--frames", type=int, default=300)
    p.add_argument("--warmup-ms", type=int, default=750)
    p.add_argument("--cases", default="")
    p.add_argument("--kk-env", action="append", default=[], help="NAME=VALUE for KK")
    p.add_argument("--gpu-timestamps", action="store_true")
    p.add_argument("--validation-only", action="store_true")
    p.add_argument("--save-readbacks", action="store_true")
    p.add_argument("--timeout", type=int, default=300)
    p.add_argument("--max-ratio", type=float, default=1.25)
    a = p.parse_args()
    if a.rounds < 1 or a.frames < 8 or a.warmup_ms < 0:
        p.error("rounds >= 1, frames >= 8, and warmup-ms >= 0 are required")
    binary, spv, kk, mvk, out = (getattr(a, k).resolve() for k in ("binary", "spv", "kk", "mvk", "out"))
    if (out / "manifest.json").exists():
        p.error("output already has a manifest; choose a new directory")
    out.mkdir(parents=True, exist_ok=True)
    icd = out / "mvk_icd.json"
    icd.write_text(json.dumps({"file_format_version": "1.0.0", "ICD": {
        "library_path": str(mvk), "api_version": "1.2.0", "is_portability_driver": True}}))
    manifests = sorted((kk / "icd.d").glob("*.json"))
    if len(manifests) != 1:
        p.error(f"expected exactly one KK ICD, found {len(manifests)}")
    overrides = {}
    for setting in a.kk_env:
        if "=" not in setting:
            p.error("kk-env must be NAME=VALUE")
        name, value = setting.split("=", 1)
        if not name.startswith("LIMEN_KK_"):
            p.error("kk-env is limited to LIMEN_KK_* switches")
        overrides[name] = value
    base = {k: v for k, v in os.environ.items() if not k.startswith(PREFIXES)}
    loader = str(kk / "loader/lib")
    arms = {
        "kk": dict(base, DYLD_LIBRARY_PATH=f"{kk}/lib:{loader}", DYLD_PRINT_LIBRARIES="1",
                   VK_DRIVER_FILES=str(manifests[0]), LIMEN_KK_MSC_DYLIB=str(kk / "lib/libmetalirconverter.dylib"),
                   LIMEN_KK_SHADER_COMPILER="msc", MESA_SHADER_CACHE_DIR=str(out / "cache/mesa"),
                   LIMEN_KK_METAL_CACHE_DIR=str(out / "cache/metal"), **overrides),
        "mvk": dict(base, DYLD_LIBRARY_PATH=loader, DYLD_PRINT_LIBRARIES="1", VK_DRIVER_FILES=str(icd)),
    }
    want = {"kk": (kk / "lib/libvulkan_kosmickrisp.dylib", "KosmicKrisp"),
            "mvk": (mvk, "MoltenVK")}
    roots = [kk, mvk.parent]
    listing = subprocess.run([str(binary), str(spv), "list"], env=arms["kk"],
                             capture_output=True, text=True, check=True).stdout
    cases = [line.split("\t", 2) for line in listing.splitlines()]
    if a.cases:
        selected = set(a.cases.split(","))
        unknown = selected - {c[0] for c in cases} - {c[1] for c in cases}
        if unknown:
            p.error("unknown cases/groups: " + ", ".join(sorted(unknown)))
        cases = [c for c in cases if c[0] in selected or c[1] in selected]
    if not cases:
        p.error("no cases selected")
    files = [binary, *sorted(spv.glob("*.spv")), mvk,
             *sorted((kk / "lib").glob("*.dylib")),
             *sorted((kk / "loader/lib").glob("*.dylib")),
             kk / "bin/limen-msc-compile-worker", Path(__file__).resolve()]
    manifest = {"suite_version": 2, "started_unix": time.time(), "rounds": a.rounds,
                "frames": a.frames, "warmup_ms": a.warmup_ms, "timestamps": a.gpu_timestamps,
                "validation_only": a.validation_only, "kk_env": overrides,
                "cases": [c[0] for c in cases], "sha256": {str(f): sha(f) for f in files}}
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    rows = []
    for name, group, what in cases:
        got = {"kk": [], "mvk": []}
        checks = {}
        for round_index in range(a.rounds):
            for arm in (("kk", "mvk") if round_index % 2 == 0 else ("mvk", "kk")):
                path = out / "raw" / f"{name}-{arm}-r{round_index + 1}"
                result = execute(binary, spv, name, 8 if a.validation_only else a.frames,
                                 arms[arm], path, *want[arm], roots, validate=a.validation_only,
                                 timestamps=a.gpu_timestamps and not a.validation_only,
                                 warmup_ms=0 if a.validation_only else a.warmup_ms,
                                 readbacks=a.save_readbacks and a.validation_only and round_index == 0,
                                 timeout=a.timeout)
                got[arm].append(result)
                if round_index == 0:
                    checks[arm] = result if a.validation_only else execute(
                        binary, spv, name, 8, arms[arm], out / "checks" / f"{name}-{arm}",
                        *want[arm], roots, validate=True, warmup_ms=0,
                        readbacks=a.save_readbacks, timeout=a.timeout)
        row = {"case": name, "group": group, "what": what, "validation": checks}
        complete = all(len(runs) == a.rounds and all(t.get("ok") for t in runs) for runs in got.values())
        check_ok = all(t.get("ok") for t in checks.values())
        checksum_match = check_ok and checks["kk"]["checksums"] == checks["mvk"]["checksums"]
        row["rounds_complete"] = complete
        row["correctness_pass"] = bool(checksum_match)
        row["timing_checksum_match"] = complete and all(
            t["checksums"] == got["mvk"][0]["checksums"] for runs in got.values() for t in runs)
        for arm, runs in got.items():
            row[arm + "_runs"] = runs
            row[arm] = {}
            if complete:
                for key in METRICS:
                    values = [t.get(key) for t in runs]
                    if all(isinstance(v, (int, float)) for v in values):
                        row[arm][key] = statistics.median(values)
                        row[arm][key + "_range"] = [min(values), max(values)]
            else:
                row[arm]["error"] = "; ".join(t.get("error", "") for t in runs if not t.get("ok")) or "other arm failed"
        if complete and a.validation_only:
            row["performance_pass"] = None
            print(f"{name:27s} correctness={'PASS' if checksum_match and row['timing_checksum_match'] else 'FAIL'}", flush=True)
        elif complete:
            row["ratios"] = {key: row["kk"][key] / max(row["mvk"][key], 1e-9)
                             for key in ("frame_ms", "cpu_ms")}
            row["performance_pass"] = all(ratio <= a.max_ratio for ratio in row["ratios"].values())
            print(f"{name:27s} frame {row['kk']['frame_ms']:7.3f}/{row['mvk']['frame_ms']:7.3f} "
                  f"x{row['ratios']['frame_ms']:.2f}  CPU x{row['ratios']['cpu_ms']:.2f}  "
                  f"pixels={'PASS' if checksum_match else 'FAIL'}", flush=True)
        else:
            row["performance_pass"] = False
            print(f"{name:27s} FAILED: {row['kk']} {row['mvk']}", flush=True)
        rows.append(row)
        (out / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
    ok = all(r["rounds_complete"] and r["correctness_pass"] and r["timing_checksum_match"] for r in rows)
    summary = {"harness_and_pixels_pass": ok,
               "performance_pass": None if a.validation_only else all(r["performance_pass"] for r in rows) and ok,
               "cases": len(rows), "failed_cases": [r["case"] for r in rows if not (
                   r["rounds_complete"] and r["correctness_pass"] and r["timing_checksum_match"])],
               "over_ratio": [] if a.validation_only else [r["case"] for r in rows if not r["performance_pass"]],
               "max_ratio": a.max_ratio, "finished_unix": time.time()}
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary), flush=True)
    return 0 if ok else 1

if __name__ == "__main__":
    sys.exit(main())
