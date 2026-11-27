#!/usr/bin/env python3
"""Check complete-pair prewarm, fresh-process reuse and pixels for native MSC GPL.

This is a small host correctness control, not a game recording, fast-link
qualification, or throughput benchmark. The existing separate-library fixture
is unchanged. Compilation in the prewarm process is expected. C1 rejects any
request from the verified device-ready marker through draw/readback/teardown.
A separate whole-process verdict retains device-initialization source requests;
passing C1 never turns that broader failure into a zero-compilation claim.
Assisted-by: LLM.
"""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import uuid

from bench_msc_gpl_link import parse_links
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries, verify_compiler_selection

ROOT = Path(__file__).resolve().parents[2]
PROFILES = ("valid", "range", "null")
PHASES = ("prewarm", "reuse", "repeat", "archive-missing",
          "archive-rebuilt-reuse", "changed-identity", "msl-reference")
REUSE = ("reuse", "repeat", "archive-rebuilt-reuse")


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def compiler_requests(stderr):
    """Count the whole process, not only calls inside the final link marker."""
    stage = dict(Counter(":".join(event) for event in re.findall(
        r"LIMEN_KK_MSC_CACHE kind=(\S+) result=(\S+)", stderr)))
    pipeline = re.findall(
        r"LIMEN_METAL_CACHE:kind=(render|compute):archive-hit=([01]):pipeline-compile-required=([01])",
        stderr)
    return dict(
        source=stderr.count("LIMEN_METAL_SOURCE_REQUEST:phase=begin:"),
        pipeline=sum(int(required) for _, _, required in pipeline),
        binary=sum(int(required) for required in re.findall(
            r"LIMEN_METAL_CACHE:kind=binary-function:[^\n]*?binary-compile-required=([01])",
            stderr)),
        archive_hits=sum(int(hit) for _, hit, _ in pipeline),
        render_events=sum(kind == "render" for kind, _, _ in pipeline),
        dxil_misses=stage.get("dxil:miss", 0),
        air_misses=stage.get("air:miss", 0),
        air_hits=stage.get("air:hit", 0),
        stage_cache=stage,
    )


def no_compilation(requests):
    return all(requests[key] == 0 for key in
               ("source", "pipeline", "binary", "dxil_misses", "air_misses"))


def analyze(stdout, stderr, code, mode, profile, phase, loader, nonce):
    try:
        result = json.loads(stdout)
        if not isinstance(result, dict):
            result = {}
    except (ValueError, TypeError):
        result = {}
    links = parse_links(stderr)
    parts = re.findall(r"^MSC_VERTEX_GPL_LIBRARY_BEGIN part=(\d+) flags=(\d+)$",
                       stderr, re.M)
    ends = re.findall(r"^MSC_VERTEX_GPL_LIBRARY_END part=(\d+) result=(-?\d+) ns=\d+$",
                      stderr, re.M)
    expected_parts = [("0", "1"), ("1", "2"), ("2", "4"), ("3", "8")]
    expected_features = (int(profile == "range"), int(profile == "range"),
                         int(profile == "null"), 0, 1, 0)
    features = re.findall(
        r"^MSC_VERTEX_PROFILE robustBufferAccess=(\d+) robustBufferAccess2=(\d+) "
        r"nullDescriptor=(\d+) pipelineRobustness=(\d+) graphicsPipelineLibrary=(\d+) no_input=(\d+)$",
        stderr, re.M)
    profile_verified = features == [tuple(str(x) for x in expected_features)]
    selection = verify_compiler_selection(stderr)
    compiler_selected = (selection["verified"] if mode == "msc" else
                         not selection["paths"].get("msc") and
                         not selection["paths"].get("failed") and
                         selection["msl_gpl_links"] > 0)
    create_only = phase == "prewarm"
    output_verified = bool(
        not create_only and result.get("profile") == profile and
        result.get("gpl") is True and result.get("no_input") is False and
        result.get("pixels_checked") == 1024 and result.get("channel_mismatches") == 0 and
        result.get("robust_override_result") == 0 and
        "mode" not in result and
        result.get("enabled_features", {}).get("graphicsPipelineLibrary") == 1)
    output_complete = (
        result.get("mode") == "create-only" and result.get("output_verified") is False and
        result.get("profile") == profile and result.get("gpl") is True and
        result.get("separate_libraries") is True and result.get("link_repeats") == 1
    ) if create_only else output_verified
    exact_link = (
        len(links) == 1 and stderr.count("MSC_VERTEX_GPL_LINK_BEGIN ") == 1 and
        stderr.count("MSC_VERTEX_GPL_LINK_END ") == 1 and links[0]["matched"] and
        links[0]["repeat"] == 0 and links[0]["result"] == 0 and links[0]["ns"] > 0)
    requests = compiler_requests(stderr)
    # This exact fixture emits the profile only after vkCreateDevice returns.
    # Retain the full-process counters independently: its libkk initialization
    # currently requests 24 source libraries even with saved compute PSOs.
    boundary = stderr.find("MSC_VERTEX_PROFILE ")
    pipeline_requests = compiler_requests(stderr[boundary:])
    initialization_requests = compiler_requests(stderr[:boundary])
    complete = bool(
        code == 0 and loader["verified"] and compiler_selected and profile_verified and
        parts == expected_parts and ends == [(str(i), "0") for i in range(4)] and
        exact_link and links[0]["compilation_path_observed"] and output_complete and
        f"LIMEN_TEST_COLD_SOURCE:tag={nonce}:" in stderr)
    native_reuse = bool(
        complete and mode == "msc" and not create_only and
        no_compilation(pipeline_requests) and pipeline_requests["archive_hits"] >= 1 and
        pipeline_requests["air_hits"] >= 2 and links[0]["joins_without_stage_conversion"] == 1)
    return dict(mode=mode, profile=profile, phase=phase, exit=code, result=result,
                loader=loader, selection=selection, profile_verified=profile_verified,
                library_parts=parts, library_results=ends, links=links,
                requests=requests, initialization_requests=initialization_requests,
                pipeline_requests=pipeline_requests, complete=complete,
                output_verified=output_verified, native_reuse=native_reuse,
                whole_process_reuse=bool(native_reuse and no_compilation(requests)))


def archive_inventory(path):
    """Archive bytes and selectors, excluding mutable last-use timestamps."""
    path = Path(path)
    return [dict(path=str(p.relative_to(path)), bytes=p.stat().st_size, sha256=digest(p))
            for p in sorted(path.rglob("*"))
            if p.is_file() and not p.is_symlink() and
            (p.name.endswith(".metalarc") or p.name.endswith(".pipeline-keys.json"))]


def has_archive(inventory):
    return (any(p["path"].endswith(".metalarc") and p["bytes"] > 0 for p in inventory)
            and any(p["path"].endswith(".pipeline-keys.json") and p["bytes"] > 2
                    for p in inventory))


def phase_passed(row):
    if not row["complete"]:
        return False
    phase, requests = row["phase"], row["pipeline_requests"]
    if phase in REUSE:
        return row["native_reuse"] and has_archive(row["archive_before"])
    if phase == "prewarm":
        return (requests["pipeline"] > 0 and requests["air_misses"] >= 2 and
                not row["archive_before"] and has_archive(row["archive_after"]))
    if phase == "archive-missing":
        return (row["output_verified"] and not row["archive_before"] and
                requests["pipeline"] > 0 and requests["air_hits"] >= 2 and
                requests["dxil_misses"] == requests["air_misses"] == 0 and
                has_archive(row["archive_after"]))
    if phase == "changed-identity":
        return (row["output_verified"] and has_archive(row["archive_before"]) and
                requests["pipeline"] > 0 and requests["air_misses"] >= 2)
    return phase == "msl-reference" and row["output_verified"]


def acceptance_result(rows, profiles):
    expected = {(profile, phase) for profile in profiles for phase in PHASES}
    observed = [(row["profile"], row["phase"]) for row in rows]
    complete = len(observed) == len(expected) and set(observed) == expected
    pids = [row.get("pid") for row in rows]
    fresh_processes = all(isinstance(pid, int) and pid > 0 for pid in pids) and len(set(pids)) == len(pids)
    failures = [dict(profile=row["profile"], phase=row["phase"])
                for row in rows if not phase_passed(row)]
    return dict(
        scope="self-authored complete-pair prewarm and fresh-process native GPL pixel reuse",
        game_recording=False, game_acceptance=False, fast_linking_qualified=False,
        performance_qualified=False,
        c1_interval="after verified vkCreateDevice return through GPL creation, draw, readback and teardown",
        whole_process_zero_compilation=bool(complete and all(
            row["whole_process_reuse"] for row in rows if row["phase"] in REUSE)),
        matrix_complete=complete, fresh_processes=fresh_processes,
        expected_rows=len(expected), observed_rows=len(rows), failures=failures,
        output_verified=bool(complete and all(row["output_verified"] for row in rows
                                            if row["phase"] != "prewarm")),
        passed=bool(complete and fresh_processes and not failures))


def run_process(command, env, output, tag, timeout):
    with (output / (tag + ".stdout")).open("w") as so, (output / (tag + ".stderr")).open("w") as se:
        process = subprocess.Popen(command, env=env, stdout=so, stderr=se)
        try:
            code = process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            # Only the process this runner started. The driver reaps its own
            # bounded converter worker; never signal a shared compiler service.
            process.kill()
            process.wait()
            code = "timeout"
    return (process.pid, code,
            (output / (tag + ".stdout")).read_text(errors="replace"),
            (output / (tag + ".stderr")).read_text(errors="replace"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "fixture", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--profiles", default="valid,range,null")
    parser.add_argument("--timeout", type=int, default=120)
    args = parser.parse_args()
    profiles = args.profiles.split(",")
    if not profiles or len(set(profiles)) != len(profiles) or any(p not in PROFILES for p in profiles):
        parser.error("profiles must be unique entries from valid,range,null")
    if not 1 <= args.timeout <= 120:
        parser.error("timeout must be 1..120 seconds")
    driver, converter, fixture, output = [
        getattr(args, name).resolve() for name in ("driver", "converter", "fixture", "output")]
    if not output.is_relative_to(ROOT / "build/results") or output == ROOT / "build/results":
        parser.error("output must be a new private directory under this repo's build/results")
    fixture_files = [fixture / name for name in (
        "msc-vertex-robustness", "active.vert.spv", "color.frag.spv")]
    manifest = json.loads((fixture / "build-manifest.json").read_text())
    for path in fixture_files:
        # Allow retained copies while binding each basename to its original
        # immutable build manifest. Ambiguous basenames are rejected.
        hashes = [value for key, value in manifest["sha256"].items()
                  if Path(key).name == path.name]
        if len(hashes) != 1 or hashes[0] != digest(path):
            parser.error("fixture manifest mismatch: " + str(path))
    output.mkdir(parents=True, exist_ok=False)
    nonce_source = ROOT / "tools/tests/metal_source_nonce.m"
    nonce_library = output / "metal-source-nonce.dylib"
    subprocess.run(["clang", "-arch", "arm64", "-O2", "-fobjc-arc", "-dynamiclib",
                    str(nonce_source), "-framework", "Foundation", "-framework", "Metal",
                    "-o", str(nonce_library)], check=True)
    files = [Path(__file__).resolve(), ROOT / "tools/tests/bench_msc_gpl_link.py",
             ROOT / "tools/msc_host_common.py", nonce_source, nonce_library,
             driver / "build.lock", driver / "bin/limen-msc-compile-worker",
             driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json",
             driver / "lib/libvulkan_kosmickrisp.dylib",
             driver / "lib/libSPIRV-Tools.dylib", driver / "loader/lib/libvulkan.dylib",
             converter, fixture / "build-manifest.json", *fixture_files]
    inputs = dict(
        scope="known self-authored complete pairs; not F4 game recording acceptance",
        profiles=profiles, phases=PHASES, no_timing_gate=True,
        request_scopes=["whole process (reported independently)",
                        "C1: after fixture device-ready marker through process exit"],
        fresh="new process for every row, empty Vulkan pipeline cache, no saved Vulkan cache blob",
        prewarm="four separate GPL parts plus final join, no draw",
        reuse="same shaders, complete state, device feature profile, nonce, private Mesa and Metal caches",
        archive_missing="same warm Mesa cache and nonce, new empty Metal directory",
        changed_identity="same prewarmed cache, new explicit converter entry/source nonce",
        os_backend_cache="not purged or asserted cold; explicit compiler requests are counted",
        sha256={str(path): digest(path) for path in files})
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    base = {key: value for key, value in os.environ.items()
            if not key.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_", "FOSSILIZE_"))}
    base.update(
        DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib", DYLD_PRINT_LIBRARIES="1",
        DYLD_INSERT_LIBRARIES=str(nonce_library),
        VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
        LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1",
        LIMEN_KK_CACHE_LOG="1", LIMEN_KK_GPL="1", MESA_SHADER_CACHE_DISABLE="false")
    rows = []
    for profile in profiles:
        nonce = "prewarm_" + uuid.uuid4().hex
        for phase in PHASES:
            mode = "msl" if phase == "msl-reference" else "msc"
            tag = profile + "-" + phase
            cache_root = output / profile
            mesa = cache_root / ("reference-mesa" if mode == "msl" else "mesa")
            metal = cache_root / ("reference-metal" if mode == "msl" else
                                 "rebuilt-metal" if phase in ("archive-missing", "archive-rebuilt-reuse")
                                 else "metal")
            phase_nonce = ("different_" + uuid.uuid4().hex
                           if phase == "changed-identity" else nonce)
            env = dict(base, LIMEN_KK_SHADER_COMPILER=mode,
                       LIMEN_KK_MSC_COMPILE_NONCE=phase_nonce, LIMEN_TEST_COLD_SOURCE_TAG=phase_nonce,
                       MESA_SHADER_CACHE_DIR=str(mesa), LIMEN_KK_METAL_CACHE_DIR=str(metal))
            command = [str(fixture_files[0]), str(fixture_files[1]), str(fixture_files[2]),
                       profile, "--gpl-separated"]
            if phase == "prewarm":
                command.append("--create-only")
            before = archive_inventory(metal)
            pid, code, stdout, stderr = run_process(command, env, output, tag, args.timeout)
            row = analyze(stdout, stderr, code, mode, profile, phase,
                          verify_loaded_libraries(stderr, driver, converter, mode), phase_nonce)
            row.update(pid=pid, command=command, nonce=phase_nonce,
                       environment={key: value for key, value in env.items()
                                    if key.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))},
                       archive_before=before, archive_after=archive_inventory(metal))
            row["phase_passed"] = phase_passed(row)
            rows.append(row)
            (output / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
            print(json.dumps({key: row[key] for key in (
                "profile", "phase", "pid", "exit", "complete", "output_verified",
                "native_reuse", "whole_process_reuse", "phase_passed", "requests",
                "initialization_requests", "pipeline_requests")}), flush=True)
            if not row["phase_passed"]:
                acceptance = acceptance_result(rows, profiles)
                (output / "acceptance.json").write_text(json.dumps(acceptance, indent=2) + "\n")
                return 1
    acceptance = acceptance_result(rows, profiles)
    changed = [str(path) for path in files if digest(path) != inputs["sha256"][str(path)]]
    acceptance["changed_inputs"] = changed
    acceptance["passed"] = acceptance["passed"] and not changed
    (output / "acceptance.json").write_text(json.dumps(acceptance, indent=2) + "\n")
    print(json.dumps(acceptance), flush=True)
    return 0 if acceptance["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
