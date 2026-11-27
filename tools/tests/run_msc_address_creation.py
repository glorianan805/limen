#!/usr/bin/env python3
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import subprocess
import sys
import time
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries

def main():
    p = argparse.ArgumentParser()
    for name in ("driver", "converter", "fixtures", "output"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--modes", default="msl,msc")
    p.add_argument("--execute-output", action="store_true",
        help="Submit the fixtures and require expected readback instead of stopping after creation")
    a = p.parse_args()
    driver, converter, fixtures, output = [getattr(a, n).resolve() for n in
        ("driver", "converter", "fixtures", "output")]
    modes = a.modes.split(",")
    if any(m not in ("msc", "msl") for m in modes):
        p.error("modes must be msc or msl")
    output.mkdir(parents=True, exist_ok=False)
    env = {k:v for k,v in os.environ.items() if not k.startswith(
        ("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "LIMEN_TEST_"))}
    env.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib",
        DYLD_PRINT_LIBRARIES="1",
        VK_DRIVER_FILES=str(driver/"icd.d/kosmickrisp_mesa_icd.aarch64.json"),
        LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1",
        LIMEN_KK_CACHE_LOG="1", LIMEN_KK_MSC_ADDRESS_LOG="1",
        LIMEN_KK_METAL_CACHE_DIR="0", MESA_SHADER_CACHE_DISABLE="true",
        MESA_SHADER_CACHE_DIR=str(output/"mesa"))
    files = [driver/"build.lock", driver/"lib/libvulkan_kosmickrisp.dylib",
        driver/"lib/libSPIRV-Tools.dylib", driver/"loader/lib/libvulkan.1.dylib",
        converter, Path(__file__).resolve(),
        Path(__file__).resolve().parents[1]/"msc_host_common.py",
        fixtures/"build-inputs.json", fixtures/"msc-buffer-address",
        fixtures/"msc-shader-layer", *sorted(fixtures.glob("*.spv"))]
    (output/"inputs.json").write_text(json.dumps({
        "measurement":("GPU submission, fence completion and expected readback" if a.execute_output else
            "pipeline creation only; no draw, dispatch, fence or queue submission"),
        "environment":{k:v for k,v in env.items() if k.startswith(("DYLD_","VK_","MESA_","LIMEN_"))},
        "sha256":{str(x):hashlib.sha256(x.read_bytes()).hexdigest() for x in files}}, indent=2)+"\n")
    cases = [
        ("address-glsl450", [str(fixtures/"msc-buffer-address"), str(fixtures/"address-glsl450.spv"), "--create-only"]),
        ("address-vmm", [str(fixtures/"msc-buffer-address"), str(fixtures/"address-vmm.spv"), "--create-only", "--memory-model"]),
        ("shader-layer", [str(fixtures/"msc-shader-layer"), str(fixtures/"layer.vert.spv"), str(fixtures/"layer.frag.spv"), "--create-only"])]
    if a.execute_output:
        cases = [(tag, [arg for arg in command if arg != "--create-only"])
                 for tag, command in cases]
    results = []
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    for tag, command in cases:
        for mode in modes:
            name = tag + "-" + mode
            begin = time.monotonic()
            process = subprocess.run(command, env=dict(env, LIMEN_KK_SHADER_COMPILER=mode),
                text=True, capture_output=True, timeout=120)
            (output/(name+".stdout")).write_text(process.stdout)
            (output/(name+".stderr")).write_text(process.stderr)
            paths = Counter(re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", process.stderr))
            loaded = verify_loaded_libraries(process.stderr, driver, converter, mode)
            expected = ("output_test=pass layers=2 pixels_checked=2048 channel_mismatches=0"
                if tag == "shader-layer" else "output_test=pass checked=4096 mismatches=0")
            output_verified = a.execute_output and expected in process.stdout and process.returncode == 0
            result_ok = output_verified if a.execute_output else "pipeline_created=1 output_test=not_run" in process.stdout
            row = {"tag":tag, "mode":mode, "command":command, "exit":process.returncode,
                "wall_seconds":time.monotonic()-begin, "libraries":loaded,
                "compiler_paths":dict(paths),
                "address_lookups":re.findall(r"LIMEN_KK_MSC_ADDRESS stage=(\S+) lookups=(\d+)",process.stderr),
                "output_verified":output_verified, "created":"pipeline_created=1" in process.stdout,
                "stdout":process.stdout,
                "success":process.returncode==0 and loaded["verified"] and
                    result_ok and
                    (mode=="msl" or paths.get(mode,0)>0) and
                    not paths.get("failed") and not (mode=="msc" and paths.get("msl"))}
            results.append(row)
            (output/"results.json").write_text(json.dumps(results,indent=2)+"\n")
            print(name, "exit", row["exit"], "success", row["success"], "paths", row["compiler_paths"], flush=True)
    raise SystemExit(not all(r["success"] for r in results))

if __name__ == "__main__":
    main()
