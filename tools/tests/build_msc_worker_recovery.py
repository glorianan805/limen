#!/usr/bin/env python3
"""Build the same-process MSC failure/recovery GPU fixture."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--loader", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    output, loader = args.output.resolve(), args.loader.resolve()
    output.mkdir(parents=True, exist_ok=False)
    source = root / "tools/tests/msc_worker_recovery.c"
    shader = source.with_suffix(".comp")
    binary = output / "msc-worker-recovery"
    spirv = output / "worker-recovery.spv"
    commands = [
        ["/opt/homebrew/bin/glslangValidator", "-V", "--target-env", "vulkan1.2", str(shader), "-o", str(spirv)],
        ["/opt/homebrew/bin/spirv-val", "--target-env", "vulkan1.2", str(spirv)],
        ["/usr/bin/clang", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-I/opt/homebrew/include",
         str(source), "-L" + str(loader), "-lvulkan.1", "-Wl,-rpath," + str(loader), "-o", str(binary)],
    ]
    results = []
    for command in commands:
        run = subprocess.run(command, capture_output=True, text=True, timeout=60)
        results.append({"command": command, "returncode": run.returncode,
                        "stdout": run.stdout, "stderr": run.stderr})
        if run.returncode:
            (output / "build-failed.json").write_text(json.dumps(results, indent=2) + "\n")
            raise RuntimeError(run.stderr)
    report = {"success": True, "commands": results, "gpu_work": False,
              "sha256": {str(p): hashlib.sha256(p.read_bytes()).hexdigest()
                         for p in (source, shader, Path(__file__), binary, spirv, loader / "libvulkan.1.dylib")}}
    (output / "build-inputs.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({"success": True, "output": str(output)}))


if __name__ == "__main__":
    main()
