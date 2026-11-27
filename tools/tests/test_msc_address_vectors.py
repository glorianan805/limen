#!/usr/bin/env python3
"""Build both physical-address lowerings and preserve CPU/DXIL control evidence."""
import argparse
import hashlib
import json
from pathlib import Path
import shlex
import shutil
import subprocess

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--build", type=Path, required=True)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--baseline-source", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--candidate-header", type=Path)
    parser.add_argument("--baseline-vectors", action="store_true")
    parser.add_argument("--candidate-search-loops", type=int, choices=(1, 2), default=2)
    parser.add_argument("--reuse-compiler-objects", type=Path)
    args = parser.parse_args()
    build, source, baseline, output = (getattr(args, x).resolve()
        for x in ("build", "source", "baseline_source", "output"))
    root = Path(__file__).resolve().parents[2]
    test = root / "tools/tests/msc_address_vectors.c"
    output.mkdir(parents=True, exist_ok=False)
    commands = json.loads((build / "compile_commands.json").read_text())
    manifest = {"commands": [], "inputs": {}, "gpu_submissions": 0,
                "converter_calls": 0, "output_verified": False}
    def compile_one(reference, path, name, include=None, flags=()):
        original = next(c for c in commands if c["file"].endswith("/" + reference))
        words = shlex.split(original["command"])
        command = [words[0]]
        if include:
            command.append("-I" + str(include))
        command.append("-I" + str(source / "src/microsoft/spirv_to_dxil"))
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
        obj = output / (name + ".o")
        command += list(flags) + ["-o", str(obj), "-c", str(path)]
        manifest["commands"].append({"cwd": str(build), "args": command})
        manifest["inputs"][str(path)] = sha(path)
        return obj, command
    compiler_objects, compiler_commands = [], []
    for name in ("nir_to_dxil.c", "dxil_module.c"):
        obj, command = compile_one(name, source / "src/microsoft/compiler" / name,
                                   Path(name).stem)
        compiler_objects.append(obj)
        compiler_commands.append(command)
    archives = [build / name for name in (
        "src/microsoft/spirv_to_dxil/libspirv_to_dxil.a",
        "src/microsoft/compiler/libdxil_compiler.a",
        "src/compiler/nir/libnir.a", "src/compiler/spirv/libvtn.a",
        "src/compiler/libcompiler.a", "src/util/libmesa_util.a",
        "src/util/libmesa_util_simd.a", "src/util/blake3/libblake3.a",
        "src/c11/impl/libmesa_util_c11.a")]
    manifest["inputs"].update({str(p): sha(p) for p in archives})
    rows = []
    with (output / "build.log").open("w") as log:
        if args.reuse_compiler_objects:
            prior = args.reuse_compiler_objects.resolve()
            recorded = json.loads((prior / "inputs.json").read_text())
            def without_output(command):
                position = command.index("-o")
                return command[:position] + command[position + 2:]
            for command, obj in zip(compiler_commands, compiler_objects):
                origin = prior / obj.name
                old_command = next(c["args"] for c in recorded["commands"]
                                   if "-o" in c["args"] and c["args"][c["args"].index("-o") + 1] == str(origin))
                assert without_output(old_command) == without_output(command)
                source_file = Path(command[-1])
                assert recorded["inputs"][str(source_file)] == sha(source_file)
                manifest["inputs"][str(origin)] = sha(origin)
                shutil.copyfile(origin, obj)
            manifest["compiler_objects_reused_from"] = str(prior)
        else:
            for command in compiler_commands:
                subprocess.run(command, cwd=build, stdout=log, stderr=subprocess.STDOUT, check=True)
        for label, tree, candidate in (("baseline", baseline, int(args.baseline_vectors)), ("candidate", source, 1)):
            case_dir = output / label
            case_dir.mkdir()
            helper = tree / "src/kosmickrisp/vulkan/kk_msc_address_nir.h"
            if label == "candidate" and args.candidate_header:
                helper = args.candidate_header.resolve()
            manifest["inputs"][str(helper)] = sha(helper)
            obj, command = compile_one("nir_to_dxil.c", test, label,
                helper.parent, ["-DMSC_ADDRESS_VECTOR_CANDIDATE=" + str(candidate),
                               "-DMSC_ADDRESS_SEARCH_LOOPS=" + str(args.candidate_search_loops if label == "candidate" else 2)])
            subprocess.run(command, cwd=build, stdout=log, stderr=subprocess.STDOUT, check=True)
            binary = case_dir / "address-vectors"
            link = ["clang++", "-arch", "arm64", "-o", str(binary), str(obj),
                    *map(str, compiler_objects), *map(str, archives),
                    "-lz", "-lm", "-lcompression",
                    "-L/opt/homebrew/Cellar/spirv-tools/1.4.357.0/lib",
                    "-lSPIRV-Tools-opt", "-lSPIRV-Tools", "-lSPIRV-Tools-link"]
            manifest["commands"].append({"cwd": str(build), "args": link})
            subprocess.run(link, cwd=build, stdout=log, stderr=subprocess.STDOUT, check=True)
            run = [str(binary), str(case_dir)]
            manifest["commands"].append({"cwd": str(build), "args": run})
            with (case_dir / "stdout").open("w") as so, (case_dir / "stderr").open("w") as se:
                result = subprocess.run(run, cwd=build, stdout=so, stderr=se, timeout=60)
            parsed = [json.loads(s) for s in (case_dir / "stdout").read_text().splitlines()
                      if s.startswith("{")]
            row = {"mode": label, "exit": result.returncode,
                   "binary_sha256": sha(binary), "records": parsed,
                   "dxil": {p.name: {"sha256": sha(p), "bytes": p.stat().st_size}
                            for p in case_dir.glob("*.dxil")}}
            rows.append(row)
            (output / "inputs.json").write_text(json.dumps(manifest, indent=2) + "\n")
            (output / "results.json").write_text(json.dumps({
                "rows": rows, "gpu_submissions": 0, "converter_calls": 0,
                "output_verified": False}, indent=2) + "\n")
            print(json.dumps({"mode": label, "exit": result.returncode,
                              "summary": parsed[-1] if parsed else None}), flush=True)
            if result.returncode:
                return 1
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
