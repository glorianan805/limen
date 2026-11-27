#!/usr/bin/env python3
"""Record the Foundation-only control required by msc_cache_identity.py.

Assisted-by: LLM. SPDX-License-Identifier: MIT
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    source = Path(__file__).with_suffix(".m").resolve()
    binary = output / "foundation-control"
    command = ["clang", "-std=c11", "-Wall", "-Wextra", "-Werror", str(source),
               "-framework", "Foundation", "-o", str(binary)]
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_"))}
    inputs = dict(scope="Foundation-only CPU cache object, no Metal import or GPU/converter API",
                  source=str(source), source_sha256=sha(source), compile=command,
                  runner_sha256=sha(Path(__file__)),
                  gpu_submissions=0, converter_calls=0)
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    with (output / "build.log").open("w") as log:
        subprocess.run(command, env=env, stdout=log, stderr=subprocess.STDOUT,
                       check=True, timeout=30)
    result = subprocess.run([str(binary)], env=dict(env, DYLD_PRINT_LIBRARIES="1"),
                            capture_output=True, text=True, timeout=30)
    (output / "stdout").write_text(result.stdout)
    (output / "stderr").write_text(result.stderr)
    linkage = subprocess.run(["otool", "-L", str(binary)], capture_output=True,
                             text=True, check=True).stdout
    symbols = subprocess.run(["nm", "-u", str(binary)], capture_output=True,
                             text=True, check=True).stdout
    (output / "linkage.txt").write_text(linkage)
    (output / "undefined-symbols.txt").write_text(symbols)
    metal = [line for line in result.stderr.splitlines()
             if line.startswith("dyld[") and "Metal.framework/" in line]
    api = [line for line in symbols.splitlines()
           if any(token in line for token in ("_MTL", "_vk", "_IRCompiler", "_IRObject", "_IRMetal"))]
    forbidden = ("Metal.framework", "Vulkan", "vulkan", "metalirconverter", "kosmickrisp")
    bad_linkage = [line for line in linkage.splitlines()[1:] if any(x in line for x in forbidden)]
    summary = dict(passed=result.returncode == 0 and
                   result.stdout == "MSC_CACHE_IDENTITY_FOUNDATION_ONLY_OK\n" and
                   not api and not bad_linkage,
                   exit=result.returncode, binary_sha256=sha(binary),
                   system_metal_framework_loads=metal, gpu_converter_undefined_symbols=api,
                   forbidden_direct_linkage=bad_linkage, gpu_submissions=0, converter_calls=0,
                   inputs_sha256=sha(output / "inputs.json"))
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))
    return int(not summary["passed"])


if __name__ == "__main__":
    raise SystemExit(main())
