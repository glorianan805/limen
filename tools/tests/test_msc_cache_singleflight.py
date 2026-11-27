#!/usr/bin/env python3
"""Check same-device MSC compile coalescing and legacy or newly native controls."""
import argparse
import csv
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries


def main():
    p = argparse.ArgumentParser()
    for name in ["driver", "converter", "probe", "supported", "unsupported", "output"]:
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--formerly-unsupported-native", action="store_true",
                   help="require the former physical-address rejection to compile natively and reuse AIR")
    a = p.parse_args()
    driver, converter, probe, supported, unsupported, output = [getattr(a, x).resolve() for x in ["driver", "converter", "probe", "supported", "unsupported", "output"]]
    output.mkdir(parents=True, exist_ok=False)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "PROBE_"))}
    env.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib", DYLD_PRINT_LIBRARIES="1",
               VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
               LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1", LIMEN_KK_SHADER_COMPILER="msc",
               LIMEN_KK_CACHE_LOG="1", MESA_SHADER_CACHE_DISABLE="false", PROBE_THREADS="16", LIMEN_TEST_MINIMAL_FEATURES="1",
               MESA_SHADER_CACHE_DIR=str(output / "mesa"), LIMEN_KK_METAL_CACHE_DIR=str(output / "metal"))
    inputs = {"formerly_unsupported_native": a.formerly_unsupported_native,
              "driver_sha256": hashlib.sha256((driver / "lib/libvulkan_kosmickrisp.dylib").read_bytes()).hexdigest(),
              "converter_sha256": hashlib.sha256(converter.read_bytes()).hexdigest(),
              "probe_sha256": hashlib.sha256(probe.read_bytes()).hexdigest(),
              "runner_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
              "shader_sha256": {x.name: hashlib.sha256(x.read_bytes()).hexdigest() for x in [supported, unsupported]},
              "environment": {k: v for k, v in env.items() if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_", "PROBE_"))}}
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2))
    results = []
    second = "address" if a.formerly_unsupported_native else "negative"
    for tag, shader, success in [("positive-cold", supported, True), ("positive-warm", supported, True),
                                 (second+"-cold", unsupported, a.formerly_unsupported_native),
                                 (second+"-warm", unsupported, a.formerly_unsupported_native)]:
        proc = subprocess.run([str(probe), *([str(shader)] * 32)], env=env, capture_output=True, text=True, timeout=90)
        (output / (tag + ".stdout")).write_text(proc.stdout)
        (output / (tag + ".stderr")).write_text(proc.stderr)
        rows = list(csv.DictReader(io.StringIO("\n".join(x for x in proc.stdout.splitlines() if not x.startswith("#")))))
        assert proc.returncode == 0 and len(rows) == 32 and all((x["ok"] == "1") == success for x in rows), (tag, proc.returncode, proc.stdout)
        assert verify_loaded_libraries(proc.stderr, driver, converter, "msc")["verified"]
        counts = {}
        for kind, result in re.findall(r"LIMEN_KK_MSC_CACHE kind=(\w+) result=(\S+)", proc.stderr):
            key = kind + "_" + result
            counts[key] = counts.get(key, 0) + 1
        row = {"tag": tag, "threads": 16, "pipeline_attempts": 32, "successes": sum(x["ok"] == "1" for x in rows), "cache": counts,
               "classification": "pipeline creation only; output covered separately",
               "feature_profile": next((x for x in proc.stderr.splitlines() if x.startswith("LIMEN_MSC_TEST_FEATURES")), None),
               "enabled_feature_bits": [x for x in proc.stderr.splitlines() if x.startswith("LIMEN_MSC_TEST_FEATURE_BITS")]}
        assert "profile=minimal-buffer-output" in (row["feature_profile"] or ""), row
        assert len(row["enabled_feature_bits"]) == 4, row
        results.append(row)
        print(json.dumps(row), flush=True)
        (output / "results.json").write_text(json.dumps(results, indent=2))
        expected = {"positive-cold": {"air_miss": 1, "dxil_miss": 1, "air_hit": 31},
                    "positive-warm": {"air_hit": 32},
                    "address-cold": {"air_miss": 1, "dxil_miss": 1, "air_hit": 31},
                    "address-warm": {"air_hit": 32},
                    "negative-cold": {"air_miss": 1, "negative_stored": 1, "negative_hit": 31},
                    "negative-warm": {"negative_hit": 32}}[tag]
        assert counts == expected, (tag, counts, expected)
    print("MSC_CACHE_SINGLEFLIGHT_OK attempts=128 threads=16")


if __name__ == "__main__":
    main()
