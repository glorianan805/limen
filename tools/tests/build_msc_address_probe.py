#!/usr/bin/env python3
import argparse
import hashlib
import json
import pathlib
import subprocess

def digest(p):
    return hashlib.sha256(p.read_bytes()).hexdigest()

def main():
    p = argparse.ArgumentParser()
    p.add_argument("--loader", type=pathlib.Path, required=True)
    p.add_argument("--output", type=pathlib.Path, required=True)
    a = p.parse_args()
    root = pathlib.Path(__file__).resolve().parents[2]
    output = a.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    loader = a.loader.resolve()
    source = root / "tools/tests/msc_buffer_address.c"
    shader = root / "tools/tests/msc_buffer_address.comp"
    commands = []
    for mode in (0, 1):
        spv = output / ("address-vmm.spv" if mode else "address-glsl450.spv")
        commands.append(["/opt/homebrew/bin/glslangValidator", "-V", "--target-env",
            "vulkan1.2", "-DMEMORY_MODEL=" + str(mode), str(shader), "-o", str(spv)])
        commands.append(["/opt/homebrew/bin/spirv-val", "--target-env", "vulkan1.2", str(spv)])
        commands.append(["/opt/homebrew/bin/spirv-dis", str(spv), "-o", str(spv.with_suffix(".spvasm"))])
    for stage in ("vert", "frag"):
        layer_shader = root / ("tools/tests/msc_shader_layer." + stage)
        spv = output / ("layer." + stage + ".spv")
        commands.append(["/opt/homebrew/bin/glslangValidator", "-V", "--target-env",
            "vulkan1.2", str(layer_shader), "-o", str(spv)])
        commands.append(["/opt/homebrew/bin/spirv-val", "--target-env", "vulkan1.2", str(spv)])
        commands.append(["/opt/homebrew/bin/spirv-dis", str(spv), "-o", str(spv.with_suffix(".spvasm"))])
    commands.append(["/usr/bin/clang", "-O2", "-Wall", "-Wextra", "-I/opt/homebrew/include",
        str(source), "-L" + str(loader), "-lvulkan.1", "-Wl,-rpath," + str(loader),
        "-o", str(output / "msc-buffer-address")])
    commands.append(["/usr/bin/clang", "-O2", "-Wall", "-Wextra", "-I/opt/homebrew/include",
        str(root / "tools/tests/msc_shader_layer.c"), "-L" + str(loader), "-lvulkan.1",
        "-Wl,-rpath," + str(loader), "-o", str(output / "msc-shader-layer")])
    results = []
    for command in commands:
        result = subprocess.run(command, capture_output=True, text=True)
        results.append({"command": command, "returncode": result.returncode,
            "stdout": result.stdout, "stderr": result.stderr})
        if result.returncode:
            print(result.stdout, result.stderr)
            break
    files = [source, shader, loader / "libvulkan.1.dylib"]
    files += [root / ("tools/tests/msc_shader_layer." + x) for x in ("vert", "frag", "c")]
    files.append(root / "tools/tests/kosmickrisp_geometry_shader.c")
    files += sorted(output.glob("*.spv"))
    for name in ("msc-buffer-address", "msc-shader-layer"):
        if (output / name).exists():
            files.append(output / name)
    manifest = {"commands": results, "sha256": {str(x): digest(x) for x in files},
        "compiler": subprocess.check_output(["/usr/bin/clang", "--version"], text=True),
        "glslang": subprocess.check_output(["/opt/homebrew/bin/glslangValidator", "--version"], text=True),
        "validation": subprocess.check_output(["/opt/homebrew/bin/spirv-val", "--version"], text=True),
        "runtime_execution": "not performed by builder",
        "feature_profile": "shaderInt64,bufferDeviceAddress; VMM arm adds vulkanMemoryModel,vulkanMemoryModelDeviceScope"}
    (output / "build-inputs.json").write_text(json.dumps(manifest, indent=2) + "\n")
    raise SystemExit(any(x["returncode"] for x in results))
if __name__ == "__main__":
    main()
