#!/usr/bin/env python3
"""Measure cold and cached GPL joins, including Metal backend compiler requests.

Runs the self-authored vertex fixture in create-only mode. No GPU submission or
output verification occurs. A successful pipeline creation is not a fast-link
pass: source, converter and Metal PSO requests inside each join are counted.
Assisted-by: LLM.
"""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries, verify_compiler_selection


def parse_links(stderr):
    links = []
    for match in re.finditer(
            r"MSC_VERTEX_GPL_LINK_BEGIN repeat=(\d+)\n(.*?)"
            r"MSC_VERTEX_GPL_LINK_END repeat=(\d+) result=(-?\d+) ns=(\d+)",
            stderr, re.S):
        begin, body, end, result, duration = match.groups()
        source = body.count("LIMEN_METAL_SOURCE_REQUEST:phase=begin:")
        render_requests = re.findall(
            r"LIMEN_METAL_CACHE:kind=render:archive-hit=([01]):pipeline-compile-required=([01])", body)
        metal = sum(int(required) for _, required in render_requests)
        binary = sum(int(required) for required in re.findall(
            r"LIMEN_METAL_CACHE:kind=binary-function:[^\n]*?binary-compile-required=(\d)", body))
        cache = dict(Counter(":".join(x) for x in re.findall(
            r"LIMEN_KK_MSC_CACHE kind=(\S+) result=(\S+)", body)))
        prepared_reuse = body.count(
            "LIMEN_GPL:executable=1:prepared-reuse=1:body-source-requests=0")
        # Missing logging must not turn an unobserved compiler request into a
        # no-compilation pass. The current bridge proves either an archive
        # lookup/compiler request or an explicit prepared-PSO clone.
        observed = bool(render_requests) or prepared_reuse == 1
        links.append(dict(repeat=int(begin), matched=begin == end, result=int(result),
                          ns=int(duration), source_requests=source,
                          metal_pipeline_compiles=metal, metal_binary_compiles=binary,
                          render_requests=len(render_requests), prepared_reuse=prepared_reuse,
                          compilation_path_observed=observed,
                          msc_cache_events=cache,
                          joins_without_stage_conversion=body.count(
                              "LIMEN_KK_MSC linked-stages=2 dxil-converts=0 source-compiles=0"),
                          no_compilation=(observed and source == 0 and metal == 0 and binary == 0 and
                              not cache.get("air:miss") and not cache.get("dxil:miss"))))
    return links


def acceptance_result(rows, repetitions, separate_libraries):
    """Evaluate the native cold and warm gate separately from creation success."""
    native = [row for row in rows if row["mode"] == "msc"]
    expected = {(repetition, phase) for repetition in range(1, repetitions + 1)
                for phase in ("cold", "warm")}
    observed = [(row["repetition"], row["phase"]) for row in native]
    matrix_complete = len(observed) == len(expected) and set(observed) == expected
    failures = [dict(repetition=row["repetition"], phase=row["phase"],
                     creation_complete=row["creation_complete"],
                     unobserved_links=sum(not link["compilation_path_observed"]
                                          for link in row["links"]),
                     compiling_links=sum(not link["no_compilation"]
                                         for link in row["links"]
                                         if link["compilation_path_observed"]))
                for row in native if not row["no_link_compilation"]]
    return dict(scope="native four-separate-library cold and fresh-process warm joins",
                output_verified=False, matrix_complete=matrix_complete,
                separate_libraries=separate_libraries, expected_native_rows=len(expected),
                observed_native_rows=len(native), failures=failures,
                passed=bool(separate_libraries and matrix_complete and not failures))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "fixture", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--links", type=int, default=100)
    parser.add_argument("--repetitions", type=int, default=3)
    parser.add_argument("--combined-library", action="store_true",
                        help="diagnostic all-parts library; default uses four separate GPL libraries")
    parser.add_argument("--require-no-link-compilation", action="store_true",
                        help="exit 2 unless every native cold and warm separate-library join is observed compilation-free")
    args = parser.parse_args()
    if not 2 <= args.links <= 1000 or not 1 <= args.repetitions <= 10:
        parser.error("links must be 2..1000 and repetitions 1..10")
    if args.combined_library and args.require_no_link_compilation:
        parser.error("the no-link-compilation acceptance gate requires four separate libraries")
    driver, converter, fixture, output = [getattr(args, name).resolve() for name in
                                         ("driver", "converter", "fixture", "output")]
    output.mkdir(parents=True, exist_ok=False)
    root = Path(__file__).resolve().parents[2]
    nonce_source = root / "tools/tests/metal_source_nonce.m"
    nonce_library = output / "metal-source-nonce.dylib"
    subprocess.run(["clang", "-arch", "arm64", "-O2", "-fobjc-arc", "-dynamiclib",
                    str(nonce_source), "-framework", "Foundation", "-framework", "Metal",
                    "-o", str(nonce_library)], check=True)
    files = [Path(__file__).resolve(), root / "tools/msc_host_common.py", nonce_source,
             nonce_library, driver / "build.lock", driver / "lib/libvulkan_kosmickrisp.dylib",
             driver / "loader/lib/libvulkan.dylib", converter,
             fixture / "msc-vertex-robustness", fixture / "build-manifest.json",
             fixture / "active.vert.spv", fixture / "color.frag.spv"]
    inputs = dict(scope="GPL library creation and final joins only; no draw or dispatch",
                  output_verified=False, links=args.links, repetitions=args.repetitions,
                  library_parts="combined" if args.combined_library else "four separate",
                  cold="unique source/entry nonce and empty private Mesa/Metal caches per cycle",
                  warm="fresh process reusing the same nonce and private disk caches",
                  repeated_links="same libraries and in-process Vulkan pipeline cache",
                  require_no_link_compilation=args.require_no_link_compilation,
                  sha256={str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p in files})
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    base_env = {k: v for k, v in os.environ.items()
                if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))}
    base_env.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib",
                    DYLD_PRINT_LIBRARIES="1", DYLD_INSERT_LIBRARIES=str(nonce_library),
                    VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                    LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1",
                    LIMEN_KK_CACHE_LOG="1", LIMEN_KK_GPL="1", MESA_SHADER_CACHE_DISABLE="false")
    rows = []
    for repetition in range(args.repetitions):
        for mode in (("msc", "msl") if repetition % 2 else ("msl", "msc")):
            tag = f"{mode}-{repetition + 1}"
            nonce = "gpl_" + uuid.uuid4().hex
            env = dict(base_env, LIMEN_KK_SHADER_COMPILER=mode,
                       LIMEN_KK_MSC_COMPILE_NONCE=nonce, LIMEN_TEST_COLD_SOURCE_TAG=nonce,
                       MESA_SHADER_CACHE_DIR=str(output / tag / "mesa"),
                       LIMEN_KK_METAL_CACHE_DIR=str(output / tag / "metal"))
            command = [str(fixture / "msc-vertex-robustness"),
                       str(fixture / "active.vert.spv"), str(fixture / "color.frag.spv"),
                       "valid", "--gpl" if args.combined_library else "--gpl-separated",
                       f"--link-repeats={args.links}", "--create-only"]
            for phase in ("cold", "warm"):
                name = f"{tag}-{phase}"
                try:
                    proc = subprocess.run(command, env=env, capture_output=True, text=True, timeout=120)
                    code, stdout, stderr = proc.returncode, proc.stdout, proc.stderr
                except subprocess.TimeoutExpired as exc:
                    code = "timeout"
                    stdout, stderr = exc.stdout or "", exc.stderr or ""
                    if isinstance(stdout, bytes):
                        stdout = stdout.decode(errors="replace")
                    if isinstance(stderr, bytes):
                        stderr = stderr.decode(errors="replace")
                (output / (name + ".stdout")).write_text(stdout)
                (output / (name + ".stderr")).write_text(stderr)
                try:
                    result = json.loads(stdout) if stdout.strip() else {}
                except json.JSONDecodeError:
                    result = {}
                links = parse_links(stderr)
                loader = verify_loaded_libraries(stderr, driver, converter, mode)
                selection = verify_compiler_selection(stderr)
                library_parts = re.findall(r"MSC_VERTEX_GPL_LIBRARY_BEGIN part=(\d+) flags=(\d+)\n", stderr)
                library_results = re.findall(r"MSC_VERTEX_GPL_LIBRARY_END part=(\d+) result=0 ", stderr)
                expected_parts = [("0", "15")] if args.combined_library else [
                    ("0", "1"), ("1", "2"), ("2", "4"), ("3", "8")]
                success = (code == 0 and loader["verified"] and
                           result.get("mode") == "create-only" and result.get("output_verified") is False and
                           result.get("separate_libraries") == (not args.combined_library) and
                           library_parts == expected_parts and
                           library_results == [part for part, _ in expected_parts] and
                           len(links) == args.links and
                           all(x["matched"] and x["repeat"] == i and x["result"] == 0 and x["ns"] > 0
                               for i, x in enumerate(links)) and
                            f"LIMEN_TEST_COLD_SOURCE:tag={nonce}:" in stderr and
                           (selection["verified"] if mode == "msc" else
                            not selection["paths"].get("msc") and not selection["paths"].get("failed")))
                row = dict(mode=mode, repetition=repetition + 1, phase=phase, nonce=nonce,
                            exit=code, command=command, loader=loader, selection=selection,
                           library_parts=library_parts, library_results=library_results,
                           links=links, creation_complete=bool(success), output_verified=False,
                           no_link_compilation=bool(success and all(x["no_compilation"] for x in links)))
                if links:
                    row.update(first_link_ms=links[0]["ns"] / 1e6,
                               repeated_median_us=statistics.median(x["ns"] for x in links[1:]) / 1000
                               if len(links) > 1 else None,
                               metal_pipeline_compiles=sum(x["metal_pipeline_compiles"] for x in links),
                               metal_binary_compiles=sum(x["metal_binary_compiles"] for x in links),
                               source_requests=sum(x["source_requests"] for x in links))
                rows.append(row)
                (output / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
                print(json.dumps({k: v for k, v in row.items()
                                  if k not in ("loader", "selection", "links", "command")}), flush=True)
                if not success:
                    (output / "acceptance.json").write_text(json.dumps(
                        acceptance_result(rows, args.repetitions, not args.combined_library), indent=2) + "\n")
                    return 1
    acceptance = acceptance_result(rows, args.repetitions, not args.combined_library)
    (output / "acceptance.json").write_text(json.dumps(acceptance, indent=2) + "\n")
    print(json.dumps(dict(acceptance=acceptance)), flush=True)
    return 2 if args.require_no_link_compilation and not acceptance["passed"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
