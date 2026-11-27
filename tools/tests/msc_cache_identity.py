#!/usr/bin/env python3
"""CPU-only controls of unchanged production MSC key builders and record storage.

Default prepares exact extracted functions and the compile recipe only. --execute
also builds a small Objective-C fixture against retained Mesa utility/NIR archives
and runs two fresh processes. It never creates a Metal/Vulkan device or loads the
converter. Device, converter and OS identities are synthetic input objects.
Assisted-by: LLM. SPDX-License-Identifier: MIT
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def function(text, name):
    pattern = rf"(?m)^static [^\n]+\n{re.escape(name)}\("
    matches = list(re.finditer(pattern, text))
    if len(matches) != 1:
        raise ValueError(f"expected one production function {name}")
    start = matches[0].start()
    end = text.index("\n}\n", matches[0].end()) + 3
    return text[start:end]


def declaration(text, name, keyword):
    marker = f"{keyword} {name} {{\n"
    if text.count(marker) != 1:
        raise ValueError(f"expected one production declaration {name}")
    start = text.index(marker)
    end = text.index("\n};\n", start) + 4
    return text[start:end]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("source", "composed", "build", "driver", "output"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--execute", action="store_true")
    p.add_argument("--reuse-binary", type=Path,
                   help="Reuse an unchanged fixture with matching recorded inputs")
    p.add_argument("--foundation-control", type=Path,
                   help="Summary from the Foundation-only incidental-framework control")
    a = p.parse_args()
    root = Path(__file__).resolve().parents[2]
    source, composed, build, driver, output = (
        getattr(a, name).resolve()
        for name in ("source", "composed", "build", "driver", "output"))
    output.mkdir(parents=True, exist_ok=False)
    kk = "src/kosmickrisp/vulkan/"
    paths = {name: composed / (kk + name) for name in (
        "kk_msc.m", "kk_shader.c", "kk_physical_device.c",
        "kk_descriptor_set_layout.c", "kk_msc_cache.h")}
    texts = {name: path.read_text() for name, path in paths.items()}
    support = (
        "src/compiler/nir/nir_serialize.c", "src/compiler/nir/nir.h",
        "src/compiler/shader_info.h", "src/util/disk_cache.c",
        "src/util/disk_cache_os.c", "src/util/disk_cache.h",
        "src/util/disk_cache_os.h")
    equivalence = {}
    for relative in support:
        full, retained = composed / relative, source / relative
        equivalence[relative] = dict(composed=sha(full), retained=sha(retained))
        if full.read_bytes() != retained.read_bytes():
            raise ValueError(f"retained library source differs: {relative}")
    fragments = []

    def add(label, origin, code):
        if code not in texts[origin]:
            raise ValueError(f"not an exact source slice: {label}")
        fragments.append(dict(name=label, source=str(paths[origin]),
                              first_line=texts[origin][:texts[origin].index(code)].count("\n") + 1,
                              sha256=hashlib.sha256(code.encode()).hexdigest(),
                              bytes=len(code.encode()), code=code))
        return code

    msc = texts["kk_msc.m"]
    interface = msc[msc.index("@interface KKMSCCache"):msc.index("@end", msc.index("@interface KKMSCCache")) + 4] + "\n"
    implementation = msc[msc.index("@implementation KKMSCCache"):msc.index("@end", msc.index("@implementation KKMSCCache")) + 4] + "\n"
    # Older composed sources intentionally remain runnable as the regression
    # control: their real cache code must fail the feature-profile cases below.
    blocks = []
    if "msc_compile_features(" in msc:
        blocks += [
            add("msc_compile_feature", "kk_msc.m", declaration(msc, "msc_compile_feature", "enum")),
            add("msc_compile_features", "kk_msc.m", function(msc, "msc_compile_features")),
        ]
    blocks += [
        add("KKMSCCache_interface", "kk_msc.m", interface),
        add("msc_key_string", "kk_msc.m", function(msc, "msc_key_string")),
        "#define NSProcessInfo TestProcessInfo\n",
        add("KKMSCCache_implementation", "kk_msc.m", implementation),
        "#undef NSProcessInfo\n",
        add("msc_cache_key", "kk_msc.m", function(msc, "msc_cache_key")),
        add("msc_cache_kind_key", "kk_msc.m", function(msc, "msc_cache_kind_key")),
    ]
    physical = add("kk_physical_device_init_pipeline_cache", "kk_physical_device.c",
                   function(texts["kk_physical_device.c"], "kk_physical_device_init_pipeline_cache"))
    lock = dict(line.split("=", 1) for line in (driver / "build.lock").read_text().splitlines()
                if "=" in line)
    compiler_identity = lock["msc_compiler_patches_sha256"]
    if not re.fullmatch(r"[0-9a-f]{64}", compiler_identity):
        raise ValueError("invalid build-lock MSC compiler identity")
    alternate = ("1" if compiler_identity[0] == "0" else "0") + compiler_identity[1:]
    blocks += [
        physical,
        "#undef LIMEN_KK_MSC_PATCH_SHA256\n",
        f"#define LIMEN_KK_MSC_PATCH_SHA256 {alternate}\n",
        "#define kk_physical_device_init_pipeline_cache identity_changed_translator\n",
        physical,
        "#undef kk_physical_device_init_pipeline_cache\n",
        "#undef LIMEN_KK_MSC_PATCH_SHA256\n",
        f"#define LIMEN_KK_MSC_PATCH_SHA256 {compiler_identity}\n",
    ]
    shader = texts["kk_shader.c"]
    for name in ("has_static_depth_stencil_state", "kk_pipeline_uses_internal_polygon_point"):
        blocks.append(add(name, "kk_shader.c", function(shader, name)))
    for structure in ("kk_vs_key", "kk_fs_key"):
        blocks.append(add(structure, "kk_shader.c", declaration(shader, structure, "struct")))
    for name in ("kk_populate_vs_key", "kk_populate_fs_key"):
        blocks.append(add(name, "kk_shader.c", function(shader, name)))
    blocks.append(add("kk_feature_key", "kk_shader.c", declaration(shader, "kk_feature_key", "enum")))
    for name in ("kk_make_feature_key", "kk_hash_graphics_state"):
        blocks.append(add(name, "kk_shader.c", function(shader, name)))
    layout = texts["kk_descriptor_set_layout.c"]
    begin = layout.index("   struct mesa_blake3 blake3_ctx;\n")
    end_marker = "   _mesa_blake3_final(&blake3_ctx, layout->vk.blake3);\n"
    end = layout.index(end_marker, begin) + len(end_marker)
    body = add("descriptor_layout_hash_block", "kk_descriptor_set_layout.c", layout[begin:end])
    blocks.append("static void\nidentity_hash_layout(struct kk_descriptor_set_layout *layout)\n{\n"
                  "   uint32_t num_bindings = layout->binding_count;\n" + body + "}\n")
    generated = output / "msc_cache_identity_functions.inc"
    generated.write_text("\n".join(blocks))
    (output / "kk_msc_cache.h").write_bytes(paths["kk_msc_cache.h"].read_bytes())
    entries = json.loads((build / "compile_commands.json").read_text())
    entry = next(x for x in entries if x["file"].endswith("/kk_shader.c"))
    flags, skip = [], False
    for arg in shlex.split(entry["command"])[1:]:
        if skip:
            skip = False
            continue
        if arg in ("-o", "-MF", "-MQ"):
            skip = True
            continue
        if arg in ("-MD", "-c") or arg.endswith("/kk_shader.c") or arg.startswith("-DLIMEN_KK_MSC_PATCH_SHA256="):
            continue
        flags.append(arg)
    test = root / "tools/tests/msc_cache_identity.m"
    binary = output / "msc-cache-identity"
    compile_command = ["clang", *flags, "-UNDEBUG", "-Wno-deprecated-declarations",
                       "-I" + str(output),
                       "-DLIMEN_KK_MSC_PATCH_SHA256=" + compiler_identity,
                       "-c", str(test), "-o", str(output / "identity.o")]
    libraries = [build / x for x in (
        "src/compiler/nir/libnir.a", "src/compiler/libcompiler.a",
        "src/util/libmesa_util.a", "src/util/libmesa_util_simd.a",
        "src/util/blake3/libblake3.a", "src/c11/impl/libmesa_util_c11.a")]
    link_command = ["c++", "-o", str(binary), str(output / "identity.o"),
                    *map(str, libraries), "-framework", "Foundation", "-lz", "-lm"]
    identity_paths = [
        Path(__file__).resolve(), test, generated, driver / "build.lock",
        driver / "lib/libvulkan_kosmickrisp.dylib", *paths.values(), *libraries]
    provenance = dict(scope="CPU actual key functions and bounded record storage",
                      production_code_changed=False,
                      source=str(source), composed=str(composed), build=str(build),
                      source_sha256={str(path): sha(path) for path in identity_paths},
                      support_source_equivalence=equivalence,
                      extracted_fragments=[{k: v for k, v in part.items() if k != "code"}
                                           for part in fragments],
                      synthetic_inputs=["device UUID", "driver build UUID", "converter SHA256",
                                        "OS version", "Metal architecture",
                                        "customBorderColors", "samplerFilterMinmax"],
                      compiler_patch_identity=compiler_identity,
                      changed_translator_control=alternate,
                      compile=compile_command, link=link_command,
                      framework_linkage=["Foundation"], gpu_submissions=0, converter_calls=0,
                      pixel_output_verified=False, metal_archive_verified=False,
                      full_game_eviction_verified=False)
    (output / "inputs.json").write_text(json.dumps(provenance, indent=2) + "\n")
    if not a.execute:
        print(json.dumps(dict(prepared=True, output=str(output), fragments=len(fragments),
                              compile=compile_command, link=link_command), indent=2))
        return 0
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_"))}
    if not a.foundation_control:
        raise ValueError("--execute requires --foundation-control")
    control_path = a.foundation_control.resolve()
    control = json.loads(control_path.read_text())
    control_inputs_path = control_path.parent / "inputs.json"
    control_inputs = json.loads(control_inputs_path.read_text())
    if not control.get("passed") or control.get("gpu_converter_undefined_symbols"):
        raise ValueError("Foundation-only control did not pass")
    if (sha(control_inputs_path) != control["inputs_sha256"] or
            sha(Path(control_inputs["source"])) != control_inputs["source_sha256"] or
            Path(control_inputs["source"]) != root / "tools/tests/msc_cache_identity_foundation.m" or
            sha(control_path.parent / "foundation-control") != control["binary_sha256"]):
        raise ValueError("Foundation-only control inputs changed")
    allowed_system_metal = {
        line.split("]: ", 1)[1]
        for line in control["system_metal_framework_loads"]
        if line.endswith(" /System/Library/Frameworks/Metal.framework/Versions/A/Metal")
    }
    provenance["foundation_control"] = dict(path=str(control_path), sha256=sha(control_path),
                                            allowed_system_metal=sorted(allowed_system_metal))
    if a.reuse_binary:
        binary = a.reuse_binary.resolve()
        previous = json.loads((binary.parent / "inputs.json").read_text())
        # The Python guard may change; all code, archives, driver identity and
        # exact generated production fragments that built the binary must match.
        for path, digest in provenance["source_sha256"].items():
            if path == str(Path(__file__).resolve()):
                continue
            previous_path = str(binary.parent / generated.name) if path == str(generated) else path
            if previous["source_sha256"].get(previous_path) != digest:
                raise ValueError(f"reused binary input differs: {path}")
        provenance["reused_binary"] = dict(path=str(binary), sha256=sha(binary),
                                           original_inputs_sha256=sha(binary.parent / "inputs.json"))
        (output / "build.log").write_text("No compile/link: reused unchanged recorded CPU fixture.\n")
    else:
        with (output / "build.log").open("w") as log:
            for command in (compile_command, link_command):
                subprocess.run(command, cwd=build, env=env, stdout=log,
                               stderr=subprocess.STDOUT, check=True, timeout=60)
    (output / "inputs.json").write_text(json.dumps(provenance, indent=2) + "\n")
    linkage = subprocess.run(["otool", "-L", str(binary)], text=True, capture_output=True, check=True)
    (output / "linkage.txt").write_text(linkage.stdout)
    forbidden = ("Metal.framework", "Vulkan", "vulkan", "metalirconverter", "kosmickrisp")
    if any(word in line for line in linkage.stdout.splitlines()[1:] for word in forbidden):
        raise ValueError("CPU fixture unexpectedly links a GPU/converter library")
    symbols = subprocess.run(["nm", "-u", str(binary)], text=True, capture_output=True, check=True)
    (output / "undefined-symbols.txt").write_text(symbols.stdout)
    gpu_api_symbols = [line for line in symbols.stdout.splitlines()
                       if any(token in line for token in
                              ("_MTL", "_vk", "_IRCompiler", "_IRObject", "_IRMetal"))]
    if gpu_api_symbols:
        raise ValueError(f"CPU fixture has GPU/converter entrypoints: {gpu_api_symbols}")
    results = []
    run_env = dict(env, DYLD_PRINT_LIBRARIES="1")
    for phase in ("prime", "verify"):
        command = [str(binary), str(output / "records"), phase]
        result = subprocess.run(command, env=run_env, capture_output=True,
                                text=True, timeout=60)
        (output / (phase + ".stdout")).write_text(result.stdout)
        (output / (phase + ".stderr")).write_text(result.stderr)
        rows = [json.loads(line) for line in result.stdout.splitlines() if line.startswith("{")]
        summary = next((row for row in rows if row.get("kind") == "summary"), None)
        # Foundation loads this system image even in the independent NSCache-only
        # control. Permit that exact observed image, never an arbitrary Metal,
        # Vulkan, converter or driver path. Direct Metal linkage remains rejected.
        loaded = [line for line in result.stderr.splitlines() if line.startswith("dyld[")]
        incidental_metal = [line for line in loaded
                            if line.split("]: ", 1)[1] in allowed_system_metal]
        forbidden_loaded = [line for line in loaded
                            if any(word in line for word in forbidden) and
                            line not in incidental_metal]
        row = dict(phase=phase, command=command, exit=result.returncode, summary=summary,
                   incidental_system_metal=incidental_metal, gpu_api_symbols=gpu_api_symbols,
                   forbidden_loaded_libraries=forbidden_loaded,
                   passed=result.returncode == 0 and summary is not None and summary.get("passed")
                   and not forbidden_loaded)
        results.append(row)
        (output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
        if not row["passed"]:
            raise RuntimeError(f"CPU identity control failed: {row}")
    for path, expected in provenance["source_sha256"].items():
        if sha(Path(path)) != expected:
            raise ValueError(f"input changed during controls: {path}")
    summary = dict(passed=True, processes=results, binary_sha256=sha(binary),
                   production_code_changed=False, gpu_submissions=0, converter_calls=0,
                   pixel_output_verified=False, metal_archive_verified=False,
                   full_game_eviction_verified=False,
                   foundation_control_sha256=sha(control_path))
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
