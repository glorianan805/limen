#!/usr/bin/env python3
"""Run real compute output through isolated MSC cache hit and corruption paths."""
import argparse
import concurrent.futures
import csv
import hashlib
import io
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import time
import zlib
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries


def packets(directory):
    for path in directory.rglob("*"):
        if not path.is_file() or path.stat().st_size > 128 * 1024:
            continue
        raw = path.read_bytes()
        for offset in range(min(len(raw), 512)):
            if raw[offset:offset + 1] != b"x":
                continue
            try:
                packet = zlib.decompress(raw[offset:])
            except zlib.error:
                continue
            if packet.startswith(b"MSC1"):
                yield path, raw, offset, bytearray(packet)
                break


def change_packet(path, raw, offset, packet):
    packet[80:112] = hashlib.sha256(packet[:80] + packet[112:]).digest()
    compressed = zlib.compress(packet)
    prefix = bytearray(raw[:offset])
    struct.pack_into("<II", prefix, offset - 8, (~zlib.crc32(compressed)) & 0xffffffff, len(packet))
    path.write_bytes(prefix + compressed)


def main():
    p = argparse.ArgumentParser()
    for name in ["driver", "converter", "compute-output", "corpus", "output"]:
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--feature-profile", choices=["all-available", "minimal"], default="all-available",
                   help="Explicit enabled feature profile; raw buffer kernels support the normal all-available profile")
    args = p.parse_args()
    driver, converter, executable, corpus, output = [x.resolve() for x in [args.driver, args.converter, args.compute_output, args.corpus, args.output]]
    output.mkdir(parents=True, exist_ok=False)
    base_env = {k: v for k, v in os.environ.items() if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_"))}
    base_env.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib", DYLD_PRINT_LIBRARIES="1",
                    VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                    LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1", LIMEN_KK_SHADER_COMPILER="msc",
                    LIMEN_KK_CACHE_LOG="1", LIMEN_KK_CACHE_TIMING="1", MESA_SHADER_CACHE_DISABLE="false",
                    LIMEN_TEST_MINIMAL_FEATURES="1" if args.feature_profile == "minimal" else "0")
    inputs = {"driver_sha256": hashlib.sha256((driver / "lib/libvulkan_kosmickrisp.dylib").read_bytes()).hexdigest(),
              "converter_sha256": hashlib.sha256(converter.read_bytes()).hexdigest(),
              "executable_sha256": hashlib.sha256(executable.read_bytes()).hexdigest(),
              "runner_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
              "shader_sha256": {name: hashlib.sha256((corpus / name).read_bytes()).hexdigest() for name in
                                ["re4_99834e43113c307d.comp.spv", "re4_01b3725684389343.comp.spv"]},
              "environment": {k: v for k, v in base_env.items() if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))}}
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2))
    results = []

    def run(tag, namespace="chain", mode="msc", backend=None):
        env = dict(base_env, LIMEN_KK_SHADER_COMPILER=mode,
                   MESA_SHADER_CACHE_DIR=str(output / namespace / "mesa"),
                   LIMEN_KK_METAL_CACHE_DIR=str(output / namespace / "metal"))
        if backend:
            env[backend] = "true"
        started = time.monotonic()
        proc = subprocess.run([str(executable), str(corpus)], env=env, text=True, capture_output=True, timeout=60)
        elapsed = time.monotonic() - started
        (output / (tag + ".stdout")).write_text(proc.stdout)
        (output / (tag + ".stderr")).write_text(proc.stderr)
        rows = list(csv.DictReader(io.StringIO(proc.stdout)))
        assert proc.returncode == 0 and len(rows) == 6 and all(x["mismatches"] == "0" and x["wait_result"] == "0" for x in rows), (tag, proc.returncode, proc.stdout, proc.stderr[-1000:])
        loader = verify_loaded_libraries(proc.stderr, driver, converter, mode)
        assert loader["verified"], loader
        counts = {}
        for kind, result in re.findall(r"LIMEN_KK_MSC_CACHE kind=(\w+) result=(\S+)", proc.stderr):
            key = kind + "_" + result
            counts[key] = counts.get(key, 0) + 1
        pso_hits = proc.stderr.count("kind=compute:archive-hit=1:pipeline-compile-required=0")
        row = {"tag": tag, "seconds": elapsed, "output_checks": len(rows), "mismatches": 0, "cache": counts,
               "compute_archive_hits_including_internal": pso_hits, "loader_verified": True,
               "persistent_cache_unavailable": "persistence=unavailable" in proc.stderr,
               "feature_profile": next((x for x in proc.stderr.splitlines() if x.startswith("LIMEN_MSC_TEST_FEATURES")), None),
               "enabled_feature_bits": [x for x in proc.stderr.splitlines() if x.startswith("LIMEN_MSC_TEST_FEATURE_BITS")]}
        expected_profile = "profile=minimal-buffer-output" if args.feature_profile == "minimal" else "profile=all-available"
        assert expected_profile in (row["feature_profile"] or ""), row
        assert len(row["enabled_feature_bits"]) == 4, row
        results.append(row)
        print(json.dumps(row), flush=True)
        (output / "results.json").write_text(json.dumps(results, indent=2))
        return row

    cold = run("cold")
    warm = run("warm")
    assert cold["cache"].get("air_miss") == 2 and cold["cache"].get("dxil_miss") == 2
    assert warm["cache"] == {"air_hit": 6} and warm["compute_archive_hits_including_internal"] >= 6
    cache_dir = output / "chain/mesa"
    deleted = 0
    for path, raw, offset, packet in packets(cache_dir):
        if struct.unpack_from("<I", packet, 8)[0] == 2:
            path.unlink()
            deleted += 1
    assert deleted == 2
    dxil = run("dxil-only")
    assert dxil["cache"].get("dxil_hit") == 2 and dxil["cache"].get("air_miss") == 2
    # Force the converter path with one checksum-valid damaged DXIL payload.
    # The cache must retry original NIR once, never persist an unsupported result.
    for path, raw, offset, packet in packets(cache_dir):
        if struct.unpack_from("<I", packet, 8)[0] == 2:
            path.unlink()
    path, raw, offset, packet = next(x for x in packets(cache_dir) if struct.unpack_from("<I", x[3], 8)[0] == 1)
    packet[272] ^= 0xff
    change_packet(path, raw, offset, packet)
    rejected_dxil = run("dxil-corrupt")
    assert rejected_dxil["cache"].get("dxil_rejected") == 1 and rejected_dxil["cache"].get("dxil_miss") == 1, rejected_dxil
    assert not any(k.startswith("negative_") for k in rejected_dxil["cache"]), rejected_dxil
    repaired_dxil = run("dxil-corrupt-repaired")
    assert repaired_dxil["cache"] == {"air_hit": 6}, repaired_dxil
    for tag, corruption, expected in [("reflection-corrupt", "reflection", "record_invalid"), ("air-corrupt", "air", "air_rejected")]:
        path, raw, offset, packet = next(x for x in packets(cache_dir) if struct.unpack_from("<I", x[3], 8)[0] == 2)
        if corruption == "reflection":
            struct.pack_into("<I", packet, 32, 129)
        else:
            resources = struct.unpack_from("<I", packet, 32)[0]
            packet[272 + resources * 16] ^= 0xff
        change_packet(path, raw, offset, packet)
        row = run(tag)
        assert row["cache"].get(expected) == 1 and row["cache"].get("dxil_hit") == 1, row
        repaired = run(tag + "-repaired")
        assert repaired["cache"] == {"air_hit": 6}, repaired
    run("msl-namespace", mode="msl")
    after_msl = run("msc-after-msl")
    assert after_msl["cache"] == {"air_hit": 6}
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        list(pool.map(lambda i: run("concurrent-" + str(i), namespace="concurrent"), range(4)))
    after_concurrency = run("concurrent-warm", namespace="concurrent")
    assert after_concurrency["cache"] == {"air_hit": 6}
    for backend in ["MESA_DISK_CACHE_SINGLE_FILE", "MESA_DISK_CACHE_DATABASE", "MESA_DISK_CACHE_COMBINE_RW_WITH_RO_FOZ"]:
        row = run("backend-" + backend.lower(), namespace=backend.lower(), backend=backend)
        assert row["persistent_cache_unavailable"]
    (output / "results.json").write_text(json.dumps(results, indent=2))
    print("MSC_PERSISTENT_CACHE_OUTPUT_OK runs=" + str(len(results)))


if __name__ == "__main__":
    main()
