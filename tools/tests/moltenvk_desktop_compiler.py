#!/usr/bin/env python3
"""CPU-only compiler regressions for the opt-in MoltenVK desktop cohort.

No Vulkan/Metal device is created. Successful MSL compilation does not prove
robust execution, buffer binding, pixels, or desktop presentation.
"""
import argparse
from pathlib import Path
import re
import subprocess


ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "tools/tests"


def run(command, log):
    result = subprocess.run(command, stdout=log, stderr=log, check=False)
    if result.returncode:
        raise RuntimeError(f"exit {result.returncode}: {command[0]}")


def check_geometry_output(name, metal):
    source = metal.read_text()
    if name == "flat-vertex":
        required = (
            r"payload\.vertices\[i\]\.in\.gl_Position\s*=\s*out\.gl_Position",
            r"vertexIndex\s*\*\s*drawInfo->vertexStrides\[30\]",
        )
    elif name == "flat-geometry":
        required = (r"in\.gl_Position\[i\]\s*=\s*out\.in\.gl_Position",)
    else:
        return
    for pattern in required:
        if not re.search(pattern, source):
            raise RuntimeError(f"{name}: missing generated transport: {pattern}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    compiler_input = parser.add_mutually_exclusive_group(required=True)
    compiler_input.add_argument("--source", type=Path,
                                help="private MoltenVK source with candidate applied")
    compiler_input.add_argument("--component", type=Path,
                                help="explicit built component with compiler snapshot")
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    probe = out / "compiler-probe"
    command = ["clang++", "-std=c++17", "-O0", "-arch", "arm64",
               "-DSPIRV_CROSS_NAMESPACE_OVERRIDE=MVK_spirv_cross"]
    if args.source:
        source = args.source.resolve() / "External/SPIRV-Cross"
        units = ("spirv_cross", "spirv_parser", "spirv_cross_parsed_ir",
                 "spirv_cfg", "spirv_glsl", "spirv_msl")
        command += ["-I", str(source)]
        command += [str(source / (unit + ".cpp")) for unit in units]
    else:
        compiler = args.component.resolve() / "compiler"
        command += ["-I", str(compiler / "include")]
    command += [str(FIXTURES / "mesh_uniform_array.cpp")]
    if args.component:
        command += [str(compiler / "libSPIRVCross.a")]
    command += ["-o", str(probe)]
    with (out / "compiler-build.log").open("w") as log:
        run(command, log)

    cases = [
        ("descriptor-compute", "msl_robust_descriptor_array.comp", []),
        ("descriptor-vertex-1", "mesh_uniform_array.vert", ["-DDESCRIPTOR_COUNT=1"]),
        ("descriptor-vertex-2", "mesh_uniform_array.vert", ["-DDESCRIPTOR_COUNT=2"]),
        ("flat-vertex", "geometry_position_flat.asm.vert", []),
        ("flat-geometry", "geometry_position_flat.asm.geom", []),
    ]
    for name in ("aggregate", "nested", "struct", "matrix", "matrix-column",
                 "atomic", "chain", "runtime-chain"):
        assembly = name.endswith("chain")
        filename = "msl_robust_" + (name if assembly else name.split("-")[0])
        filename += ".spvasm" if assembly else ".comp"
        cases.append((name, filename,
                      ["-DCOLUMN_MAJOR=1"] if name == "matrix-column" else []))

    failed = []
    for name, filename, flags in cases:
        spv, metal = out / (name + ".spv"), out / (name + ".metal")
        source = FIXTURES / filename
        assembly = ".asm." in filename or filename.endswith(".spvasm")
        try:
            with (out / (name + ".log")).open("w") as log:
                command = (["spirv-as", "--target-env", "vulkan1.0"] if assembly
                           else ["glslangValidator", "-V"]) + flags
                run(command + [str(source), "-o", str(spv)], log)
                run(["spirv-val", "--target-env", "vulkan1.0", str(spv)], log)
                run([str(probe), str(spv), str(metal), "--robust"], log)
                check_geometry_output(name, metal)
                run(["xcrun", "-sdk", "macosx", "metal", "-c", str(metal),
                     "-o", str(out / (name + ".air"))], log)
            print(f"{name}: PASS", flush=True)
        except (OSError, RuntimeError) as error:
            failed.append(name)
            print(f"{name}: FAIL: {error}", flush=True)
    print(f"{len(cases) - len(failed)} passed; {len(failed)} failed; GPU execution not run")
    return bool(failed)


if __name__ == "__main__":
    raise SystemExit(main())
