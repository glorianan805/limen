#!/usr/bin/env python3
"""Build/run the actual-header MSC vertex recording CPU control.

Uses retained Mesa headers/static libraries. Never creates a Vulkan/Metal
device, calls the converter, rebuilds Mesa, or measures recording time.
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

PREIMAGE_SHA256 = "b121e0ad16d0844e5ee45d7b82d6b83595904c4298911ae46bd0e7b6df5e2c2f"
TARGET = "src/kosmickrisp/vulkan/kk_msc_vertex.h"


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def apply_one_file_patch(before, patch):
    """Strictly verify context/deletions while applying this one-file patch."""
    marker = "--- a/" + TARGET + "\n+++ b/" + TARGET + "\n"
    if patch.count(marker) != 1 or patch.count("\n--- a/") != 1:
        raise ValueError("expected exactly the owned vertex header patch")
    lines = patch.split(marker, 1)[1].splitlines(keepends=True)
    original = before.splitlines(keepends=True)
    out, cursor, pos = [], 0, 0
    while pos < len(lines):
        match = re.fullmatch(r"@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@[^\n]*\n",
                             lines[pos])
        if not match:
            raise ValueError(f"unexpected patch line: {lines[pos]!r}")
        old_line = int(match.group(1)) - 1
        old_count, new_count = int(match.group(2) or 1), int(match.group(4) or 1)
        if old_line < cursor:
            raise ValueError("overlapping patch hunks")
        out += original[cursor:old_line]
        cursor, pos = old_line, pos + 1
        consumed = produced = 0
        while pos < len(lines) and not lines[pos].startswith("@@ "):
            line = lines[pos]
            if not line or line[0] not in " +-":
                raise ValueError("unsupported patch body")
            if line[0] in " -":
                if cursor >= len(original) or line[1:] != original[cursor]:
                    raise ValueError(f"patch preimage mismatch at {cursor + 1}")
                cursor += 1
                consumed += 1
            if line[0] in " +":
                out.append(line[1:])
                produced += 1
            pos += 1
        if (consumed, produced) != (old_count, new_count):
            raise ValueError("hunk lengths disagree")
    out += original[cursor:]
    return "".join(out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--build", type=Path, required=True)
    parser.add_argument("--preimage", type=Path, required=True)
    parser.add_argument("--header", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--prepare-only", action="store_true")
    parser.add_argument("--run-prepared", action="store_true")
    args = parser.parse_args()
    if args.prepare_only and args.run_prepared:
        parser.error("choose one preparation mode")
    root = Path(__file__).resolve().parents[2]
    source, build = args.source.resolve(), args.build.resolve()
    preimage, header = args.preimage.resolve(), args.header.resolve()
    output = args.output.resolve()
    test = root / "tools/tests/msc_vertex_recording_state.c"
    patch = root / "patches/kosmickrisp/0123-msc-retain-vertex-layout-metadata.patch"
    if sha(preimage) != PREIMAGE_SHA256:
        raise ValueError("preimage is not the reviewed retained production header")
    before, after = preimage.read_text(), header.read_text()
    if (source / TARGET).read_text() != before:
        raise ValueError("retained build source header differs from preimage")
    if apply_one_file_patch(before, patch.read_text()) != after:
        raise ValueError("edited header differs from production successor patch")
    # Channel conversion is outside this change; retain its exact source body.
    conversion = lambda text: text.split("static nir_def *\nmsc_vertex_convert", 1)[1].split(
        "\nstatic bool\nmsc_lower_vertex_input", 1)[0]
    if conversion(before) != conversion(after):
        raise ValueError("unowned channel conversion changed")
    element_selection = lambda text: text.split("nir_def *divisor =", 1)[1].split(
        "nir_def *offset =", 1)[0]
    if element_selection(before) != element_selection(after):
        raise ValueError("divisor/base-instance/vertex selection changed")
    prefix = before.split("\nstatic nir_def *\nmsc_vertex_load_metadata", 1)[0]
    if not prefix.endswith("}\n"):
        raise ValueError("unexpected preimage CPU boundary")
    release_source = source / "src/kosmickrisp/vulkan/kk_msc.m"
    release = release_source.read_text().split(
        "\nvoid\nkk_msc_release_cmd(struct kk_cmd_buffer *cmd)\n", 1)[1].split(
        "\nstatic uint64_t\nmsc_dynamic_table", 1)[0]
    release = "static void\nkk_msc_release_cmd(struct kk_cmd_buffer *cmd)\n" + release
    generated = {
        "msc_vertex_recording_current.h": after,
        "msc_vertex_recording_preimage_cpu.h": prefix + "\n#endif\n",
        "msc_vertex_recording_release.h": release,
        "fixture.c": test.read_text(),
        "runner.py": Path(__file__).read_text(),
    }
    if args.run_prepared:
        if not output.is_dir():
            raise ValueError("prepared output directory is absent")
        for name, content in generated.items():
            if (output / name).read_text() != content:
                raise ValueError(f"prepared header changed: {name}")
    else:
        output.mkdir(parents=True, exist_ok=False)
        for name, content in generated.items():
            (output / name).write_text(content)

    entries = json.loads((build / "compile_commands.json").read_text())
    entry = next(x for x in entries if x["file"].endswith("/kk_shader.c"))
    compile_args, skip = [], False
    for arg in shlex.split(entry["command"]):
        if skip:
            skip = False
            continue
        if arg in ("-o", "-MF", "-MQ"):
            skip = True
            continue
        if arg in ("-MD", "-c") or arg.endswith("/kk_shader.c"):
            continue
        compile_args.append(arg)
    compile_args += ["-I" + str(output), "-UNDEBUG", "-c", str(output / "fixture.c"),
                     "-o", str(output / "test.o")]
    libs = [build / path for path in (
        "src/vulkan/util/libvulkan_util.a",
        "src/compiler/nir/libnir.a", "src/compiler/libcompiler.a",
        "src/util/libmesa_util.a", "src/util/libmesa_util_simd.a",
        "src/util/blake3/libblake3.a", "src/c11/impl/libmesa_util_c11.a")]
    binary = output / "msc-vertex-recording-state"
    link_args = ["c++", "-o", str(binary), str(output / "test.o"),
                 *map(str, libs), "-lz", "-lm"]
    identity_paths = [Path(__file__).resolve(), test, preimage, header, patch,
                      release_source, build / "compile_commands.json",
                      source / "src/kosmickrisp/vulkan/kk_msc.h",
                      source / "src/kosmickrisp/vulkan/kk_bo.h",
                      source / "src/kosmickrisp/vulkan/kk_private.h",
                      source / "src/vulkan/runtime/vk_graphics_state.h",
                      source / "src/util/macros.h", *libs]
    inputs = dict(scope="CPU snapshot state, actual production NIR construction",
                  compile=compile_args, link=link_args, build_directory=str(build),
                  preimage_matches_retained_source=True,
                  successor_matches_patch=True, channel_conversion_unchanged=True,
                  draw_element_selection_unchanged=True,
                  source_sha256={str(path): sha(path) for path in identity_paths},
                  generated_sha256={name: sha(output / name) for name in generated},
                  gpu_submissions=0, converter_calls=0,
                  timing_claim="none",
                  fixture_heap_bytes=4096 * 24,
                  mocks=["device/command storage", "pool upload storage",
                         "allocation failure injection", "unrelated address release callback"],
                  real=["vertex helper", "NIR lowering", "descriptor types", "format tables",
                        "VMA", "dynarray", "command descriptor release function"])
    identity = output / "inputs.json"
    if args.run_prepared and json.loads(identity.read_text()) != inputs:
        raise ValueError("prepared source/build identity changed; prepare a fresh output")
    identity.write_text(json.dumps(inputs, indent=2) + "\n")
    if args.prepare_only:
        print(json.dumps(dict(status="prepared", output=str(output),
                              compile=compile_args, link=link_args,
                              production_sha256=sha(header),
                              preimage_sha256=sha(preimage), patch_sha256=sha(patch)),
                         indent=2))
        return
    with (output / "build.log").open("w") as log:
        for command in (compile_args, link_args):
            subprocess.run(command, cwd=build, stdout=log, stderr=subprocess.STDOUT,
                           check=True, timeout=60)
    env = os.environ.copy()
    env.pop("DYLD_LIBRARY_PATH", None)
    env.pop("DYLD_FALLBACK_LIBRARY_PATH", None)
    env["DYLD_PRINT_LIBRARIES"] = "1"
    result = subprocess.run([str(binary)], env=env, text=True, capture_output=True, timeout=30)
    (output / "stdout.log").write_text(result.stdout)
    (output / "stderr.log").write_text(result.stderr)
    match = re.search(r"PASS cases=(\d+) checks=(\d+) gpu_submissions=0 converter_calls=0 timing_claim=none",
                      result.stdout)
    loaded = [line for line in result.stderr.splitlines() if line.startswith("dyld[")]
    unexpected = [line for line in loaded if any(name in line.lower() for name in
                  ("libvulkan", "libmetalirconverter", "/metal.framework/", "/foundation.framework/"))]
    summary = dict(passed=result.returncode == 0 and bool(match) and bool(loaded) and not unexpected,
                   exit_code=result.returncode,
                   cases=int(match.group(1)) if match else 0,
                   checks=int(match.group(2)) if match else 0,
                   gpu_submissions=0, converter_calls=0, timing_claim="none",
                   binary_sha256=sha(binary),
                   production_sha256=sha(header), preimage_sha256=sha(preimage),
                   patch_sha256=sha(patch),
                   dyld_trace_captured=bool(loaded), loaded_libraries=loaded,
                   unexpected_gpu_libraries=unexpected,
                   stdout=result.stdout, stderr=result.stderr)
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))
    if not summary["passed"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
