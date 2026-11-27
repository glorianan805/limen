#!/usr/bin/env python3
"""CPU-only MSC push-range qualification from retained Fossilize layout metadata.

Decodes layout/pipeline JSON only. Shader bodies are skipped, not copied into the
result. A native fixture includes the actual unchanged kk_msc_push.h from a
retained Mesa build; it never creates a Vulkan device or loads the converter.
Assisted-by: LLM. SPDX-License-Identifier: MIT
"""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import shlex
import struct
import subprocess
import zlib

MAGIC = b"\x81FOSSILIZEDB\0\0\0\x06"
SECTIONS = {3: "pipelineLayouts", 6: "graphicsPipelines", 7: "computePipelines"}
STAGES = {1: 0, 2: 1, 4: 2, 8: 3, 16: 4, 32: 5}
EXPECTED = {"warframe": {6: 5546, 7: 79}, "re4": {6: 744, 7: 103}}


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def read_metadata(path):
    data = path.read_bytes()
    if data[:16] != MAGIC:
        raise ValueError(f"{path}: expected Fossilize StreamArchive v6")
    pos, counts, metadata = 16, Counter(), {tag: {} for tag in SECTIONS}
    seen = set()
    while pos < len(data):
        if len(data) - pos < 56:
            raise ValueError(f"{path}: truncated entry header at {pos}")
        key = data[pos:pos+40].decode("ascii")
        if not re.fullmatch(r"[0-9a-f]{40}", key):
            raise ValueError(f"{path}: malformed entry key")
        tag, entry_hash = int(key[:24], 16), key[24:]
        size, flags, crc, unpacked_size = struct.unpack_from("<4I", data, pos+40)
        pos += 56
        if size > len(data) - pos:
            raise ValueError(f"{path}: truncated payload")
        payload = data[pos:pos+size]
        pos += size
        if key in seen:
            raise ValueError(f"{path}: duplicate entry key {key}")
        seen.add(key)
        counts[tag] += 1
        if tag not in SECTIONS:
            continue  # No interpretation/decompression of shader bodies.
        if flags not in (1, 2):
            raise ValueError(f"{path}: unsupported metadata compression {flags}")
        if crc and zlib.crc32(payload) != crc:
            raise ValueError(f"{path}: metadata CRC mismatch {key}")
        if flags == 2:
            payload = zlib.decompress(payload)
        if len(payload) != unpacked_size:
            raise ValueError(f"{path}: metadata payload length mismatch {key}")
        document = json.loads(payload)
        if document.get("version") != 6:
            raise ValueError(f"{path}: unsupported metadata version")
        section = document.get(SECTIONS[tag])
        if not isinstance(section, dict) or set(section) != {entry_hash}:
            raise ValueError(f"{path}: entry hash/metadata mismatch {key}")
        metadata[tag].update(section)
    return counts, metadata


def summarize_archive(game, path):
    counts, metadata = read_metadata(path)
    for tag, expected in EXPECTED[game].items():
        if counts[tag] != expected:
            raise ValueError(f"{game}: {SECTIONS[tag]} count {counts[tag]}, expected {expected}")
    usage = {key: Counter() for key in metadata[3]}
    pipelines_by_layout = {key: Counter() for key in metadata[3]}
    for tag in (6, 7):
        for pipeline in metadata[tag].values():
            layout = pipeline["layout"]
            if layout not in usage:
                raise ValueError(f"{game}: missing pipeline layout {layout}")
            stages = pipeline.get("stages", []) if tag == 6 else [pipeline["stage"]]
            for shader in stages:
                if shader["stage"] not in STAGES:
                    raise ValueError(f"{game}: unknown shader stage")
                usage[layout][shader["stage"]] += 1
            pipelines_by_layout[layout][SECTIONS[tag]] += 1
    layouts, cases = [], []
    for key, layout in sorted(metadata[3].items()):
        ranges = [{field: item[field] for field in ("stageFlags", "offset", "size")}
                  for item in layout.get("pushConstantRanges", [])]
        for item in ranges:
            if any(not isinstance(value, int) or value < 0 for value in item.values()):
                raise ValueError(f"{game}: invalid range values in {key}")
            if item["offset"] % 4 or item["size"] % 4 or not item["size"]:
                raise ValueError(f"{game}: invalid Vulkan range alignment/size in {key}")
            if item["offset"] + item["size"] > 256:
                raise ValueError(f"{game}: range exceeds retained driver limit in {key}")
        stage_rows = []
        for flag, refs in sorted(usage[key].items()):
            relevant = [x for x in ranges if x["stageFlags"] & flag]
            extent = max((x["offset"] + x["size"] for x in relevant), default=0)
            stage_rows.append(dict(stage_flag=flag, pipeline_references=refs, extent=extent))
            cases.append(dict(case=f"{game}-{key}-{flag}", stage=STAGES[flag],
                              extent=extent, ranges=ranges))
        layouts.append(dict(hash=key, ranges=ranges, pipeline_counts=dict(pipelines_by_layout[key]),
                            used_stages=stage_rows))
    sizes = sorted({item["size"] for row in layouts for item in row["ranges"]})
    return dict(game=game, archive=str(path), archive_sha256=sha(path),
                record_counts={str(key): value for key, value in sorted(counts.items())},
                pipeline_counts={SECTIONS[tag]: counts[tag] for tag in (6, 7)},
                recorded_layouts=len(layouts),
                referenced_layouts=sum(bool(row["pipeline_counts"]) for row in layouts),
                empty_layouts=sum(not row["ranges"] for row in layouts),
                range_sizes=sizes,
                all_range_offsets_zero=all(item["offset"] == 0 for row in layouts for item in row["ranges"]),
                maximum_range_count=max(len(row["ranges"]) for row in layouts),
                layout_stage_cases=len(cases), layouts=layouts), cases


def extract_added_file(patch, filename):
    marker = "+++ b/" + filename + "\n"
    text = patch.read_text()
    if marker not in text:
        raise ValueError("production helper is absent from patch")
    block = text.split(marker, 1)[1].split("\ndiff --git ", 1)[0]
    return "".join(line[1:] + "\n" for line in block.splitlines()
                   if line.startswith("+") and not line.startswith("+++"))


def compile_fixture(source, build, output, root):
    helper = source / "src/kosmickrisp/vulkan/kk_msc_push.h"
    patch = root / "patches/kosmickrisp/0095-msc-isolated-compilation.patch"
    expected = extract_added_file(patch, "src/kosmickrisp/vulkan/kk_msc_push.h")
    if helper.read_text() != expected:
        raise ValueError("retained helper differs from unchanged production patch 0095")
    test = root / "tools/tests/msc_push_ranges.c"
    entries = json.loads((build / "compile_commands.json").read_text())
    entry = next(x for x in entries if x["file"].endswith("/kk_shader.c"))
    args = shlex.split(entry["command"])
    compile_args, skip = [], False
    for arg in args:
        if skip:
            skip = False
            continue
        if arg in ("-o", "-MF", "-MQ"):
            skip = True
            continue
        if arg in ("-MD", "-c") or arg.endswith("/kk_shader.c"):
            continue
        compile_args.append(arg)
    compile_args += ["-I" + str(helper.parent), "-UNDEBUG", "-c", str(test),
                     "-o", str(output / "test.o")]
    libs = [build / path for path in (
        "src/compiler/nir/libnir.a", "src/compiler/libcompiler.a",
        "src/util/libmesa_util.a", "src/util/libmesa_util_simd.a",
        "src/util/blake3/libblake3.a", "src/c11/impl/libmesa_util_c11.a")]
    binary = output / "msc-push-ranges"
    link_args = ["c++", "-o", str(binary), str(output / "test.o")] + list(map(str, libs)) + ["-lz", "-lm"]
    identity_paths = [test, Path(__file__).resolve(), helper, patch,
        source / "src/kosmickrisp/vulkan/kk_private.h",
        source / "src/vulkan/runtime/vk_shader.h",
        source / "src/compiler/nir/nir_lower_explicit_io.c",
        source / "src/microsoft/spirv_to_dxil/dxil_spirv_nir.c", *libs]
    inputs = dict(scope="CPU metadata and production-helper NIR controls",
                  compile=compile_args, link=link_args, build_directory=str(build),
                  source_sha256={str(path): sha(path) for path in identity_paths},
                  helper_matches_patch_0095=True, gpu_submissions=0, converter_calls=0,
                  actual_game_shader_execution=False)
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    with (output / "build.log").open("w") as log:
        for command in (compile_args, link_args):
            subprocess.run(command, cwd=build, stdout=log, stderr=subprocess.STDOUT,
                           check=True, timeout=60)
    return binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--build", type=Path, required=True)
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    archives, cases = [], []
    for game in EXPECTED:
        archive, new_cases = summarize_archive(game, (args.corpus / (game + ".foz")).resolve())
        archives.append(archive)
        cases += new_cases
    metadata = dict(scope="real recorded pipeline/layout JSON, no shader-body interpretation",
                    archives=archives, layout_stage_cases=len(cases), shader_bodies_copied=False,
                    gpu_submissions=0, converter_calls=0)
    (output / "layouts.json").write_text(json.dumps(metadata, indent=2) + "\n")
    records = []
    for case in cases:
        fields = [case["case"], str(case["stage"]), str(len(case["ranges"])), str(case["extent"])]
        for item in case["ranges"]:
            fields += [str(item[key]) for key in ("stageFlags", "offset", "size")]
        records.append(" ".join(fields))
    (output / "recorded-layout-cases.txt").write_text("\n".join(records) + "\n")
    binary = compile_fixture(args.source.resolve(), args.build.resolve(), output, root)
    with (output / "stdout").open("w") as so, (output / "stderr").open("w") as se:
        result = subprocess.run([str(binary), str(output / "recorded-layout-cases.txt")],
                                stdout=so, stderr=se, timeout=60)
    rows = [json.loads(line) for line in (output / "stdout").read_text().splitlines()
            if line.startswith("{")]
    summary = dict(exit=result.returncode, binary_sha256=sha(binary),
                   layouts_sha256=sha(output / "layouts.json"),
                   recorded_layout_rows=len([row for row in rows if row["kind"] == "recorded_layout"]),
                   summary=rows[-1] if rows and rows[-1]["kind"] == "summary" else None,
                   gpu_submissions=0, converter_calls=0,
                   exact_crashed_shader_reproduced=False, pixel_output_verified=False)
    passed = (result.returncode == 0 and summary["recorded_layout_rows"] == len(cases)
              and bool(summary["summary"] and summary["summary"].get("passed")))
    summary["passed"] = passed
    (output / "results.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))
    return int(not passed)


if __name__ == "__main__":
    raise SystemExit(main())
