#!/usr/bin/env python3
"""Check the actual vertex clamp helper against a 128-bit interval oracle."""
import argparse
import hashlib
import json
from pathlib import Path
import shlex
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("build", "source", "draw", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    build, source, draw, output = [getattr(args, name).resolve()
                                    for name in ("build", "source", "draw", "output")]
    output.mkdir(parents=True, exist_ok=False)
    root = Path(__file__).resolve().parents[2]
    test = root / "tools/tests/msc_vertex_clamp.c"
    contents = draw.read_text()
    start = contents.index("static inline uint32_t\nkk_calculate_vbo_clamp(")
    extracted = contents[start:contents.index("\n}\n", start) + 3]
    under_test = output / "vertex-clamp-under-test.h"
    under_test.write_text(extracted)
    commands = json.loads((build / "compile_commands.json").read_text())
    original = next(c for c in commands if c["file"].endswith("/nir_to_dxil.c"))
    words = shlex.split(original["command"])
    command = [words[0], "-I" + str(output), "-I/opt/homebrew/include",
               "-I" + str(build / "src/util/format")]
    skip = False
    for word in words[1:]:
        if skip:
            skip = False
            continue
        if word in ("-o", "-MQ", "-MF"):
            skip = True
            continue
        if word in ("-MD", "-c") or word == original["file"]:
            continue
        command.append(word.replace("../source", str(source)))
    obj, binary = output / "probe.o", output / "vertex-clamp"
    command += ["-o", str(obj), "-c", str(test)]
    archives = [build / path for path in (
        "src/util/libmesa_util.a", "src/util/libmesa_util_simd.a",
        "src/util/blake3/libblake3.a", "src/c11/impl/libmesa_util_c11.a")]
    link = ["clang++", "-arch", "arm64", "-o", str(binary), str(obj),
            *map(str, archives), "-lz", "-lm", "-lcompression"]
    records = []
    success = False
    try:
        for cmd in (command, link, [str(binary)]):
            proc = subprocess.run(cmd, cwd=build, text=True, capture_output=True, timeout=60)
            records.append({"command": cmd, "cwd": str(build), "exit": proc.returncode,
                            "stdout": proc.stdout, "stderr": proc.stderr})
            (output / "commands.json").write_text(json.dumps(records, indent=2) + "\n")
            if proc.returncode:
                raise RuntimeError(proc.stdout + "\n" + proc.stderr)
        result = json.loads(records[-1]["stdout"])
        success = result == {"cases": 19, "checks": 247, "failures": 0}
        (output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        print(json.dumps(result))
    finally:
        paths = [Path(__file__).resolve(), test, draw, under_test, *archives,
                 source / "src/util/format/u_format.yaml",
                 source / "src/kosmickrisp/vulkan/kk_nir_lower_vbo.c"]
        if binary.exists():
            paths.append(binary)
        (output / "inputs.json").write_text(json.dumps({
            "success": success,
            "sha256": {str(path): hashlib.sha256(path.read_bytes()).hexdigest() for path in paths},
            "method": "Exact helper source; independent 128-bit byte-extent oracle and inclusive unsigned-index consumer",
            "gpu_submissions": 0, "output_verified": False}, indent=2) + "\n")
    return 0 if success else 1


if __name__ == "__main__":
    raise SystemExit(main())
