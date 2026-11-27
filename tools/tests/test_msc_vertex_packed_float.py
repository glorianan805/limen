#!/usr/bin/env python3
"""Compile the actual packed-float metadata/decoder and run its CPU oracle."""
import argparse
import hashlib
import json
from pathlib import Path
import shlex
import subprocess


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def function(text, marker):
    start = text.index(marker)
    return text[start:text.index("\n}\n", start) + 3]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("build", "source", "header", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    build, source, header, output = [getattr(args, name).resolve()
                                      for name in ("build", "source", "header", "output")]
    output.mkdir(parents=True, exist_ok=False)
    root = Path(__file__).resolve().parents[2]
    test = root / "tools/tests/msc_vertex_packed_float.c"
    text = header.read_text()
    extracted = (text[text.index("enum msc_vertex_kind {"):text.index("struct msc_vertex_snapshot {")] +
                 function(text, "static bool\nmsc_vertex_format_channels(") +
                 function(text, "static nir_def *\nmsc_vertex_convert("))
    under_test = output / "vertex-format-under-test.h"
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
    obj, binary = output / "probe.o", output / "packed-float"
    command += ["-o", str(obj), "-c", str(test)]
    archives = [build / path for path in (
        "src/vulkan/util/libvulkan_util.a", "src/compiler/nir/libnir.a",
        "src/compiler/libcompiler.a", "src/util/libmesa_util.a",
        "src/util/libmesa_util_simd.a", "src/util/blake3/libblake3.a",
        "src/c11/impl/libmesa_util_c11.a")]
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
        assert result["patterns"] == 5120 and result["nir_decodes"] == 10240
        success = True
        (output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        print(json.dumps(result))
    finally:
        paths = [Path(__file__).resolve(), test, header, under_test, *archives,
                 source / "src/util/format_r11g11b10f.h",
                 source / "src/util/format/u_format.yaml",
                 source / "src/vulkan/util/vk_format.c"]
        if binary.exists():
            paths.append(binary)
        (output / "inputs.json").write_text(json.dumps({
            "success": success, "sha256": {str(path): digest(path) for path in paths},
            "method": "Exact source sections; actual NIR constant folding versus independent Mesa packed-float unpacker",
            "gpu_submissions": 0, "output_verified": False}, indent=2) + "\n")


if __name__ == "__main__":
    main()
