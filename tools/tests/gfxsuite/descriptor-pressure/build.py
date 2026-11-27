#!/usr/bin/env python3
"""Compile only; bind generated source and its recipe to the resulting executable.
Generated-by: LLM
Assisted-by: LLM
"""
import argparse
import datetime
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import time

p = argparse.ArgumentParser(description=__doc__)
p.add_argument("--out", type=Path, required=True)
p.add_argument("--driver", type=Path, required=True)
p.add_argument("--headers", type=Path, required=True)
a = p.parse_args()
out, driver, headers = a.out.resolve(), a.driver.resolve(), a.headers.resolve()
source = out / "gfxsuite-descriptor-pressure.c"
source_receipt = out / "source-receipt.json"
binary = out / "descriptor-pressure"
generator = Path(__file__).with_name("generate.py")
loader = driver / "loader/lib/libvulkan.1.dylib"
def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()
for path in (source, source_receipt, generator, loader, headers / "vulkan/vulkan.h"):
    if not path.is_file():
        p.error(f"missing input: {path}")
receipt = json.loads(source_receipt.read_text())
base = Path(receipt["base"])
if (Path(receipt["output"]).resolve() != source or
        receipt["output_sha256"] != sha(source) or
        receipt["generator_sha256"] != sha(generator) or
        not base.is_file() or receipt["base_sha256"] != sha(base)):
    p.error("generated source/recipe receipt does not match current inputs")
compiler = shutil.which("cc")
if not compiler:
    p.error("cc is unavailable")
command = [compiler, "-arch", "arm64", "-O2", "-Wall", "-Wextra", "-Werror",
           "-Wno-missing-field-initializers", "-I" + str(headers), str(source),
           "-o", str(binary), "-L" + str(driver / "loader/lib"), "-lvulkan",
           "-Wl,-rpath," + str(driver / "loader/lib")]
inputs = {str(path): sha(path) for path in (source, source_receipt, generator, base, loader)}
start = time.monotonic()
process = subprocess.run(command, capture_output=True)
(out / "build.stdout").write_bytes(process.stdout)
(out / "build.stderr").write_bytes(process.stderr)
stable = all(sha(Path(path)) == digest for path, digest in inputs.items())
result = {"recorded_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
          "compiler_command": command, "compiler_exit": process.returncode,
          "seconds": time.monotonic() - start, "inputs_stable": stable,
          "source_sha256": inputs[str(source)], "source_receipt_sha256": inputs[str(source_receipt)],
          "generator_sha256": inputs[str(generator)], "base_sha256": inputs[str(base)],
          "loader_sha256": inputs[str(loader)], "input_hashes": inputs,
          "binary_path": str(binary),
          "binary_sha256": sha(binary) if process.returncode == 0 and binary.exists() else None,
          "compiler_version": subprocess.run([compiler, "--version"], capture_output=True, text=True).stdout,
          "gpu_execution": False}
(out / "build-receipt.json").write_text(json.dumps(result, indent=2) + "\n")
print(json.dumps({k: result[k] for k in ("compiler_exit", "seconds", "inputs_stable", "binary_sha256", "gpu_execution")}, indent=2))
raise SystemExit(0 if process.returncode == 0 and stable else 1)
