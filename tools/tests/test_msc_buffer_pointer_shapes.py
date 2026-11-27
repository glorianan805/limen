#!/usr/bin/env python3
"""Compile and run the adapter's CPU-only NIR regressions against a pinned Mesa build."""
import argparse
import hashlib
import json
from pathlib import Path
import shlex
import subprocess

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def main():
    p = argparse.ArgumentParser()
    p.add_argument("--build", type=Path, required=True)
    p.add_argument("--source", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    build, source, out = a.build.resolve(), a.source.resolve(), a.output.resolve()
    root = Path(__file__).resolve().parents[2]
    test = root / "tools/tests/msc_buffer_pointer_shapes.c"
    helper = source / "src/kosmickrisp/vulkan/kk_msc_buffer_pointers.h"
    out.mkdir(parents=True, exist_ok=False)
    entries = json.loads((build / "compile_commands.json").read_text())
    entry = next(x for x in entries if x["file"].endswith("/spirv2dxil.c"))
    args = shlex.split(entry["command"])
    compile_args, skip = [], False
    for arg in args:
        if skip:
            skip = False
            continue
        if arg in ("-o", "-MF", "-MQ"):
            skip = True
            continue
        if arg in ("-MD", "-c") or arg.endswith("/spirv2dxil.c"):
            continue
        compile_args.append(arg)
    compile_args += ["-I" + str(helper.parent), "-c", str(test), "-o", str(out / "test.o")]
    libs = [build / x for x in (
        "src/compiler/nir/libnir.a", "src/compiler/libcompiler.a",
        "src/util/libmesa_util.a", "src/util/libmesa_util_simd.a",
        "src/util/blake3/libblake3.a", "src/c11/impl/libmesa_util_c11.a")]
    binary = out / "msc-buffer-pointer-shapes"
    link_args = ["c++", "-o", str(binary), str(out / "test.o")] + list(map(str, libs)) + ["-lz", "-lm"]
    inputs = {
        "kind": "CPU NIR semantics and clone-preservation checks",
        "compile": compile_args, "link": link_args, "build_directory": str(build),
        "source_sha256": {str(x): sha(x) for x in (test, helper, *libs)},
        "gpu_submissions": 0, "converter_calls": 0, "output_verified": False,
    }
    (out / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    with (out / "build.log").open("w") as log:
        for command in (compile_args, link_args):
            subprocess.run(command, cwd=build, stdout=log, stderr=subprocess.STDOUT, check=True)
    with (out / "stdout").open("w") as so, (out / "stderr").open("w") as se:
        result = subprocess.run([str(binary)], stdout=so, stderr=se, timeout=60)
    text = (out / "stdout").read_text()
    rows = [json.loads(line) for line in text.splitlines() if line.startswith("{")]
    summary = {"exit": result.returncode, "binary_sha256": sha(binary),
               "summary": rows[-1] if rows else None,
               "gpu_submissions": 0, "converter_calls": 0, "output_verified": False}
    (out / "results.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))
    return int(result.returncode != 0 or not rows)

if __name__ == "__main__":
    raise SystemExit(main())
