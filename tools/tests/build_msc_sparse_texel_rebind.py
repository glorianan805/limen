#!/usr/bin/env python3
"""Build ordinary and explicit-residency sparse texel rebind probes."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def sparse_shader(assembly, storage, status=True):
    opcode = "OpImageRead" if storage else "OpImageFetch"
    assert assembly.count("OpCapability SparseResidency") == 0
    for declaration in ("%uint = OpTypeInt 32 0", "%v4uint = OpTypeVector %uint 4",
                        "%bool = OpTypeBool", "%uint_0 = OpConstant %uint 0",
                        "%uint_1 = OpConstant %uint 1"):
        assert declaration in assembly, declaration
    assembly, count = re.subn(r"(?m)^(\s*OpCapability Shader)$",
                              r"\1\n               OpCapability SparseResidency", assembly)
    assert count == 1
    pattern = rf"(?m)^\s*(%\w+) = {opcode} %v4uint (.+)$"
    def replace(match):
        result, operands = match.groups()
        colour = (
            f" %limen_sparse_fetch = {opcode.replace('OpImage', 'OpImageSparse')} %limen_sparse_result {operands}\n"
            f" {result} = OpCompositeExtract %v4uint %limen_sparse_fetch 1")
        if not status:
            return colour
        return colour + (
            "\n %limen_residency_code = OpCompositeExtract %uint %limen_sparse_fetch 0\n"
            " %limen_resident_bool = OpImageSparseTexelsResident %bool %limen_residency_code\n"
            " %limen_resident_u32 = OpSelect %uint %limen_resident_bool %uint_1 %uint_0")
    assembly, count = re.subn(pattern, replace, assembly)
    assert count == 1, (opcode, count)
    if status:
        assembly, count = re.subn(r"(?m)^\s*OpStore %residency %uint_1$",
                                  " OpStore %residency %limen_resident_u32", assembly)
        assert count == 1
    assembly, count = re.subn(r"(?m)^(\s*%main = OpFunction .+)$",
                              "%limen_sparse_result = OpTypeStruct %uint %v4uint\n\\1", assembly)
    assert count == 1
    return assembly


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--loader", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    a = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    output, loader = a.output.resolve(), a.loader.resolve()
    output.mkdir(parents=True, exist_ok=False)
    source = root / "tools/tests/msc_sparse_texel_rebind.c"
    shader = root / "tools/tests/msc_sparse_texel_rebind.comp"
    results = []
    tools = {name: Path("/opt/homebrew/bin") / name
             for name in ("glslangValidator", "spirv-as", "spirv-dis", "spirv-val")}
    tools["clang"] = Path("/usr/bin/clang")

    def run(command):
        proc = subprocess.run([str(x) for x in command], text=True, capture_output=True)
        results.append({"command": [str(x) for x in command], "returncode": proc.returncode,
                        "stdout": proc.stdout, "stderr": proc.stderr})
        if proc.returncode:
            raise RuntimeError(f"{command}: {proc.stdout}\n{proc.stderr}")

    succeeded = False
    try:
        for rgba in (0, 1):
            for storage in (0, 1):
                tag = ("rgba32" if rgba else "r32") + ("-storage" if storage else "-uniform")
                ordinary = output / (tag + "-ordinary.spv")
                run([tools["glslangValidator"], "-V", "--target-env", "vulkan1.2",
                     "-DTEST_RGBA=" + str(rgba), "-DTEST_STORAGE=" + str(storage),
                     shader, "-o", ordinary])
                run([tools["spirv-val"], "--target-env", "vulkan1.2", ordinary])
                assembly = ordinary.with_suffix(".spvasm")
                run([tools["spirv-dis"], ordinary, "-o", assembly])
                sparse = output / (tag + "-status.spv")
                sparse_assembly = sparse.with_suffix(".input.spvasm")
                sparse_assembly.write_text(sparse_shader(assembly.read_text(), storage))
                run([tools["spirv-as"], "--target-env", "vulkan1.2", sparse_assembly, "-o", sparse])
                run([tools["spirv-val"], "--target-env", "vulkan1.2", sparse])
                disassembled = sparse.with_suffix(".spvasm")
                run([tools["spirv-dis"], sparse, "-o", disassembled])
                text = disassembled.read_text()
                assert text.count("OpCapability SparseResidency") == 1
                assert text.count("OpImageSparseTexelsResident") == 1
                assert text.count("OpImageSparseRead" if storage else "OpImageSparseFetch") == 1
                for variant in ("capability-only", "colour-only"):
                    if variant == "colour-only":
                        text = sparse_shader(assembly.read_text(), storage, status=False)
                    else:
                        text, count = re.subn(
                            r"(?m)^(\s*OpCapability Shader)$",
                            r"\1\n               OpCapability SparseResidency",
                            assembly.read_text())
                        assert count == 1
                    variant_asm = output / (tag + "-" + variant + ".spvasm")
                    variant_spv = variant_asm.with_suffix(".spv")
                    variant_asm.write_text(text)
                    run([tools["spirv-as"], "--target-env", "vulkan1.2", variant_asm, "-o", variant_spv])
                    run([tools["spirv-val"], "--target-env", "vulkan1.2", variant_spv])
                    assert text.count("OpCapability SparseResidency") == 1
                    assert "OpImageSparseTexelsResident" not in text
                    assert text.count("OpImageSparseRead" if storage else "OpImageSparseFetch") == int(variant == "colour-only")
        run([tools["clang"], "-O2", "-Wall", "-Wextra", "-Werror", "-I/opt/homebrew/include",
             source, "-L" + str(loader), "-lvulkan.1", "-Wl,-rpath," + str(loader),
             "-o", output / "msc-sparse-texel-rebind"])
        succeeded = True
    finally:
        files = [source, shader, Path(__file__).resolve(), loader / "libvulkan.1.dylib",
                 *sorted(output.glob("*.spv")), *sorted(output.glob("*.spvasm"))]
        binary = output / "msc-sparse-texel-rebind"
        if binary.exists():
            files.append(binary)
        manifest = {
            "success": succeeded, "commands": results,
            "sha256": {str(x): digest(x) for x in files},
            "tools": {name: {"path": str(path), "sha256": digest(path),
                            "version": subprocess.check_output([str(path), "--version"], text=True)}
                      for name, path in tools.items()},
            "feature_profile": ["robustBufferAccess", "sparseBinding", "sparseResidencyBuffer",
                                "sparseResidencyAliased", "shaderResourceResidency", "texelBufferAlignment"],
            "sparse_status_method": "OpImageSparseFetch/Read plus OpImageSparseTexelsResident; assembled from the validated ordinary shader",
            "runtime_execution": "not performed by builder"}
        (output / "build-inputs.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(json.dumps({"success": succeeded, "manifest": str(output / "build-inputs.json")}))
    return 0 if succeeded else 1


if __name__ == "__main__":
    raise SystemExit(main())
