#!/usr/bin/env python3
"""Verify KK's library-owned binary bodies, AIR callbacks and archive reloads.

Runs the existing windowless Vulkan pixel fixture. Counts API requests only;
this is a correctness gate, not a timing or compiler-service measurement.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess

from check_kosmickrisp_gpl_compiles import summarize


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    driver, output = args.driver.resolve(), args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    loader = root / "build/runtime/kosmickrisp/loader/lib"
    fixture = output / "gpl-phase-probe"
    source = root / "tools/tests/kosmickrisp_gpl_guest.c"
    command = ["xcrun", "clang", "-std=c11", "-Wall", "-Wextra", "-Werror",
               "-I" + str(root / "build/upstream/vulkan-headers/include"), str(source),
               "-L" + str(loader), "-lvulkan", "-Wl,-rpath," + str(loader), "-o", str(fixture)]
    with (output / "build.log").open("w") as log:
        subprocess.run(command, stdout=log, stderr=subprocess.STDOUT, check=True)
        for stage in ("vert", "frag"):
            subprocess.run(["glslangValidator", "-V",
                            str(root / f"tools/tests/kosmickrisp_gpl_callbacks.{stage}"),
                            "-o", str(output / f"callbacks.{stage}.spv")],
                           stdout=log, stderr=subprocess.STDOUT, check=True)
    # The original oracle expects 37; these minimal shaders keep that control
    # independent of the new interpolation calculation.
    (output / "basic.vert").write_text(
        "#version 450\nvoid main(){vec2 p[3]=vec2[](vec2(-1,-1),vec2(3,-1),vec2(-1,3));"
        "gl_Position=vec4(p[gl_VertexIndex],0,1);}\n")
    (output / "basic.frag").write_text(
        "#version 450\nlayout(location=0) out uint c; void main(){c=37u;}\n")
    for stage in ("vert", "frag"):
        subprocess.run(["glslangValidator", "-V", str(output / f"basic.{stage}"),
                        "-o", str(output / f"basic.{stage}.spv")],
                       stdout=subprocess.DEVNULL, check=True)
    manifest = driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"
    env = dict(os.environ)
    for name in ("VK_ICD_FILENAMES", "VK_ADD_DRIVER_FILES", "VK_INSTANCE_LAYERS",
                 "VK_LOADER_DRIVERS_SELECT", "VK_LOADER_DRIVERS_DISABLE",
                 "LIMEN_GPL_DIRECT_LINK", "MESA_KK_DEBUG"):
        env.pop(name, None)
    env.update(VK_DRIVER_FILES=str(manifest),
               DYLD_LIBRARY_PATH=f"{loader}:{driver / 'lib'}", DYLD_PRINT_LIBRARIES="1",
               LIMEN_KK_GPL="1", LIMEN_GPL_COMPILE_PHASES="1", MTL_DEBUG_LAYER="1")
    results = {}
    for name, shaders, direct in (("basic-nested", "basic", False),
                                  ("callbacks-nested", "callbacks", False),
                                  ("callbacks-direct", "callbacks", True),
                                  ("callbacks-reload", "callbacks", True)):
        worker = output / name
        worker.mkdir()
        cache = "callbacks-direct" if name == "callbacks-reload" else name
        env.update(LIMEN_KK_METAL_CACHE_DIR=str(output / cache / "metal-cache"),
                   MESA_SHADER_CACHE_DIR=str(worker / "mesa-cache"))
        if direct:
            env["LIMEN_GPL_DIRECT_LINK"] = "1"
        else:
            env.pop("LIMEN_GPL_DIRECT_LINK", None)
        cmd = [str(fixture), str(output / f"{shaders}.vert.spv"),
               str(output / f"{shaders}.frag.spv")]
        with (worker / "trace.log").open("w") as log:
            run = subprocess.run(cmd, env=env, stdout=log, stderr=subprocess.STDOUT)
        trace = (worker / "trace.log").read_text()
        result = summarize(trace, direct=direct)
        loaded = {}
        for library, directory in (("libvulkan_kosmickrisp", driver / "lib"),
                                    ("libSPIRV-Tools", driver / "lib"),
                                    ("libvulkan.1", loader)):
            lines = [s for s in trace.splitlines() if "dyld[" in s and library in s]
            loaded[library] = bool(lines) and all(str(directory) + "/" in s for s in lines)
        other_driver = any("dyld[" in s and ("MoltenVK" in s or "libvulkan_lvp" in s)
                           for s in trace.splitlines())
        archive_misses = sum("kind=binary-function:archive-hit=0" in s or
                             "kind=render:archive-hit=0" in s for s in trace.splitlines())
        binary_memory_hits = trace.count("kind=binary-function:memory-hit=1")
        archive_exceptions = trace.count("binary-archive-exception=")
        result.update(returncode=run.returncode, loaded=loaded, unexpected_driver=other_driver,
                      archive_misses=archive_misses, binary_memory_hits=binary_memory_hits,
                      archive_exceptions=archive_exceptions, command=cmd, direct=direct)
        (worker / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
        results[name] = result
        passed = (run.returncode == 0 and result["integrated_binary_bodies"] and
                  result["wrappers_only"] and all(loaded.values()) and not other_driver and
                  binary_memory_hits > 0 and archive_exceptions == 0 and
                  (direct or result["no_link_source_requests"]) and
                  (name != "callbacks-reload" or archive_misses == 0))
        if not passed:
            raise SystemExit(f"integration gate failed: {name}; see {worker / 'summary.json'}")
    inputs = [source, fixture, manifest, driver / "lib/libvulkan_kosmickrisp.dylib",
              driver / "lib/libSPIRV-Tools.dylib", loader / "libvulkan.1.dylib",
              root / "tools/tests/kosmickrisp_gpl_callbacks.vert",
              root / "tools/tests/kosmickrisp_gpl_callbacks.frag"]
    identity = {str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p in inputs}
    lock = driver / "build.lock"
    if lock.exists():
        shutil.copy2(lock, output / "build.lock")
    summary = dict(inputs=identity, workers=results, correct_pixels=384, passed=True,
                   kind="API-request counts; no timing or compiler-service measurement")
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(dict(passed=True, correct_pixels=384,
                         sources={name: r["totals"] for name, r in results.items()})))


if __name__ == "__main__":
    main()
