#!/usr/bin/env python3
"""Build a small CPU-only red/green test of the production MSC key serializer.

Uses retained Mesa archives and compiles only one serializer translation unit and
the test fixture. No Vulkan/Metal device or converter is created.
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


def extract(text, name):
    match = list(re.finditer(r"(?m)^static [^\n]+\n" + name + r"\(", text))
    if len(match) != 1:
        raise ValueError("expected one production function " + name)
    start = match[0].start()
    end = text.index("\n}\n", match[0].end()) + 3
    return text[start:end]


def flags_for(build, ending):
    entries = json.loads((build / "compile_commands.json").read_text())
    entry = next(x for x in entries if x["file"].endswith(ending))
    flags, skip = [], False
    for arg in shlex.split(entry["command"])[1:]:
        if skip:
            skip = False
            continue
        if arg in ("-o", "-MF", "-MQ"):
            skip = True
            continue
        if arg in ("-MD", "-c") or arg.endswith(ending):
            continue
        flags.append(arg)
    return flags


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("source", "retained-source", "build", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--patch", type=Path,
                        default=Path("patches/kosmickrisp/0135-msc-exclude-diagnostics-from-cache-key.patch"))
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[2]
    source, retained, build, output, patch = (
        getattr(args, n).resolve()
        for n in ("source", "retained_source", "build", "output", "patch"))
    output.mkdir(parents=True, exist_ok=False)
    tree = output / "tree"
    paths = ("src/compiler/nir/nir_serialize.c", "src/compiler/nir/nir_serialize.h",
             "src/kosmickrisp/vulkan/kk_msc.m")
    for relative in paths:
        dest = tree / relative
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes((source / relative).read_bytes())
    support = ("src/compiler/nir/nir.h", "src/compiler/nir/nir_serialize.c",
               "src/compiler/shader_info.h")
    equivalence = {}
    for relative in support:
        equivalence[relative] = sha(source / relative)
        if (source / relative).read_bytes() != (retained / relative).read_bytes():
            raise ValueError("retained NIR archive source differs: " + relative)
    prefix = str(tree.relative_to(repo))
    subprocess.run(["git", "apply", "--check", "--directory=" + prefix, str(patch)],
                   cwd=repo, check=True)
    subprocess.run(["git", "apply", "--directory=" + prefix, str(patch)],
                   cwd=repo, check=True)
    old = extract((source / paths[2]).read_text(), "msc_cache_key")
    new = extract((tree / paths[2]).read_text(), "msc_cache_key")
    if old.replace("nir_serialize(&b, info->nir, true);",
                   "nir_serialize_for_msc_cache_key(&b, info->nir);") != new:
        raise ValueError("unexpected semantic key change")
    fragments = output / "msc_diagnostic_cache_key_functions.inc"
    fragments.write_text("#define msc_cache_key baseline_msc_cache_key\n" + old +
                         "\n#undef msc_cache_key\n" + new)
    includes = ["-I" + str(output), "-I" + str(tree / "src/compiler/nir")]
    fixture = repo / "tools/tests/msc_diagnostic_cache_key.c"
    common = ["-UNDEBUG", "-Wno-deprecated-declarations"]
    libraries = [build / x for x in (
        "src/compiler/nir/libnir.a", "src/compiler/libcompiler.a",
        "src/util/libmesa_util.a", "src/util/libmesa_util_simd.a",
        "src/util/blake3/libblake3.a", "src/c11/impl/libmesa_util_c11.a")]
    binary = output / "msc-diagnostic-cache-key"
    commands = [
        ["clang", *includes, *flags_for(build, "/nir_serialize.c"), *common,
         "-c", str(tree / paths[0]), "-o", str(output / "serialize.o")],
        ["clang", *includes, *flags_for(build, "/kk_shader.c"), *common,
         "-c", str(fixture), "-o", str(output / "fixture.o")],
        ["c++", "-o", str(binary), str(output / "fixture.o"), str(output / "serialize.o"),
         *map(str, libraries), "-lz", "-lm"],
    ]
    manifest = dict(
        scope="CPU production MSC key and NIR serialization; diagnostic payload only",
        source=str(source), retained_source=str(retained), build=str(build),
        patch_sha256=sha(patch), fixture_sha256=sha(fixture),
        key_function_sha256=dict(baseline=hashlib.sha256(old.encode()).hexdigest(),
                                 patched=hashlib.sha256(new.encode()).hexdigest()),
        support_source_equivalence=equivalence, commands=commands,
        gpu_submissions=0, converter_calls=0)
    (output / "inputs.json").write_text(json.dumps(manifest, indent=2) + "\n")
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_"))}
    with (output / "build.log").open("w") as log:
        for command in commands:
            result = subprocess.run(command, cwd=build, env=env, stdout=log, stderr=log)
            if result.returncode:
                print((output / "build.log").read_text()[-8000:])
                raise RuntimeError("small CPU fixture compilation failed")
    result = subprocess.run([str(binary)], cwd=output, env=env, capture_output=True, text=True)
    (output / "stdout.jsonl").write_text(result.stdout)
    (output / "stderr.log").write_text(result.stderr)
    linkage = subprocess.run(["otool", "-L", str(binary)], capture_output=True, text=True, check=True)
    (output / "linkage.txt").write_text(linkage.stdout)
    result.check_returncode()
    rows = [json.loads(line) for line in result.stdout.splitlines()]
    summary = dict(rows[-1], relations=len(rows) - 1, binary_sha256=sha(binary),
                   patch_sha256=sha(patch), inputs_sha256=sha(output / "inputs.json"))
    if any(x in linkage.stdout.lower() for x in ("metal.framework", "vulkan", "metalirconverter")):
        raise RuntimeError("unexpected GPU/converter dependency")
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
