#!/usr/bin/env python3
"""Check zero-range push repair and compiler-process crash containment on GPU output."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "fixture", "output"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--assertions", action="store_true")
    a = parser.parse_args()
    driver, converter, fixture, output = (getattr(a, n).resolve()
        for n in ("driver", "converter", "fixture", "output"))
    output.mkdir(parents=True, exist_ok=False)
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_", "DXIL_"))}
    base.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib",
                DYLD_PRINT_LIBRARIES="1",
                VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_SHADER_COMPILER="msc",
                MESA_SHADER_CACHE_DISABLE="true", LIMEN_KK_METAL_CACHE_DIR="0")
    cases = [("zero-repaired", True, {"LIMEN_KK_MSC_WORKER_TEST_PUSH_RANGE": "zero"}, "msc"),
             ("abort-normal", False, {"LIMEN_KK_MSC_WORKER_TEST_CRASH": "1"}, "msl"),
             ("abort-strict", True, {"LIMEN_KK_MSC_WORKER_TEST_CRASH": "1"}, "failed")]
    if a.assertions:
        cases += [("zero-unrepaired-normal", False,
                   {"LIMEN_KK_MSC_WORKER_TEST_PUSH_RANGE": "unsafe-zero"}, "msl"),
                  ("zero-unrepaired-strict", True,
                   {"LIMEN_KK_MSC_WORKER_TEST_PUSH_RANGE": "unsafe-zero"}, "failed")]
    results = []
    for tag, strict, injection, path in cases:
        directory = output / tag
        directory.mkdir()
        env = dict(base, **injection, LIMEN_KK_MSC_COMPARE=str(int(strict)),
                   LIMEN_KK_MSC_DUMP_DIR=str(directory / "limen-diagnostics" / "dumps"))
        command = [str(fixture / "msc-sparse-texel-rebind"),
                   str(fixture / "r32-uniform-ordinary.spv"), "0", "0", "0"]
        proc = subprocess.run(command, env=env, capture_output=True, text=True, timeout=90)
        (directory / "stdout").write_text(proc.stdout)
        (directory / "stderr").write_text(proc.stderr)
        libraries = verify_loaded_libraries(proc.stderr, driver, converter, "msc")
        assert libraries["verified"], libraries
        assert (proc.returncode == 0) == (path != "failed"), (tag, proc.returncode, proc.stdout)
        assert f"LIMEN_KK_SHADER_COMPILER path={path}" in proc.stderr, (tag, proc.stderr[-4000:])
        assert proc.returncode >= 0, "the Vulkan caller died on a signal"
        ranges = [int(x) for x in re.findall(r"test_zero_push_ranges=(\d+)", proc.stderr)]
        if "PUSH_RANGE" in " ".join(injection):
            assert ranges and min(ranges) > 0, (tag, ranges)
        if "unrepaired" in tag:
            assert "ret == (*size > 0)" in proc.stderr, proc.stderr[-4000:]
        records = [json.loads(p.read_text()) for p in directory.glob("limen-diagnostics/dumps/*/*/failure.json")]
        if path == "msc":
            assert not records
        else:
            assert records and all(r.get("completed") for r in records)
            assert any("worker lost" in r["reason"] for r in records)
        results.append(dict(tag=tag, exit=proc.returncode, compiler_path=path,
                            push_loads=ranges, records=len(records), libraries=libraries,
                            output=proc.stdout.strip()))
    (output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    print(json.dumps({"passed": True, "processes": len(results), "assertions": a.assertions}))


if __name__ == "__main__":
    main()
