#!/usr/bin/env python3
"""CPU validation of the real paired capture/Fossilize layer, never a GPU."""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import platform
import struct
import subprocess

ROOT = Path(__file__).resolve().parents[2]
MAGIC = b"\x81FOSSILIZEDB\0\0\0\x06"


def entries(path):
    data = path.read_bytes()
    if data[:16] != MAGIC:
        raise AssertionError("not a v6 stream")
    offset, result = 16, []
    while offset < len(data):
        if len(data) - offset < 56:
            raise AssertionError("truncated record")
        key = data[offset:offset + 40].decode()
        size, flags, crc, unpacked = struct.unpack_from("<4I", data, offset + 40)
        offset += 56
        if flags != 1 or crc or unpacked != size or size > len(data) - offset:
            raise AssertionError("invalid private stream header")
        payload = data[offset:offset + size]
        result.append((int(key[:24], 16), key[24:], payload))
        offset += size
    if len({(tag, key) for tag, key, _ in result}) != len(result):
        raise AssertionError("duplicate record")
    return result


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--source", type=Path, required=True)
    p.add_argument("--build", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--capture", type=Path, required=True, help="prepared paired capture source directory")
    a = p.parse_args()
    if platform.system() != "Linux" or platform.machine() not in ("aarch64", "arm64"):
        raise SystemExit("native AArch64 Linux CPU builder required")
    source, build, output = a.source.resolve(), a.build.resolve(), a.output.resolve()
    if not output.is_relative_to((ROOT / "build/results").resolve()):
        raise SystemExit("output must be under build/results")
    output.mkdir(parents=True, exist_ok=False)
    binary = output / "producer-cpu-test"
    capture_library = output / "libcapture-cpu.so"
    capture_command = ["clang", "-std=c11", "-O1", "-fPIC", "-shared", "-Wl,-Bsymbolic",
                       "-DLIMEN_MSC_PROFILE_CPU_CONTROL=1", "-I" + str(source / "khronos"),
                       "-I" + str(a.capture.resolve()), str(a.capture.resolve() / "msc_guest_profile_layer.c"),
                       "-pthread", "-o", str(capture_library)]
    capture_run = subprocess.run(capture_command, capture_output=True, text=True, timeout=60)
    (output / "capture-compile.log").write_text(capture_run.stdout + capture_run.stderr)
    if capture_run.returncode:
        raise SystemExit(capture_run.stderr)
    command = ["clang++", "-std=c++14", "-O0", "-g", "-I" + str(source), "-I" + str(source / "khronos"),
               str(ROOT / "tools/tests/msc_device_recording_cpu.cpp"), str(build / "libfossilize.a"),
               str(build / "libminiz.a"), "-pthread", "-ldl", "-o", str(binary)]
    compile_run = subprocess.run(command, capture_output=True, text=True, timeout=60)
    (output / "compile.log").write_text(compile_run.stdout + compile_run.stderr)
    if compile_run.returncode:
        raise SystemExit(compile_run.stderr)
    results = []
    cases = [
        ("two-devices", 2, {}), ("wildcard", 1, {}), ("concurrent", 4, {}), ("device-limit", 8, {}),
        ("failed-create", 0, {}), ("unknown-pnext", 0, {}),
        ("wrong-pid", 0, {}), ("wrong-app", 0, {}), ("no-bridge", 0, {}),
        ("abort", 0, {}), ("leaked-device", 0, {}), ("exit-group", 0, {}),
        ("byte-limit", 0, {"LIMEN_FOSSILIZE_CAPTURE_MAX_BYTES": "64"}),
        ("entry-limit", 0, {"LIMEN_FOSSILIZE_CAPTURE_MAX_ENTRIES": "2"}),
        ("call-limit", 0, {"LIMEN_FOSSILIZE_CAPTURE_MAX_CALLS": "1"}),
    ]
    for name, expected_closed, extra in cases:
        case = output / name
        bound, raw = case / "bound", case / "raw"
        bound.mkdir(parents=True, mode=0o700); raw.mkdir(mode=0o700)
        environment = dict(os.environ, LIMEN_FOSSILIZE_CAPTURE_DIR=str(bound),
                           LIMEN_MSC_DEVICE_CAPTURE_DIR=str(raw), LIMEN_MSC_CAPTURE_SESSION="cpu-association-fixture",
                           LD_DEBUG="libs", **extra)
        for key in ("LD_PRELOAD", "FOSSILIZE_DUMP_SYNC", "FOSSILIZE_DUMP_SIGSEGV", "FOSSILIZE_PRECOMPILE_QA"):
            environment.pop(key, None)
        run = subprocess.run([str(binary), str(capture_library),
                              str(build / "layer/libVkLayer_fossilize.so"), name],
                             cwd=case, env=environment, capture_output=True, text=True, timeout=30)
        (case / "run.log").write_text(run.stdout + run.stderr)
        if run.returncode or "libvulkan" in run.stderr.lower():
            raise AssertionError(f"{name}: exit {run.returncode}, loader seen: {'libvulkan' in run.stderr.lower()}")
        expected = {row["module_hash"]: row for row in
                    [json.loads(line.removeprefix("CPU_DEVICE ")) for line in run.stdout.splitlines()
                     if line.startswith("CPU_DEVICE ")]}
        completed = sorted(bound.glob("*/complete.json"))
        if len(completed) != expected_closed:
            raise AssertionError(f"{name}: {len(completed)} completed, expected {expected_closed}")
        if name == 'exit-group':
            databases = list(bound.glob('*/recording.foz'))
            assert len(databases) == 1
            tags = Counter(tag for tag, _, _ in entries(databases[0]))
            assert tags[0] == tags[4] == tags[7] == 1
        associated, app_hashes = [], set()
        for marker in completed:
            receipt = json.loads(marker.read_text())
            profile = json.loads((marker.parent / receipt["profile"]).read_text())
            database = marker.parent / receipt["database"]
            records = entries(database)
            hashes = [key for tag, key, _ in records if tag == 4]
            counts = Counter(tag for tag, _, _ in records)
            assert receipt["association"] == "successful-vkCreateDevice" and receipt["closed"] is True
            assert receipt["coverage"] == "unverified"
            assert receipt["pid"] == profile["process"]["pid"]
            assert receipt["device_token"] == marker.parent.name
            assert receipt["profile_bytes"] == (marker.parent / "profile.json").stat().st_size
            assert receipt["database_bytes"] == database.stat().st_size
            assert receipt["database_entries"] == len(records)
            assert profile["synthetic"] is True and profile["complete"] is True
            assert profile["vkCreateDevice_result"] == 0 and profile["application"]["name"] == "cpu-fixture.exe"
            assert len(hashes) == 1 and counts[7] == 1 and counts[3] == 1
            row = expected[hashes[0]]
            assert profile["device"]["core_features"]["geometryShader"] == row["geometry"]
            app_hashes.update(key for tag, key, _ in records if tag == 0)
            associated.append(dict(device=receipt["device_token"], geometry=row["geometry"], shader=hashes[0]))
        if completed:
            # Different complete profiles deliberately collide under upstream's
            # selective application/feature hash; separate files remain correct.
            assert len(app_hashes) == 1
            assert len({row["shader"] for row in associated}) == expected_closed
        if name == "byte-limit":
            assert all(p.stat().st_size <= 64 for p in bound.glob("*/recording.foz"))
        if name == "entry-limit":
            assert all(len(entries(p)) <= 2 for p in bound.glob("*/recording.foz"))
        if name == "device-limit":
            assert len(list(raw.glob("*.json"))) <= 8
        if name in ("wrong-pid", "wrong-app", "no-bridge"):
            assert not list(raw.glob("*.json")) and not list(bound.iterdir())
        results.append(dict(name=name, passed=True, completed=len(completed),
                            same_upstream_selective_hash=bool(completed), associations=associated,
                            vulkan_loader_seen=False))
    summary = dict(schema=1, native_architecture=platform.machine(), tests=len(results), passed=len(results),
                   gpu_run=False, real_layers=True, driver="CPU dispatch doubles", synthetic_profiles=True,
                   cases=results)
    (output / "results.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
