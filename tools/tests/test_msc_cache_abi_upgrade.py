#!/usr/bin/env python3
"""Verify an MSC stage-cache ABI upgrade using creation-only BDA controls."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import struct
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries
from test_msc_persistent_cache import packets


def main():
    parser = argparse.ArgumentParser()
    for name in ("old-driver", "driver", "converter", "fixtures", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    old_driver, driver, converter, fixtures, output = [
        getattr(args, name.replace("-", "_")).resolve()
        for name in ("old-driver", "driver", "converter", "fixtures", "output")
    ]
    output.mkdir(parents=True, exist_ok=False)
    environment = {k: v for k, v in os.environ.items()
                   if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "LIMEN_TEST_"))}
    environment.update(
        DYLD_PRINT_LIBRARIES="1", LIMEN_KK_MSC_DYLIB=str(converter),
        LIMEN_KK_SHADER_COMPILER="msc", LIMEN_KK_MSC_COMPARE="1",
        LIMEN_KK_CACHE_LOG="1", LIMEN_KK_CACHE_TIMING="1",
        MESA_SHADER_CACHE_DISABLE="false",
        MESA_SHADER_CACHE_DIR=str(output / "shared/mesa"),
        LIMEN_KK_METAL_CACHE_DIR=str(output / "shared/metal"))
    inputs = [converter, fixtures / "msc-buffer-address",
              fixtures / "address-glsl450.spv", Path(__file__).resolve()]
    for bundle in (old_driver, driver):
        inputs += [bundle / "build.lock", bundle / "lib/libvulkan_kosmickrisp.dylib",
                   bundle / "lib/libSPIRV-Tools.dylib", bundle / "loader/lib/libvulkan.1.dylib"]
    (output / "inputs.json").write_text(json.dumps({
        "measurement": "pipeline creation only; no draw, dispatch, fence or queue submission",
        "old_control": "0084 incorrect ROV annotation is expected to fail in conversion",
        "environment": {k: v for k, v in environment.items()
                        if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))},
        "sha256": {str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p in inputs}
    }, indent=2) + "\n")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    command = [str(fixtures / "msc-buffer-address"),
               str(fixtures / "address-glsl450.spv"), "--create-only"]
    results = []

    def run(tag, bundle, expected_failure=False):
        env = dict(environment,
                   DYLD_LIBRARY_PATH=f"{bundle}/lib:{bundle}/loader/lib",
                   VK_DRIVER_FILES=str(bundle / "icd.d/kosmickrisp_mesa_icd.aarch64.json"))
        started = time.monotonic()
        process = subprocess.run(command, env=env, text=True, capture_output=True, timeout=120)
        (output / (tag + ".stdout")).write_text(process.stdout)
        (output / (tag + ".stderr")).write_text(process.stderr)
        cache = re.findall(r"LIMEN_KK_MSC_CACHE kind=(\S+) result=(\S+) key=(\S+)",
                           process.stderr)
        paths = Counter(re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", process.stderr))
        libraries = verify_loaded_libraries(process.stderr, bundle, converter, "msc")
        row = {
            "tag": tag, "exit": process.returncode, "seconds": time.monotonic() - started,
            "cache_events": [{"kind": k, "result": r, "key": key} for k, r, key in cache],
            "cache": dict(Counter(k + "_" + r for k, r, _ in cache)),
            "compiler_paths": dict(paths), "libraries": libraries,
            "output_verified": False,
            "created": "pipeline_created=1 output_test=not_run" in process.stdout
        }
        row["success"] = libraries["verified"] and (
            process.returncode == -11 and not row["created"] if expected_failure else
            process.returncode == 0 and row["created"] and paths.get("msc") == 1
            and not paths.get("msl") and not paths.get("failed"))
        results.append(row)
        (output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
        print(json.dumps(row), flush=True)
        assert row["success"], row
        return row

    old = run("old-v3", old_driver, expected_failure=True)
    old_records = list(packets(output / "shared/mesa"))
    old_dxil = [(p, packet) for p, _, _, packet in old_records
                if struct.unpack_from("<I", packet, 8)[0] == 1]
    assert old_dxil, "The old process did not persist DXIL before failing; upgrade not exercised"
    old_files = {str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p, _ in old_dxil}

    cold = run("new-v4-cold", driver)
    assert cold["cache"] == {"air_miss": 1, "dxil_miss": 1}, cold
    old_keys = {event["key"] for event in old["cache_events"]}
    new_keys = {event["key"] for event in cold["cache_events"]}
    assert old_keys.isdisjoint(new_keys), (old_keys, new_keys)
    assert all(hashlib.sha256(Path(p).read_bytes()).hexdigest() == h
               for p, h in old_files.items()), "Old cache records were overwritten"

    warm = run("new-v4-warm", driver)
    assert warm["cache"] == {"air_hit": 1}, warm
    removed = 0
    for path, _, _, packet in packets(output / "shared/mesa"):
        if struct.unpack_from("<I", packet, 8)[0] == 2:
            path.unlink()
            removed += 1
    assert removed == 1, removed
    dxil = run("new-v4-dxil", driver)
    assert dxil["cache"] == {"air_miss": 1, "dxil_hit": 1}, dxil
    final = run("new-v4-final-warm", driver)
    assert final["cache"] == {"air_hit": 1}, final
    (output / "summary.json").write_text(json.dumps({
        "success": True, "processes": len(results),
        "expected_old_conversion_failure": 1, "new_pipeline_creations": 4,
        "old_persisted_dxil": old_files, "old_stage_keys": sorted(old_keys),
        "new_stage_keys": sorted(new_keys), "same_cache_directory": True,
        "output_verified": False
    }, indent=2) + "\n")
    print("MSC_CACHE_ABI_UPGRADE_OK creation_only=1 old_failure=1 new_creations=4")


if __name__ == "__main__":
    main()
