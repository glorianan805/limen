#!/usr/bin/env python3
"""CPU-only native proof of the production MSC spawn/TLS path; no shader work."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess


TARGETS = {
    "src/kosmickrisp/vulkan/kk_msc_worker.h",
    "src/kosmickrisp/vulkan/kk_msc_worker_transport.h",
}
PATCHES = (
    "0095-msc-isolated-compilation.patch",
    "0120-msc-worker-fault-containment.patch",
    "0121-msc-worker-validate-rejection.patch",
    "0122-msc-worker-qos-and-profiling.patch",
)


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def apply_worker_sections(patch, tree):
    selected = []
    for section in re.split(r"(?=^diff --git )", patch.read_text(), flags=re.M):
        match = re.match(r"diff --git a/(\S+) b/(\S+)\n", section)
        if match and match[1] == match[2] and match[2] in TARGETS:
            selected.append(section)
    if not selected:
        raise RuntimeError(f"no worker sections in {patch}")
    applied = subprocess.run(
        ["/usr/bin/patch", "-p1", "-F", "0", "--batch", "--forward"],
        cwd=tree, input="".join(selected), capture_output=True, text=True, timeout=15)
    if applied.returncode or re.search(r"\boffset\b|\bfuzz\b", applied.stdout):
        raise RuntimeError(f"non-exact application: {patch}\n{applied.stdout}{applied.stderr}")
    return applied.stdout + applied.stderr


def prefix(header):
    boundary = "\nstatic uint32_t\nmsc_worker_fault_requested(void)\n"
    if header.count(boundary) != 1:
        raise RuntimeError("production spawn-prefix boundary changed")
    return header.split(boundary)[0] + "\n#endif\n"


def build(command, output):
    result = subprocess.run(command, capture_output=True, text=True, timeout=60)
    output.write_text(result.stdout + result.stderr)
    if result.returncode:
        raise RuntimeError(f"build failed: {command}\n{result.stderr}")


def native_run(command, env):
    process = subprocess.Popen(command, env=env, stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE, text=True, start_new_session=True)
    try:
        stdout, stderr = process.communicate(timeout=30)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGTERM)
        try:
            stdout, stderr = process.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            stdout, stderr = process.communicate(timeout=5)
        raise RuntimeError(f"owned probe timed out: {stdout}\n{stderr}")
    return process.returncode, stdout, stderr


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    output = args.output.resolve()
    output.relative_to((root / "build/results").resolve())
    output.mkdir(parents=True, exist_ok=False)
    tree = output / "source"
    (tree / "src/kosmickrisp/vulkan").mkdir(parents=True)
    headers = tree / "src/kosmickrisp/vulkan"
    patch_logs = []
    for name in PATCHES:
        patch_logs.append(apply_worker_sections(root / "patches/kosmickrisp" / name, tree))
        if name.startswith("0121-"):
            baseline = (headers / "kk_msc_worker.h").read_text()
    candidate = (headers / "kk_msc_worker.h").read_text()
    (output / "patch-application.txt").write_text("".join(patch_logs))
    # Confirm the deadline still includes serialization and request framing is unchanged.
    body = candidate.split("msc_compile_isolated(", 1)[1].split("kk_msc_worker_run(", 1)[0]
    if not body.index("msc_worker_deadline()") < body.index("nir_serialize("):
        raise RuntimeError("deadline moved after serialization")
    if "blob_write_uint32(&request, 2);" not in body:
        raise RuntimeError("worker wire protocol changed")
    source = root / "tools/tests/msc_worker_process_probe.m"
    helper_source = output / "msc_compile_worker.c"
    shutil.copyfile(root / "tools/msc_compile_worker.c", helper_source)
    launcher = output / "launcher"
    base_command = ["/usr/bin/clang", "-arch", "arm64", "-O2", "-std=c11",
                    "-Wall", "-Wextra", "-Werror"]
    commands = []
    command = base_command + ["-DPROBE_LAUNCHER", str(source), "-o", str(launcher)]
    commands.append(command)
    build(command, output / "launcher.build.txt")
    results = []
    variants = [("assertions-on", [], candidate, False),
                ("assertions-off", ["-DNDEBUG"], candidate, False),
                ("qos-eperm", ["-DPROBE_QOS_ERROR=EPERM"], candidate, True),
                ("qos-enotsup", ["-DPROBE_QOS_ERROR=ENOTSUP"], candidate, True),
                ("baseline-without-qos", ["-DPROBE_BASELINE"], baseline, False)]
    for label, definitions, header, unavailable in variants:
        variant = output / label
        for subdir in ("include", "lib", "bin"):
            (variant / subdir).mkdir(parents=True)
        (variant / "include/msc_worker_spawn_prefix.h").write_text(prefix(header))
        shutil.copyfile(headers / "kk_msc_worker_transport.h",
                        variant / "include/kk_msc_worker_transport.h")
        driver = variant / "lib/libmsc_worker_probe.dylib"
        helper = variant / "bin/limen-msc-compile-worker"
        command = base_command + definitions + [
            "-fblocks", "-fobjc-arc", "-dynamiclib", "-framework", "Foundation",
            "-I" + str(variant / "include"), str(source), "-o", str(driver)]
        commands.append(command)
        build(command, variant / "driver.build.txt")
        command = base_command + definitions[:1] * (label == "assertions-off") + [
            str(helper_source), "-o", str(helper)]
        commands.append(command)
        build(command, variant / "helper.build.txt")
        cases = [(n, False) for n in (1, 4, 8, 16)]
        if label == "assertions-on":
            cases.append((16, True))
        if unavailable:
            cases = [(16, False)]
        if label == "baseline-without-qos":
            cases = [(1, False)]
        for count, profile in cases:
            case = variant / f"callers-{count}-profile-{int(profile)}"
            logs = case / "worker-logs"
            logs.mkdir(parents=True)
            env = {k: v for k, v in os.environ.items()
                   if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))}
            env.update(DYLD_PRINT_LIBRARIES="1",
                       LIMEN_KK_MSC_WORKER_TEST_LOG_DIR=str(logs))
            if profile:
                env["LIMEN_KK_MSC_WORKER_PROFILE"] = "1"
            command = [str(launcher), str(driver), str(count), str(int(unavailable))]
            code, stdout, stderr = native_run(command, env)
            (case / "stdout.txt").write_text(stdout)
            (case / "stderr.txt").write_text(stderr)
            row = json.loads(stdout)
            child_logs = list(logs.glob("worker-*.stderr"))
            row.update(variant=label, profile=profile, exit=code, command=command,
                       diagnostic_scope="CPU mock driver; no converter or GPU")
            row["loaded_mock_driver_verified"] = (
                len(child_logs) == (0 if unavailable else count) and
                all(any(line.rstrip().endswith(str(driver)) and line.startswith("dyld[")
                        for line in path.read_text().splitlines()) for path in child_logs))
            all_stderr = stderr + "".join(path.read_text() for path in child_logs)
            row["converter_absent"] = "libmetalirconverter" not in all_stderr
            traces = re.findall(r"^LIMEN_KK_MSC_WORKER_PROFILE (.+)$", all_stderr, re.M)
            row["profile_records"] = len(traces)
            row["profile_switch_verified"] = (
                all("phase=startup " in line and "requested_qos=17 " in line for line in traces)
                and len(traces) == (count if profile else 0))
            red = label == "baseline-without-qos"
            row["expected_red"] = red
            row["passed"] = (
                (code == 1 and row["errors"] == 4 if red else code == 0 and row["errors"] == 0)
                and row["loaded_mock_driver_verified"] and row["converter_absent"]
                and row["profile_switch_verified"])
            results.append(row)
            (output / "results.partial.json").write_text(json.dumps(results, indent=2) + "\n")
            if not row["passed"]:
                raise RuntimeError(f"probe failed: {case}\n{json.dumps(row)}\n"
                                   + "\n".join(line for line in stderr.splitlines()
                                               if not line.startswith("dyld[")))
    inputs = [source, Path(__file__).resolve(), root / "tools/msc_compile_worker.c",
              helper_source, headers / "kk_msc_worker.h", headers / "kk_msc_worker_transport.h",
              *[root / "patches/kosmickrisp" / name for name in PATCHES]]
    report = dict(passed=True, gpu_work=False, converter_work=False, performance_claim=False,
                  production_scope="unchanged spawn/TLS prefix plus transport; actual native helper",
                  excluded="no NIR serialization, converter call, AIR finalization or GPU execution",
                  checks=sum(row["checks"] for row in results if not row["expected_red"]),
                  workers=sum(row["spawn_calls"] for row in results if not row["expected_red"]),
                  commands=commands, results=results,
                  sha256={str(path): sha256(path) for path in inputs})
    (output / "results.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({k: v for k, v in report.items()
                      if k not in ("commands", "results", "sha256")}))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
