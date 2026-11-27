#!/usr/bin/env python3
"""Build the native vertex output fixture with source and shader provenance."""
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
    loader, output = args.loader.resolve(), args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    source = root / "tools/tests/msc_vertex_robustness.c"
    shader = root / "tools/tests/msc_vertex_robustness.vert"
    signed = root / "tools/tests/msc_vertex_signed16.vert"
    fragment = root / "tools/tests/msc_vertex_robustness.frag"
    partial = root / "tools/tests/msc_vertex_partial_position.vert"
    commands = []
    for name, path, flags in (("active.vert", shader, []), ("no-input.vert", shader, ["-DNO_INPUT=1"]),
                              ("signed16.vert", signed, []), ("color.frag", fragment, []),
                              ("partial-position.vert", partial, []),
                              ("negative-depth.vert", partial, ["-DNEGATIVE_DEPTH=1"])):
        spv = output / (name + ".spv")
        commands.append(["/opt/homebrew/bin/glslangValidator", "-V", "--target-env", "vulkan1.2",
                         *flags, str(path), "-o", str(spv)])
        commands.append(["/opt/homebrew/bin/spirv-val", "--target-env", "vulkan1.2", str(spv)])
    commands.append(["/usr/bin/clang", "-O2", "-Wall", "-Wextra", "-I/opt/homebrew/include",
                     str(source), "-L" + str(loader), "-lvulkan.1", "-Wl,-rpath," + str(loader),
                     "-o", str(output / "msc-vertex-robustness")])
    clip_source = root / "tools/tests/msc_depth_clip_control.c"
    oracle = output / "msc_vertex_oracle.inc"
    oracle_text = source.read_text()
    anchor = "int main(int argc,char **argv) {"
    if oracle_text.count(anchor) != 1:
        raise ValueError("vertex oracle entry point changed")
    oracle.write_text(oracle_text.replace(anchor, "static int vertex_oracle_main(int argc,char **argv) {"))
    commands.append(["/usr/bin/clang", "-O2", "-Wall", "-Wextra", "-I/opt/homebrew/include",
                     "-I" + str(output), "-I" + str(root / "tools/tests"),
                     str(clip_source), "-L" + str(loader), "-lvulkan.1", "-Wl,-rpath," + str(loader),
                     "-o", str(output / "msc-depth-clip-control")])
    records = []
    for command in commands:
        proc = subprocess.run(command, text=True, capture_output=True)
        records.append({"command": command, "exit": proc.returncode,
                        "stdout": proc.stdout, "stderr": proc.stderr})
        if proc.returncode:
            break
    files = [Path(__file__).resolve(), source, shader, signed, fragment, partial, clip_source, oracle,
             root / "tools/tests/kosmickrisp_geometry_shader.c", loader / "libvulkan.1.dylib",
             *sorted(output.glob("*.spv"))]
    binary = output / "msc-vertex-robustness"
    if binary.exists():
        files.append(binary)
    if (output / "msc-depth-clip-control").exists():
        files.append(output / "msc-depth-clip-control")
    result = {"success": all(row["exit"] == 0 for row in records) and len(records) == len(commands),
              "commands": records,
              "sha256": {str(path): hashlib.sha256(path.read_bytes()).hexdigest() for path in files},
              "clang": subprocess.check_output(["/usr/bin/clang", "--version"], text=True),
              "glslang": subprocess.check_output(["/opt/homebrew/bin/glslangValidator", "--version"], text=True),
              "spirv_val": subprocess.check_output(["/opt/homebrew/bin/spirv-val", "--version"], text=True)}
    (output / "build-manifest.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps({"success": result["success"], "output": str(output)}))
    if not result["success"]:
        print(records[-1]["stdout"], records[-1]["stderr"])
    return 0 if result["success"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
