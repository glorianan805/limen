#!/usr/bin/env python3
"""Prepare or run the approved MSC B1 Warframe compiler-process experiment.

Preparation hashes inputs and writes a reviewable plan; it never loads a driver.
Run is for lane 0 after explicit user Quiet approval and candidate qualification.
"""
import argparse
from collections import Counter, defaultdict
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import signal
import statistics
import subprocess
import time
import uuid

from msc_fossilize_host import corpus_pipeline_classes, parse_result, verify_strict_path
from msc_host_common import verify_loaded_libraries
from msc_guest_profile import load_json, registry, validate_capture, verify_replay_profile

WORKERS = (1, 4, 8, 16)
ARMS = ("isolated-msc", "build17-msc", "msl")
PREFIX = "LIMEN_KK_MSC_WORKER_PROFILE "
FIELDS = {
    "startup": set("pid requested_qos before_load_ns driver_load_ns entry_lookup_ns helper_ns".split()),
    "ready": set("pid requested_qos converter_load_ns".split()),
    "parent": set(("pid worker thread start_ns serialize_ns acquire_ns roundtrip_ns "
                   "finalize_ns cleanup_ns total_ns request_bytes response_bytes ok stage").split()),
    "child": set(("pid sequence start_ns prepare_ns compile_ns encode_ns send_ns "
                  "service_ns request_bytes response_bytes ok sent stage").split()),
}


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def profile_records(text):
    records = []
    for line in text.splitlines():
        if PREFIX not in line:
            continue
        if not line.startswith(PREFIX):
            raise ValueError("interleaved profile record")
        tokens = line[len(PREFIX):].split()
        pairs = [token.split("=", 1) for token in tokens]
        if any(len(pair) != 2 for pair in pairs) or len({pair[0] for pair in pairs}) != len(pairs):
            raise ValueError("malformed or duplicate profile fields")
        record = dict(pairs)
        phase = record.pop("phase", None)
        if phase not in FIELDS or set(record) != FIELDS[phase]:
            raise ValueError(f"unknown or incomplete profile phase {phase}")
        if any(not re.fullmatch(r"\d+", value) for value in record.values()):
            raise ValueError("negative or non-integer profile value")
        record = {key: int(value) for key, value in record.items()}
        if record["pid"] <= 0:
            raise ValueError("missing process identity")
        record["phase"] = phase
        records.append(record)
    return records


def distribution(values):
    values = sorted(values)
    return dict(count=len(values), sum=sum(values),
                median=statistics.median(values) if values else None,
                p95=values[max(0, math.ceil(len(values) * .95) - 1)] if values else None,
                maximum=max(values) if values else None)


def parse_worker_profile(parent_text, worker_texts, parent_pid=None):
    """Reject partial traces. Each TLS worker has one outstanding request.

    Correlation uses worker PID, contiguous child sequence, caller identity,
    request order, shader stage, byte counts and compatible start timestamps.
    No inferred 'pure IPC' subtraction is reported: scheduling overlaps send.
    """
    parents = defaultdict(list)
    requests = Counter(int(pid) for pid in re.findall(
        r"^LIMEN_KK_MSC worker_request pid=(\d+) bytes=\d+$", parent_text, re.M))
    if sum(requests.values()) != parent_text.count("LIMEN_KK_MSC worker_request "):
        raise ValueError("interleaved or incomplete worker request marker")
    records = profile_records(parent_text)
    for row in records:
        if row["phase"] != "parent" or (parent_pid is not None and row["pid"] != parent_pid):
            raise ValueError("unexpected parent process or phase")
        if not row["ok"] == 1 or not row["worker"] or not row["thread"]:
            raise ValueError("failed or unidentified parent request")
        if sum(row[key] for key in ("serialize_ns", "acquire_ns", "roundtrip_ns",
                                   "finalize_ns", "cleanup_ns")) != row["total_ns"]:
            raise ValueError("inconsistent parent phase sum")
        parents[row["worker"]].append(row)
    if set(parents) != set(requests) or set(parents) != set(worker_texts):
        raise ValueError("parent, request and worker-file identities differ")
    all_children, startups, ready = [], [], []
    for pid, parent_rows in parents.items():
        if requests[pid] != len(parent_rows):
            raise ValueError("parent request count differs from trace count")
        if len({row["thread"] for row in parent_rows}) != 1:
            raise ValueError("worker shared by different calling threads")
        rows = profile_records(worker_texts[pid])
        if any(row["pid"] != pid or row["phase"] == "parent" for row in rows):
            raise ValueError("wrong worker identity or phase")
        boot = [row for row in rows if row["phase"] == "startup"]
        loaded = [row for row in rows if row["phase"] == "ready"]
        children = [row for row in rows if row["phase"] == "child"]
        if len(boot) != 1 or len(loaded) != 1 or len(children) != len(parent_rows):
            raise ValueError("missing or duplicate worker lifecycle/request records")
        if boot[0]["requested_qos"] != 17 or loaded[0]["requested_qos"] != 17:
            raise ValueError("helper main requested QoS is not Utility")
        if sum(boot[0][key] for key in ("before_load_ns", "driver_load_ns",
                                      "entry_lookup_ns")) != boot[0]["helper_ns"]:
            raise ValueError("inconsistent helper startup sum")
        previous_end = 0
        for sequence, (parent, child) in enumerate(zip(parent_rows, children), 1):
            if child["sequence"] != sequence or child["ok"] != 1 or child["sent"] != 1:
                raise ValueError("failed or out-of-order child request")
            if parent["start_ns"] < previous_end or parent["start_ns"] <= 0:
                raise ValueError("overlapping or invalid TLS request interval")
            previous_end = parent["start_ns"] + parent["total_ns"]
            if not parent["start_ns"] <= child["start_ns"] <= previous_end:
                raise ValueError("child request outside matching parent interval")
            if any(parent[key] != child[key] for key in ("request_bytes", "response_bytes", "stage")):
                raise ValueError("parent/child request context differs")
            if not parent["request_bytes"] or not parent["response_bytes"]:
                raise ValueError("empty successful request/response")
            if sum(child[key] for key in ("prepare_ns", "compile_ns", "encode_ns",
                                         "send_ns")) != child["service_ns"]:
                raise ValueError("inconsistent child phase sum")
        all_children.extend(children)
        startups.extend(boot)
        ready.extend(loaded)
    parent_rows = [row for rows in parents.values() for row in rows]
    events = [(row["start_ns"], 1) for row in parent_rows]
    events += [(row["start_ns"] + row["total_ns"], -1) for row in parent_rows]
    active = peak = 0
    for _, delta in sorted(events):
        active += delta
        peak = max(peak, active)
    metrics = {}
    for scope, rows, keys in (
        ("parent", parent_rows, ("serialize_ns", "acquire_ns", "roundtrip_ns",
                                "finalize_ns", "cleanup_ns", "total_ns")),
        ("child", all_children, ("prepare_ns", "compile_ns", "encode_ns", "send_ns", "service_ns")),
        ("startup", startups, ("before_load_ns", "driver_load_ns", "entry_lookup_ns", "helper_ns")),
        ("ready", ready, ("converter_load_ns",)),
    ):
        metrics[scope] = {key: distribution([row[key] for row in rows]) for key in keys}
    return dict(verified=True, requests=len(parent_rows), workers=len(parents),
                caller_threads=len({row["thread"] for row in parent_rows}),
                peak_concurrent_parent_requests=peak, nanoseconds=metrics,
                caveat="requested QoS and wall-clock phases; no effective-QoS or pure-IPC inference")


def make_rows(paths, repetitions=3, include_profile=True):
    """Pure scheduling/environment construction; no processes or filesystem work."""
    if repetitions < 1:
        raise ValueError("repetitions must be positive")
    output = Path(paths["output"])
    rows = []
    cycles = []
    for repetition in range(1, repetitions + 1):
        for index, workers in enumerate(WORKERS):
            offset = (repetition - 1 + index) % len(ARMS)
            for arm in ARMS[offset:] + ARMS[:offset]:
                cycles.append((arm, workers, repetition, False))
    if include_profile:
        cycles.extend(("isolated-msc", workers, 1, True) for workers in WORKERS)
    for arm, workers, repetition, profile in cycles:
        driver = Path(paths["build17_driver"] if arm == "build17-msc" else paths["isolated_driver"])
        mode = "msl" if arm == "msl" else "msc"
        cycle = f"{arm}-{workers}-r{repetition}" + ("-profile" if profile else "")
        nonce = "b1_" + uuid.uuid4().hex
        cache = output / "caches" / cycle
        for phase in ("cold", "warm"):
            name = cycle + "-" + phase
            env = dict(
                DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib",
                DYLD_PRINT_LIBRARIES="1", DYLD_INSERT_LIBRARIES=str(output / "metal-source-nonce.dylib"),
                VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_MSC_DYLIB=paths["converter"], LIMEN_KK_SHADER_COMPILER=mode,
                LIMEN_KK_MSC_COMPARE="1", LIMEN_KK_CACHE_LOG="1",
                MESA_KK_EXPERIMENTAL="custom_border", LIMEN_KK_GPL="1",
                MESA_SHADER_CACHE_DISABLE="false", MESA_SHADER_CACHE_MAX_SIZE="2G",
                MESA_SHADER_CACHE_DIR=str(cache / "mesa"),
                LIMEN_KK_METAL_CACHE_DIR=str(cache / "metal"),
                LIMEN_KK_MSC_COMPILE_NONCE=nonce, LIMEN_TEST_COLD_SOURCE_TAG=nonce,
                LIMEN_KK_MSC_WORKER_PROFILE="1" if profile else "0",
                LIMEN_KK_MSC_WORKER_TEST_LOG_DIR=str(output / name / "worker-logs"))
            rows.append(dict(name=name, arm=arm, mode=mode, driver=str(driver), workers=workers,
                             repetition=repetition, phase=phase, profile=profile, nonce=nonce,
                             cache=str(cache), environment=env,
                             command=[paths["replay"], "--num-threads", str(workers), paths["corpus"]]))
    return rows


def captured_profile(paths):
    if not all(paths.get(name) for name in ("guest_profile", "guest_registry")):
        raise RuntimeError("captured Warframe device profile and registry are required; prepare a new plan")
    capture = Path(paths["guest_profile"])
    pinned_registry = Path(paths["guest_registry"])
    validate_capture(load_json(capture), registry(pinned_registry), "warframe")
    return dict(capture=str(capture), capture_sha256=digest(capture),
                registry=str(pinned_registry), registry_sha256=digest(pinned_registry))


def input_files(root, paths):
    files = [Path(paths[name]) for name in
             ("replay", "corpus", "converter", "guest_profile", "guest_registry")]
    files += [root / name for name in (
        "tools/msc_worker_benchmark.py", "tools/msc_fossilize_host.py", "tools/msc_host_common.py",
        "tools/msc_address_inventory.py", "tools/msc_guest_profile.py",
        "tools/tests/metal_source_nonce.m", "tools/msc_compile_worker.c",
        "patches/kosmickrisp/0122-msc-worker-qos-and-profiling.patch")]
    for role in ("isolated_driver", "build17_driver"):
        driver = Path(paths[role])
        files += [driver / name for name in (
            "lib/libvulkan_kosmickrisp.dylib", "lib/libSPIRV-Tools.dylib",
            "loader/lib/libvulkan.dylib", "icd.d/kosmickrisp_mesa_icd.aarch64.json", "build.lock")]
        if role == "isolated_driver":
            files.append(driver / "bin/limen-msc-compile-worker")
    return files


def prepare(args, root):
    names = ("isolated_driver", "build17_driver", "converter", "replay", "corpus", "output",
             "guest_profile", "guest_registry")
    paths = {name: str(getattr(args, name).resolve()) for name in names}
    Path(paths["output"]).relative_to((root / "build/results").resolve())
    candidate = Path(paths["isolated_driver"])
    guest_profile = captured_profile(paths)
    pipeline_classes = corpus_pipeline_classes(paths["corpus"])
    expected = {kind: len(values) for kind, values in pipeline_classes.items()}
    pins, pending = {}, []
    for path in input_files(root, paths):
        if path.is_file():
            pins[str(path)] = digest(path)
        elif path.is_relative_to(candidate):
            pins[str(path)] = None
            pending.append(str(path))
        else:
            raise FileNotFoundError(path)
    lock = candidate / "build.lock"
    if lock.is_file():
        values = set(line.split("=", 1)[1] for line in lock.read_text().splitlines() if "=" in line)
        for source in (root / "tools/msc_compile_worker.c",
                       root / "patches/kosmickrisp/0122-msc-worker-qos-and-profiling.patch"):
            if digest(source) not in values:
                pending.append(f"candidate build.lock must attest {source}")
    plan = dict(schema=3, created_utc=datetime.now(timezone.utc).isoformat(), paths=paths,
                candidate_identity_pending=pending, sha256=pins, expected=expected,
                corpus_pipeline_classes=dict(Counter(
                    value for values in pipeline_classes.values() for value in values.values())),
                quiet_approval="NOT GRANTED BY PREPARATION",
                required_before_run=["lane 0 candidate output qualification",
                                     "explicit user idle/Quiet approval", "no VM of any kind, including Colima",
                                     "no competing build or benchmark", "at least 100 GiB free"],
                measurement="recorded pipeline creation only; no draw, dispatch, pixels or game frames",
                features="exact captured Warframe vkCreateDevice features and extensions; pinned private replay required",
                guest_profile=guest_profile,
                limits_policy="guest core limits captured; native host limits remain actual; differences are reported",
                queue_policy="native graphics queue for pipeline creation; captured guest queue topology is not recreated",
                source_comparison="build17 differs in correctness patches; delta is not pure process overhead",
                cold="unique source/entry nonce and empty private Mesa/Metal caches; OS caches not purged",
                warm="fresh process, same nonce and private caches; no persisted Vulkan pipeline cache",
                speed_acceptance="all selected creation objects succeed; three 16-worker cold/warm pairs; MSC/MSL median wall ratio <=0.90 and every paired ratio <1.0",
                coverage_acceptance="strict MSC >=95% in every populated creation-object class (graphics libraries, executable graphics, compute); speed additionally requires identical full successful work",
                coverage_limit="creation objects are not native shader conversion coverage; unreconciled counters yield no fraction",
                profiling="separate final batch; excluded from speed acceptance",
                rows=make_rows(paths, args.repetitions, not args.no_profile))
    args.plan.parent.mkdir(parents=True, exist_ok=True)
    with args.plan.open("x") as stream:
        json.dump(plan, stream, indent=2)
        stream.write("\n")
    print(json.dumps(dict(plan=str(args.plan), rows=len(plan["rows"]), pending=pending,
                         executed=False)))
    return 0


def preflight(root, destination):
    free = shutil.disk_usage(root).free
    processes = subprocess.run(["/bin/ps", "-axo", "pid=,comm="], capture_output=True,
                               text=True, check=True, timeout=10).stdout
    destination.write_text(processes)
    vm_pattern = re.compile(r"(qemu-system-|limen-vmm|VirtualBoxVM|vmware-vmx|"
                            r"Virtualization\.VirtualMachine|com\.docker\.virtualization|"
                            r"limactl.*hostagent)", re.I)
    found = [line for line in processes.splitlines() if vm_pattern.search(line)]
    if free < 100 * 1024 ** 3 or found:
        raise RuntimeError(f"Quiet preflight blocked: free_bytes={free}, possible_vms={found}")
    return dict(free_bytes=free, possible_vm_processes=found,
                limit="process-name screening is additional to lane 0's complete VM inventory")


def execute_row(row, root, output, pipeline_classes, guest_profile):
    directory = output / row["name"]
    directory.mkdir()
    logs = directory / "worker-logs"
    logs.mkdir()
    host = preflight(root, directory / "processes.before.txt")
    cache = Path(row["cache"])
    if row["phase"] == "cold":
        cache.mkdir(parents=True, exist_ok=False)
    elif not cache.is_dir():
        raise RuntimeError("warm phase has no completed cold cache")
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_", "FOSSILIZE_"))}
    env.update(row["environment"])
    with (directory / "stdout.txt").open("w") as stdout, (directory / "stderr.txt").open("w") as stderr:
        started = time.monotonic()
        process = subprocess.Popen(row["command"], env=env, stdout=stdout, stderr=stderr,
                                   start_new_session=True)
        try:
            code = process.wait(timeout=1800)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGTERM)
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=5)
            code = "timeout"
        wall = time.monotonic() - started
    text = (directory / "stderr.txt").read_text(errors="replace")
    worker_texts = {int(path.stem.split("-")[1]): path.read_text(errors="replace")
                    for path in logs.glob("worker-*.stderr")}
    combined = text + "\n" + "\n".join(worker_texts.values())
    expected = {kind: len(values) for kind, values in pipeline_classes.items()}
    parsed = parse_result(combined, expected, pipeline_classes)
    replay_profile = verify_replay_profile(text, guest_profile["capture_sha256"], "warframe")
    loader = verify_loaded_libraries(combined, row["driver"],
                                    row["environment"]["LIMEN_KK_MSC_DYLIB"], row["mode"])
    strict = row["mode"] != "msc" or verify_strict_path(parsed)
    profile = None
    profile_error = None
    try:
        if row["profile"]:
            profile = parse_worker_profile(text, worker_texts, process.pid)
        elif PREFIX in combined:
            raise ValueError("profiling unexpectedly enabled in speed batch")
    except ValueError as error:
        profile_error = str(error)
    request_pids = set(int(pid) for pid in re.findall(
        r"^LIMEN_KK_MSC worker_request pid=(\d+) bytes=\d+$", text, re.M))
    workers_loaded = request_pids == set(worker_texts)
    if row["arm"] == "isolated-msc" and row["phase"] == "cold":
        workers_loaded &= bool(request_pids)
    elif row["arm"] != "isolated-msc":
        workers_loaded &= not request_pids and not worker_texts
    for pid, worker_text in worker_texts.items():
        for path in (Path(row["driver"]) / "lib/libvulkan_kosmickrisp.dylib",
                     Path(row["environment"]["LIMEN_KK_MSC_DYLIB"])):
            lines = [line for line in worker_text.splitlines() if line.startswith(f"dyld[{pid}]:")]
            workers_loaded &= any(line.rstrip().endswith(" " + str(path.resolve())) for line in lines)
    fraction = parsed["minimum_class_creation_fraction"]
    coverage_gate = strict and replay_profile["verified"] and fraction is not None and fraction >= .95
    nonce = f"LIMEN_TEST_COLD_SOURCE:tag={row['nonce']}:" in combined
    no_failed_worker = not any(marker in combined for marker in (
        "LIMEN_KK_MSC worker_failed ", "LIMEN_KK_MSC worker_qos_failed "))
    complete = (code == 0 and parsed["creation_success"] and loader["verified"]
                and strict and coverage_gate and nonce and workers_loaded and no_failed_worker and not profile_error)
    return dict(**row, exit=code, wall_seconds=wall, host=host, **parsed, loader=loader,
                strict_path_verified=strict, nonce_hook=nonce, workers_loaded=workers_loaded,
                worker_count=len(worker_texts), worker_profile=profile, profile_error=profile_error,
                coverage_gate=coverage_gate, guest_profile=replay_profile,
                guest_limit_differences=[line for line in text.splitlines()
                                         if line.startswith("LIMEN_MSC_GUEST_LIMIT_DIFFERENCE ")],
                complete=complete, speed_eligible=complete and not row["profile"])


def speed_summary(results):
    eligible = [row for row in results if row["speed_eligible"] and row["workers"] == 16]
    summary = {}
    for phase in ("cold", "warm"):
        arms = {arm: {row["repetition"]: row["wall_seconds"] for row in eligible
                      if row["phase"] == phase and row["arm"] == arm} for arm in ARMS}
        if len(arms["msl"]) < 3 or any(set(value) != set(arms["msl"]) for value in arms.values()):
            summary[phase] = dict(accepted=False, reason="missing three complete paired 16-worker repetitions")
            continue
        medians = {arm: statistics.median(value.values()) for arm, value in arms.items()}
        ratios = [arms["isolated-msc"][r] / arms["msl"][r] for r in arms["msl"]]
        ratio = medians["isolated-msc"] / medians["msl"]
        summary[phase] = dict(median_wall_seconds=medians, isolated_msc_to_msl=ratio,
                              paired_ratios=ratios, accepted=ratio <= .90 and max(ratios) < 1.0)
    return summary


def run(args, root):
    if not args.quiet_approved or not args.approval_note:
        raise RuntimeError("lane 0 needs explicit user Quiet approval and its recorded note")
    plan = json.loads(args.plan.read_text())
    if plan["candidate_identity_pending"]:
        raise RuntimeError("candidate identity pending; prepare a new plan after F1 qualification")
    for path, expected in plan["sha256"].items():
        if expected is None or digest(path) != expected:
            raise RuntimeError(f"pinned input changed: {path}")
    guest_profile = captured_profile(plan["paths"])
    if plan.get("guest_profile") != guest_profile:
        raise RuntimeError("captured guest profile differs from plan; prepare a new plan")
    pipeline_classes = corpus_pipeline_classes(plan["paths"]["corpus"])
    expected = {kind: len(values) for kind, values in pipeline_classes.items()}
    if plan.get("expected") != expected:
        raise RuntimeError("corpus denominator differs from plan; prepare a new plan")
    output = Path(plan["paths"]["output"])
    output.relative_to((root / "build/results").resolve())
    output.mkdir(parents=True, exist_ok=False)
    shutil.copyfile(args.plan, output / "plan.json")
    (output / "approval.json").write_text(json.dumps(dict(note=args.approval_note,
        recorded_utc=datetime.now(timezone.utc).isoformat()), indent=2) + "\n")
    preflight(root, output / "processes.initial.txt")
    nonce_source = root / "tools/tests/metal_source_nonce.m"
    nonce = output / "metal-source-nonce.dylib"
    command = ["/usr/bin/clang", "-arch", "arm64", "-O2", "-fobjc-arc", "-dynamiclib",
               str(nonce_source), "-framework", "Foundation", "-framework", "Metal", "-o", str(nonce)]
    subprocess.run(command, check=True, timeout=60)
    (output / "nonce-build.json").write_text(json.dumps(dict(command=command, sha256=digest(nonce)), indent=2) + "\n")
    results = []
    for row in plan["rows"]:
        result = execute_row(row, root, output, pipeline_classes, guest_profile)
        results.append(result)
        (output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
        print(json.dumps({key: result[key] for key in (
            "name", "complete", "wall_seconds", "creation_object_fraction",
            "minimum_class_creation_fraction", "worker_count", "profile_error")}), flush=True)
        if not result["complete"]:
            return 1
    summary = speed_summary(results)
    (output / "speed-summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    return 0 if all(row["accepted"] for row in summary.values()) else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    prep = sub.add_parser("prepare", help="hash inputs and write plan; no driver or benchmark execution")
    for name in ("isolated-driver", "build17-driver", "converter", "replay", "corpus", "output", "plan",
                 "guest-profile", "guest-registry"):
        prep.add_argument("--" + name, required=True, type=Path)
    prep.add_argument("--repetitions", type=int, default=3)
    prep.add_argument("--no-profile", action="store_true")
    execute = sub.add_parser("run", help="lane 0 only, after explicit user Quiet approval")
    execute.add_argument("--plan", required=True, type=Path)
    execute.add_argument("--quiet-approved", action="store_true")
    execute.add_argument("--approval-note")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    return prepare(args, root) if args.action == "prepare" else run(args, root)


if __name__ == "__main__":
    raise SystemExit(main())
