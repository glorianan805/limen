#!/usr/bin/env python3
"""Run the pinned native GPL correctness cases without activating a window."""
import argparse
from collections import Counter
import gzip
import hashlib
import json
import os
from pathlib import Path
import subprocess

from cts_results import summarize_qpa


def main():
    root = Path(__file__).resolve().parents[1]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--gpl", choices=("enabled", "disabled"), required=True)
    parser.add_argument("--cases", type=Path,
                        default=root / "tools/tests/kosmickrisp_gpl_cases.txt")
    args = parser.parse_args()
    driver, output = args.driver.resolve(), args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    case_text = (gzip.decompress(args.cases.read_bytes()).decode()
                 if args.cases.suffix == ".gz" else args.cases.read_text())
    cases = case_text.splitlines()
    if not cases or len(cases) != len(set(cases)):
        raise SystemExit("empty or duplicate case list")
    if any("compare_link_times" in case for case in cases):
        raise SystemExit("compare_link_times needs a quiet timing run; this runner is for correctness")
    case_file = output / "cases.txt"
    case_file.write_text("\n".join(cases) + "\n")
    cts = root / "build/runtime/vulkan-cts-1.4.6.2/bin/deqp-vk"
    resources = root / "build/upstream/vk-gl-cts-1.4.6.2-build/external/vulkancts/modules/vulkan"
    loader = root / "build/runtime/kosmickrisp/loader/lib"
    manifest = driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"
    env = dict(os.environ)
    for name in ("VK_ICD_FILENAMES", "VK_ADD_DRIVER_FILES", "VK_INSTANCE_LAYERS",
                 "VK_LOADER_DRIVERS_SELECT", "VK_LOADER_DRIVERS_DISABLE"):
        env.pop(name, None)
    env.update(VK_DRIVER_FILES=str(manifest),
               DYLD_LIBRARY_PATH=f"{loader}:{driver / 'lib'}",
               DYLD_PRINT_LIBRARIES="1", LIMEN_KK_GPL="1" if args.gpl == "enabled" else "0",
               LIMEN_KK_METAL_CACHE_DIR=str(output / "metal-cache"),
               MESA_SHADER_CACHE_DIR=str(output / "mesa-cache"))
    query_source = root / "tools/tests/kosmickrisp_gpl_query.c"
    query = output / "query"
    subprocess.run(["xcrun", "clang", "-std=c11", "-Wall", "-Wextra", "-Werror",
                    "-I" + str(root / "build/upstream/vulkan-headers/include"),
                    str(query_source), "-L" + str(loader), "-lvulkan",
                    "-Wl,-rpath," + str(loader), "-o", str(query)], check=True)
    with (output / "query.log").open("w") as stdout, (output / "query.dyld").open("w") as stderr:
        subprocess.run([str(query), "1" if args.gpl == "enabled" else "0"],
                       env=env, stdout=stdout, stderr=stderr, check=True)
    inputs = [cts, loader / "libvulkan.1.dylib", manifest,
              driver / "lib/libvulkan_kosmickrisp.dylib",
              driver / "lib/libSPIRV-Tools.dylib", args.cases.resolve(), query_source]
    identity = {str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p in inputs}
    lock = driver / "build.lock"
    if lock.exists():
        (output / "build.lock").write_bytes(lock.read_bytes())
    command = [str(cts), "--deqp-visibility=hidden",
               "--deqp-log-images=disable", "--deqp-log-shader-sources=disable",
               f"--deqp-vk-library-path={loader / 'libvulkan.1.dylib'}",
               f"--deqp-caselist-file={case_file}",
               f"--deqp-log-filename={output / 'results.qpa'}"]
    with (output / "stdout.log").open("w") as stdout, (output / "dyld.log").open("w") as stderr:
        process = subprocess.run(command, cwd=resources, env=env, stdout=stdout, stderr=stderr)
    trace = (output / "dyld.log").read_text() + (output / "query.dyld").read_text()
    fallbacks = Counter()
    for line in trace.splitlines():
        if "LIMEN_GPL:fallback=1" in line:
            reason = line.split("reason=", 1)[-1].split(":", 1)[0]
            fallbacks[reason] += 1
    activity = dict(integrated_links=trace.count("LIMEN_GPL:executable=1:"),
                    body_sources=trace.count("LIMEN_GPL:body-source-request=1:"),
                    wrapper_sources=trace.count("LIMEN_GPL:wrapper-source-request=1"),
                    body_binary_failures=trace.count("body-binary-request=1:success=0"),
                    source_failures=trace.count("source-library-request=1:success=0"),
                    archive_exceptions=trace.count("binary-archive-exception="),
                    linked_pso_failures=trace.count("LIMEN_GPL:linked-pso-failed:"),
                    function_table_failures=trace.count("LIMEN_GPL:function-table-failed:"),
                    missing_body_functions=trace.count("LIMEN_GPL:body-function-absent=1"),
                    fallbacks=dict(fallbacks))
    loaded = {}
    for name, directory in (("libvulkan_kosmickrisp", driver / "lib"),
                            ("libSPIRV-Tools", driver / "lib"),
                            ("libvulkan.1", loader)):
        lines = [s for s in trace.splitlines() if "dyld[" in s and name in s]
        loaded[name] = bool(lines) and all(str(directory) + "/" in s for s in lines)
    other_driver = any("dyld[" in s and ("MoltenVK" in s or "libvulkan_lvp" in s)
                       for s in trace.splitlines())
    qpa = output / "results.qpa"
    result = summarize_qpa(qpa.read_text() if qpa.exists() else "")
    actual = [case["case"] for case in result["cases"]]
    result.update(gpl=args.gpl, returncode=process.returncode, loaded=loaded,
                  unexpected_driver=other_driver, expected_cases=len(cases),
                  exact_cases=actual == cases, inputs=identity, command=command,
                  binary_activity=activity)
    (output / "results.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps({k: result[k] for k in ("gpl", "returncode", "counts", "complete",
                                            "exact_cases", "loaded", "unexpected_driver")}))
    if not (result["complete"] and result["exact_cases"] and all(loaded.values()) and not other_driver):
        raise SystemExit("incomplete suite, mismatched cases, or unpinned loaded libraries")
    if args.gpl == "enabled" and any(activity[key] for key in
            ("body_binary_failures", "source_failures", "archive_exceptions",
             "linked_pso_failures", "function_table_failures", "missing_body_functions")):
        raise SystemExit("binary integration errors occurred despite CTS status; see binary_activity")
    if any(case["status"] not in ("Pass", "NotSupported") for case in result["cases"]):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
