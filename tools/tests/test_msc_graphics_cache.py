#!/usr/bin/env python3
"""Minimal-feature pixel gates for MSC sample-shading AIR and full render state."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "executable", "shaders", "output"):
        parser.add_argument("--"+name, type=Path, required=True)
    parser.add_argument("--legacy-admission", action="store_true",
                        help="reproduce the build-11 sparse-feature rejection control")
    a = parser.parse_args()
    driver, converter, executable, shaders, output = [getattr(a, x).resolve() for x in
        ("driver", "converter", "executable", "shaders", "output")]
    output.mkdir(parents=True, exist_ok=False)
    base = {k:v for k,v in os.environ.items() if not k.startswith(
        ("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "LIMEN_TEST_"))}
    base.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib", DYLD_PRINT_LIBRARIES="1",
                VK_DRIVER_FILES=str(driver/"icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1",
                LIMEN_KK_CACHE_LOG="1", LIMEN_KK_CACHE_TIMING="1", MESA_SHADER_CACHE_DISABLE="false")
    files = [driver/"lib/libvulkan_kosmickrisp.dylib", driver/"build.lock",
             converter, executable, *sorted(shaders.glob("*.spv"))]
    inputs = {"measurement":"pixel output; identical shaders with sample shading and blend state changes",
              "legacy_admission":a.legacy_admission,
              "default_core_features":["sampleRateShading"], "enabled_extension_features":[],
              "sample_counts":[2,4,8],
              "sparse_control":"explicitly enables sparseBinding on the same non-sparse workload",
              "statistics_control":"explicitly enables pipelineStatisticsQuery on the same output-only workload",
              "unused_binding_control":"enables extendedDynamicState with unused bindings 3 and 5 and dynamic vertex stride",
              "environment":{k:v for k,v in base.items() if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))},
              "sha256":{str(x):hashlib.sha256(x.read_bytes()).hexdigest() for x in files}}
    (output/"inputs.json").write_text(json.dumps(inputs, indent=2)+"\n")
    results = []

    def run(mode, variant, tag, *, sparse=False, statistics=False, samples=4,
            constant=False, fallback=False, normal=False, rejected=False, object_control=False, unused_bindings=False,
            fragment="sample.frag.spv"):
        env = dict(base, LIMEN_KK_SHADER_COMPILER=mode, LIMEN_KK_MSC_COMPARE="0" if fallback or normal else "1",
                   MESA_SHADER_CACHE_DIR=str(output/mode/"mesa"),
                   LIMEN_KK_METAL_CACHE_DIR=str(output/mode/"metal"))
        args = [str(executable), str(shaders/"fullscreen.vert.spv"), str(shaders/fragment),
                str(shaders/"input.frag.spv"), variant, "--samples="+str(samples)]
        if object_control:
            args.append("--cache-topology-control")
            if mode == "msc" and not fallback:
                args.append("--expect-cache-rejection")
        if unused_bindings:
            args.append("--unused-dynamic-bindings")
        if statistics:
            args.append("--statistics-enabled")
        if sparse:
            args.append("--sparse-enabled")
        if constant:
            args.append("--constant-output")
        proc = subprocess.run(args, env=env, text=True, capture_output=True, timeout=45)
        (output/(tag+".stdout")).write_text(proc.stdout)
        (output/(tag+".stderr")).write_text(proc.stderr)
        pixels = json.loads(proc.stdout) if proc.stdout.strip() else {}
        loaded = verify_loaded_libraries(proc.stderr, driver, converter, mode)
        paths = Counter(re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", proc.stderr))
        parts = re.split(r"MSC_SAMPLE_PIPELINE variant=\w+ subpass=\d+ sample_shading=\d+ blend=\d+\n", proc.stderr)[1:]
        pipelines = []
        for part in parts:
            pipelines.append({
                "air":[{"result":result, "key":key} for result,key in re.findall(
                    r"LIMEN_KK_MSC_CACHE kind=air result=(\S+) key=([0-9a-f]+)", part)],
                "render_archive_hits":[int(x) for x in re.findall(
                    r"LIMEN_METAL_CACHE:kind=render:archive-hit=([01])", part)],
                "compiler_paths":re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", part)})
        features = (["sampleRateShading"] + (["sparseBinding"] if sparse else []) +
                    (["pipelineStatisticsQuery"] if statistics else []) +
                    (["extendedDynamicState"] if unused_bindings else []))
        row = {"tag":tag, "mode":mode, "exit":proc.returncode, "pixels":pixels,
               "loader":loaded, "compiler_paths":dict(paths), "pipelines":pipelines,
               "expected_rejection":rejected, "allow_fallback":fallback or normal,
               "samples":samples, "enabled_features":features, "object_cache_control":object_control,
               "unused_dynamic_bindings":unused_bindings}
        reason = "runtime sparse image or texel bindings may require MSL" if sparse else "sample-rate fragment shape requires MSL"
        if rejected:
            row["success"] = (loaded["verified"] and proc.returncode != 0 and not pixels and
                              paths.get("failed") == 1 and not paths.get("msl") and reason in proc.stderr)
        else:
            if object_control:
                selection = mode != "msc" or (paths.get("msc") == 2 and
                    ((fallback and paths.get("msl") == 1 and not paths.get("failed")) or
                     (not fallback and paths.get("failed") == 1 and not paths.get("msl"))))
            else:
                selection = mode != "msc" or (not paths.get("failed") and
                    ((fallback and paths.get("msl") == 1 and paths.get("msc") == 1) or
                     (not fallback and paths.get("msc") == 2 and not paths.get("msl"))))
            row["success"] = (proc.returncode == 0 and pixels.get("pixels_checked") == 2048 and
                pixels.get("channel_mismatches") == 0 and pixels.get("samples") == samples and
                loaded["verified"] and
                pixels.get("enabled_features") == features and
                pixels.get("unused_dynamic_bindings") == unused_bindings and selection)
            if object_control:
                reuse = proc.stderr.split("MSC_SAMPLE_OBJECT_CACHE same_state_reuse=begin\n")[-1].split(
                    "MSC_SAMPLE_OBJECT_CACHE changed_topology=")[0]
                row["same_state_object_reused"] = not re.search(r"LIMEN_KK_SHADER_COMPILER path=", reuse)
                expected_rejection = mode == "msc" and not fallback
                row["success"] = row["success"] and pixels.get("cache_control") and row["same_state_object_reused"] and (
                    (pixels.get("cache_unsupported_result") != 0) == expected_rejection)
                if expected_rejection:
                    row["success"] = row["success"] and "sample-rate fragment shape requires MSL" in proc.stderr
        results.append(row)
        (output/"results.json").write_text(json.dumps(results, indent=2)+"\n")
        print(json.dumps({k:v for k,v in row.items() if k != "loader"}), flush=True)
        assert row["success"], (tag, proc.returncode, proc.stderr[-2000:])
        return row

    for variant in ("off", "on", "blend"):
        run("msl", variant, "msl-"+variant)
    off = run("msc", "off", "msc-cold-off")
    on = run("msc", "on", "msc-cold-on")
    blend = run("msc", "blend", "msc-cold-blend")
    assert all(len(row["pipelines"]) == 2 and len(row["pipelines"][0]["air"]) == 2
               for row in (off,on,blend)), "missing application-stage cache records"
    off_air, on_air, blend_air = [row["pipelines"][0]["air"] for row in (off,on,blend)]
    assert off_air[0]["key"] == on_air[0]["key"] == blend_air[0]["key"], "VS polluted by FS-only state"
    assert off_air[1]["key"] != on_air[1]["key"], "sample shading omitted from fragment cache key"
    assert on_air[1]["key"] == blend_air[1]["key"], "blend unexpectedly changes stage AIR"
    assert all(x["result"] == "hit" for x in blend_air), "blend variant did not reuse stage AIR"
    assert blend["pipelines"][0]["render_archive_hits"] == [0], "new blend descriptor accepted old PSO"

    def require_warm(row):
        assert len(row["pipelines"]) == 2 and all(len(p["air"]) == 2 for p in row["pipelines"]), "missing warm application-stage records"
        assert all(x["result"] == "hit" for p in row["pipelines"] for x in p["air"])
        assert all(p["render_archive_hits"] == [1] for p in row["pipelines"]), "warm full PSO archive miss"
    for variant in ("off", "on", "blend"):
        require_warm(run("msc", variant, "msc-warm-"+variant))
    for mode in ("msl","msc"):
        run(mode, "on", mode+"-sample-qualified", fragment="qualified.frag.spv")
    count_keys = {4:on_air[1]["key"]}
    for samples in (2,8):
        run("msl", "on", f"msl-{samples}-samples", samples=samples)
        cold = run("msc", "on", f"msc-cold-{samples}-samples", samples=samples)
        count_air = cold["pipelines"][0]["air"]
        assert len(count_air) == 2 and count_air[0]["key"] == on_air[0]["key"], "sample count changed VS identity"
        assert count_air[1]["key"] not in count_keys.values(), "sample count omitted from FS identity"
        count_keys[samples] = count_air[1]["key"]
        require_warm(run("msc", "on", f"msc-warm-{samples}-samples", samples=samples))

    if a.legacy_admission:
        sparse = run("msc", "on", "sparse-enabled-strict", sparse=True, rejected=True)
        assert len(sparse["pipelines"]) == 2 and len(sparse["pipelines"][1]["air"]) <= 1
        input_key = on["pipelines"][1]["air"][-1]["key"]
        assert all(x["key"] != input_key for p in sparse["pipelines"] for x in p["air"]), "sparse preflight bypassed by warm AIR"
        run("msc", "on", "sparse-enabled-normal", sparse=True, fallback=True)
    else:
        run("msl", "on", "msl-sparse-enabled", sparse=True)
        require_warm(run("msc", "on", "sparse-enabled-strict", sparse=True))
        run("msc", "on", "sparse-enabled-normal", sparse=True, normal=True)
        require_warm(run("msc", "on", "sparse-enabled-normal-warm", sparse=True, normal=True))
    run("msc", "on", "normal-minimal-after-sparse", normal=True)
    require_warm(run("msc", "on", "minimal-after-sparse"))

    statistics = run("msc", "on", "statistics-enabled-strict", statistics=True, rejected=True)
    assert len(statistics["pipelines"]) == 1 and len(statistics["pipelines"][0]["air"]) <= 1
    assert all(x["key"] != on_air[1]["key"] for p in statistics["pipelines"] for x in p["air"]), "statistics preflight bypassed by warm AIR"
    run("msc", "on", "statistics-enabled-normal", statistics=True, fallback=True)
    require_warm(run("msc", "on", "minimal-after-statistics"))

    run("msc", "off", "constant-off-prime", constant=True, fragment="constant.frag.spv")
    constant = run("msc", "on", "constant-on-strict", constant=True,
                   fragment="constant.frag.spv", rejected=True)
    assert len(constant["pipelines"]) == 1 and len(constant["pipelines"][0]["air"]) <= 1
    run("msc", "on", "constant-on-normal", constant=True,
        fragment="constant.frag.spv", fallback=True)
    require_warm(run("msc", "off", "constant-off-warm", constant=True, fragment="constant.frag.spv"))
    run("msl", "on", "msl-object-cache-topology", object_control=True)
    run("msc", "on", "msc-object-cache-topology-strict", object_control=True)
    run("msc", "on", "msc-object-cache-topology-normal", object_control=True, fallback=True)
    run("msl", "on", "msl-unused-dynamic-bindings", unused_bindings=True)
    run("msc", "on", "msc-unused-dynamic-bindings", unused_bindings=True)
    require_warm(run("msc", "on", "msc-warm-unused-dynamic-bindings", unused_bindings=True))
    positives = [row for row in results if not row["expected_rejection"]]
    print(f"MSC_GRAPHICS_CACHE_OK runs={len(results)} positive_pixel_runs={len(positives)} "
          f"pixels={sum(row['pixels']['pixels_checked'] for row in positives)}")


if __name__ == "__main__":
    main()
