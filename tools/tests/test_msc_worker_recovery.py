#!/usr/bin/env python3
"""Check fault fallback, strict rejection and native recovery in one Vulkan caller."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries


CLEAN_REJECTIONS = {"bad-dxil", "nir-error", "converter-error"}


def require(value, context):
    if not value:
        raise RuntimeError(str(context))


def source_specialization(path, spirv):
    data = path.read_bytes()
    offset = 0

    def integer(size):
        nonlocal offset
        offset = (offset + size - 1) & ~(size - 1)
        value = int.from_bytes(data[offset:offset + size], "little")
        offset += size
        return value

    length = integer(4)
    require(data[offset:offset + length] == spirv, path)
    offset += length
    end = data.index(b"\0", offset)
    require(data[offset:end] == b"main", path)
    offset = end + 1
    require(integer(4) == 1, path)
    require((integer(4), integer(4), integer(8)) == (7, 0, 4), path)
    require(integer(8) == 4, path)
    salt = struct.unpack_from("<I", data, offset)[0]
    require(offset + 4 == len(data), path)
    return salt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "fixture", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--assertions", action="store_true")
    parser.add_argument("--case", action="append", default=[])
    args = parser.parse_args()
    driver, converter, fixture, output = (getattr(args, key).resolve()
        for key in ("driver", "converter", "fixture", "output"))
    output.mkdir(parents=True, exist_ok=False)
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_", "DXIL_"))}
    base.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib",
                DYLD_PRINT_LIBRARIES="1",
                VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_SHADER_COMPILER="msc",
                MESA_SHADER_CACHE_DISABLE="true", LIMEN_KK_METAL_CACHE_DIR="0")
    cases = [("baseline-msl", False, {}, 1, "msl", ""),
             ("baseline-msc", True, {}, 1, "msc", ""),
             ("zero-repaired", True, {"LIMEN_KK_MSC_WORKER_TEST_PUSH_RANGE": "zero"}, 1, "msc", "")]
    faults = {
        "abort": ({"LIMEN_KK_MSC_WORKER_TEST_FAULT": "abort"}, "worker lost"),
        "timeout": ({"LIMEN_KK_MSC_WORKER_TEST_FAULT": "timeout",
                     "LIMEN_KK_MSC_WORKER_TEST_TIMEOUT_MS": "1500"}, "worker timed out"),
        "startup-timeout": ({"LIMEN_KK_MSC_WORKER_TEST_STARTUP_TIMEOUT": "1",
                            "LIMEN_KK_MSC_WORKER_TEST_TIMEOUT_MS": "1500"}, "worker timed out"),
        "bad-frame": ({"LIMEN_KK_MSC_WORKER_TEST_FAULT": "bad-frame"}, "invalid MSC compiler worker frame"),
        "bad-rejection": ({"LIMEN_KK_MSC_WORKER_TEST_FAULT": "bad-rejection"}, "invalid MSC compiler worker response"),
        "bad-cache": ({"LIMEN_KK_MSC_WORKER_TEST_FAULT": "bad-cache"}, "invalid MSC compiler worker response"),
        "bad-air": ({"LIMEN_KK_MSC_WORKER_TEST_FAULT": "bad-air"}, "Metal library creation failed"),
        "bad-dxil": ({"LIMEN_KK_MSC_WORKER_TEST_FAULT": "bad-dxil"}, None),
        "nir-error": ({"LIMEN_KK_MSC_WORKER_TEST_FAULT": "nir-error"}, "NIR to DXIL failed"),
        "converter-error": ({"LIMEN_KK_MSC_WORKER_TEST_FAULT": "converter-error"}, "MSC conversion failed"),
    }
    if args.assertions:
        faults["zero-unrepaired"] = ({"LIMEN_KK_MSC_WORKER_TEST_PUSH_RANGE": "unsafe-zero"}, "worker lost")
    for fault, (injection, reason) in faults.items():
        for strict in (False, True):
            cases.append((fault + ("-strict" if strict else "-normal"),
                          strict, injection, 1, "failed" if strict else "msl", reason))
    for strict in (False, True):
        cases.append(("concurrent-abort-" + ("strict" if strict else "normal"), strict,
                      {"LIMEN_KK_MSC_WORKER_TEST_FAULT": "abort"}, 4,
                      "failed" if strict else "msl", "worker lost"))
    cases.append(("teardown-timeout-strict", True,
                  {"LIMEN_KK_MSC_WORKER_TEST_FAULT": "timeout",
                   "LIMEN_KK_MSC_WORKER_TEST_TIMEOUT_MS": "1500"}, 1, "failed", "worker timed out"))
    if args.case:
        known = {case[0] for case in cases}
        require(set(args.case) <= known, f"unknown cases: {set(args.case) - known}")
        cases = [case for case in cases if case[0] in args.case]
    shader = fixture / "worker-recovery.spv"
    source = shader.read_bytes()
    results = []
    for tag, strict, injection, threads, first_path, reason in cases:
        directory = output / tag
        directory.mkdir()
        worker_directory = directory / "limen-diagnostics" / "workers"
        worker_directory.mkdir(parents=True)
        teardown = tag == "teardown-timeout-strict"
        same_key = tag.startswith("bad-rejection-")
        phases = 1 if teardown else 3 if same_key else 2
        requested = "msl" if tag == "baseline-msl" else "msc"
        env = dict(base, **injection, LIMEN_KK_SHADER_COMPILER=requested,
                   LIMEN_KK_MSC_COMPARE=str(int(strict)),
                   LIMEN_KK_MSC_DUMP_DIR=str(directory / "limen-diagnostics" / "dumps"),
                   LIMEN_KK_MSC_WORKER_TEST_LOG_DIR=str(worker_directory))
        if same_key:
            env.update(MESA_SHADER_CACHE_DISABLE="false",
                       MESA_SHADER_CACHE_DIR=str(directory / "mesa"), LIMEN_KK_CACHE_LOG="1")
        mode = 2 if teardown else 3 + int(strict) if same_key else int(first_path == "failed")
        command = [str(fixture / "msc-worker-recovery"), str(shader), str(mode), str(threads)]
        begin = time.monotonic()
        proc = subprocess.run(command, env=env, capture_output=True, text=True, timeout=60)
        elapsed = time.monotonic() - begin
        (directory / "stdout").write_text(proc.stdout)
        (directory / "stderr").write_text(proc.stderr)
        worker_logs = sorted(worker_directory.glob("worker-*.stderr"))
        proc.stderr += "\n" + "\n".join(path.read_text() for path in worker_logs)
        (directory / "stderr-all").write_text(proc.stderr)
        libraries = verify_loaded_libraries(proc.stderr, driver, converter, requested)
        require(libraries["verified"], libraries)
        require(proc.returncode == 0, (tag, proc.returncode, proc.stdout, proc.stderr[-5000:]))
        records = [json.loads(line) for line in proc.stdout.splitlines() if line.startswith("{")]
        summary = next(record for record in records if record["kind"] == "summary")
        require((summary["output_verified"] or teardown) and summary["mismatches"] == 0 and
                summary["children_remaining"] == 0, summary)
        require("last_instance_destroyed=1" in proc.stderr, tag)
        expected_checks = threads * 272 * (phases - int(first_path == "failed"))
        require(summary["checked_words"] == expected_checks and
                summary["rejected"] == (threads if first_path == "failed" else 0), summary)
        paths = re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\w+)", proc.stderr)
        if requested == "msc":
            require(paths.count(first_path) >= threads, (tag, paths))
            if not teardown:
                require(paths.count("msc") >= threads * (phases if first_path == "msc" else phases - 1), (tag, paths))
            if strict:
                require("msl" not in paths, (tag, paths))
        requests = [int(pid) for pid in re.findall(r"worker_request pid=(\d+)", proc.stderr)]
        retired = {int(pid) for pid in re.findall(r"worker_retired pid=(\d+)", proc.stderr)}
        if requested == "msc":
            log_pids = {int(path.stem.split("-")[1]) for path in worker_logs}
            require(log_pids == set(requests), (tag, log_pids, requests))
            require(len(requests) == threads * phases and set(requests) <= retired,
                    (tag, requests, retired))
            if first_path != "msc" and not teardown:
                first, later = set(requests[:threads]), set(requests[threads:])
                # A well-formed rejection keeps its worker; crashes, timeouts,
                # malformed frames and unusable payloads must replace it.
                if tag.rsplit("-", 1)[0] in CLEAN_REJECTIONS and "worker_failed" not in proc.stderr:
                    require(first == later, (tag, requests))
                else:
                    require(first.isdisjoint(later), (tag, requests))
        cache_keys = []
        if same_key:
            phase_records = sorted((r for r in records if r["kind"] == "phase"), key=lambda r: r["phase"])
            require([r["salt"] for r in phase_records] == [1009, 1009, 1110], (tag, phase_records))
            cache_keys = re.findall(r"LIMEN_KK_MSC_CACHE kind=air result=miss key=([0-9a-f]{64})", proc.stderr)
            require(len(cache_keys) == 3 and cache_keys[0] == cache_keys[1] and
                    cache_keys[2] != cache_keys[0], (tag, cache_keys))
            require("LIMEN_KK_MSC_CACHE kind=negative" not in proc.stderr, (tag, "negative-cache poisoning"))
            require(requests[1] == requests[2] and requests[0] != requests[1], (tag, requests))
        failures = []
        salts = set()
        for path in directory.glob("limen-diagnostics/dumps/*/*/failure.json"):
            failure = json.loads(path.read_text())
            require(failure.get("completed") is True and failure.get("source_available") in (True, 1), failure)
            require(failure["entry_point"] == "main" and failure["strict"] == strict, failure)
            require(path.with_name("shader.spv").read_bytes() == source, path)
            salt = source_specialization(path.with_name("source.bin"), source)
            salts.add(salt)
            require(salt in {1009 + i * 37 for i in range(threads)}, (path, salt))
            require(failure["push_constant_ranges"] == [{"stages": 32, "offset": 0, "size": 4}], failure)
            require(failure["features"]["robustBufferAccess"] is True, failure)
            require(failure["descriptor_sets"][0]["bindings"][0]["type"] == 7, failure)
            require(path.with_name("shader.nir").stat().st_size > 0, path)
            if reason:
                require(reason in failure["reason"], failure)
            if "bad-dxil" in tag:
                require(any(part in failure["reason"] for part in
                    ("IRObjectCreateFromDXIL failed", "MSC conversion failed", "worker lost")), failure)
            failures.append({"path": str(path.relative_to(output)),
                             "reason": failure["reason"], "diagnostic": failure.get("diagnostic"),
                             "salt": salt, "shader_sha256": hashlib.sha256(source).hexdigest()})
        if tag.startswith("baseline") or tag == "zero-repaired":
            require(not failures, (tag, failures))
        else:
            require(salts == {1009 + i * 37 for i in range(threads)}, (tag, salts))
        if "zero-" in tag:
            ranges = [int(value) for value in re.findall(r"test_zero_push_ranges=(\d+)", proc.stderr)]
            require(ranges and min(ranges) > 0, (tag, ranges))
        if "unrepaired" in tag:
            require("ret == (*size > 0)" in proc.stderr, tag)
        if "timeout" in tag:
            require(1.3 <= elapsed < 15, (tag, elapsed))
            require("signal=9" in proc.stderr, (tag, "SIGTERM-resistant worker was not killed"))
        result = {"tag": tag, "assertions": args.assertions, "exit": proc.returncode,
                  "requested": requested, "strict": strict, "first_path": first_path,
                  "same_process_recovery": not teardown, "immediate_last_instance_teardown": teardown,
                  "same_key_retry": same_key, "cache_keys": cache_keys,
                  "summary": summary, "paths": paths,
                  "requests": requests, "retired": sorted(retired), "failures": failures,
                  "worker_logs": [str(path.relative_to(output)) for path in worker_logs],
                  "libraries": libraries, "elapsed_s": elapsed, "command": command}
        results.append(result)
        (output / "results.json").write_text(json.dumps({"passed": False, "results": results}, indent=2) + "\n")
        print(json.dumps({"case": tag, "passed": True, "checked_words": summary["checked_words"]}), flush=True)
    report = {"passed": True, "assertions": args.assertions, "results": results,
              "checked_words": sum(r["summary"]["checked_words"] for r in results),
              "fixture_sha256": hashlib.sha256((fixture / "msc-worker-recovery").read_bytes()).hexdigest(),
              "driver_sha256": hashlib.sha256((driver / "lib/libvulkan_kosmickrisp.dylib").read_bytes()).hexdigest(),
              "converter_sha256": hashlib.sha256(converter.read_bytes()).hexdigest()}
    (output / "results.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({"passed": True, "processes": len(results), "checked_words": report["checked_words"]}))


if __name__ == "__main__":
    main()
