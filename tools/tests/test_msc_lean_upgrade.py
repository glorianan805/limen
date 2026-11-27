#!/usr/bin/env python3
"""GPU output regressions for late lean upgrades and update-after-bind admission.

Runs native offscreen Vulkan only. Outputs and compiler caches stay below a new
build/results directory. Supply the pre-0142 driver with --baseline to require
a failing control, rather than accepting a fixture which never exercised a late
emulation trigger. Assisted-by: LLM.
"""
import argparse
import datetime
import json
import os
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[2]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", type=Path, required=True)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--headers", type=Path, required=True)
    parser.add_argument("--shaders", type=Path, required=True)
    parser.add_argument("--vertex", type=Path)
    parser.add_argument("--fragment", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--matrix", action="store_true")
    parser.add_argument("--prune-emulation", action="store_true",
                        help="exercise removal of emulation unavailable to the logical device")
    parser.add_argument("--observed-emulation", action="store_true",
                        help="require lean UAB recording and submit-time re-encoding")
    parser.add_argument("--default-policy", action="store_true",
                        help="also require unset LEAN to use the repaired lean path")
    args = parser.parse_args()
    out = args.out.resolve()
    if not out.is_relative_to((ROOT / "build/results").resolve()):
        parser.error("--out must be under build/results")
    out.mkdir(parents=True, exist_ok=False)
    driver = args.driver.resolve()
    fixtures = {}
    for stem in ("msc_lean_late_objects", "msc_lean_update_after_record",
                 "msc_lean_graphics_lifetime"):
        binary = out / stem
        argv = ["xcrun", "clang", "-std=c11", "-O2", "-Wall", "-Wextra",
                "-I" + str(args.headers.resolve()), str(ROOT / "tools/tests" / (stem + ".c")),
                "-L" + str(driver / "loader/lib"), "-Wl,-rpath," + str(driver / "loader/lib"),
                "-lvulkan", "-o", str(binary)]
        build = subprocess.run(argv, capture_output=True, text=True)
        (out / (stem + ".build.log")).write_text(build.stdout + build.stderr)
        build.check_returncode()
        fixtures[stem] = binary
    result = {"started_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
              "scope": "GPU output correctness, no timing or gameplay claim", "rows": []}
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_", "MTL_"))}

    def run(name, selected_driver, fixture, arguments, lean, expect_failure=False,
            expect_upgrade=False, graphics=False):
        selected_driver = selected_driver.resolve()
        env = dict(base, DYLD_LIBRARY_PATH=str(selected_driver / "lib") + ":" +
                   str(selected_driver / "loader/lib"), DYLD_PRINT_LIBRARIES="1",
                   VK_DRIVER_FILES=str(selected_driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                   LIMEN_KK_METAL_CACHE_DIR="0", MESA_SHADER_CACHE_DISABLE="true",
                   MESA_KK_EXPERIMENTAL="custom_border",
                   LIMEN_KK_SHADER_COMPILER="msc", LIMEN_KK_MSC_COMPARE="1", LIMEN_KK_GPL="1",
                   LIMEN_KK_CACHE_LOG="1", LIMEN_KK_MSC_PRUNE=str(int(args.prune_emulation)),
                   LIMEN_KK_MSC_AUDIT="1")
        env.update(LIMEN_KK_MSC_OBSERVED=str(int(args.observed_emulation)),
                   LIMEN_KK_COMPILE_QOS=str(int(args.observed_emulation)))
        if args.observed_emulation:
            env.update(LIMEN_LEAN_TEST_DRAIN='1', LIMEN_KK_FUTURE_WAIT_IDLE='1')
            worker_logs = out / 'limen-diagnostics' / name
            worker_logs.mkdir(parents=True, mode=0o700)
            env['LIMEN_KK_MSC_WORKER_TEST_LOG_DIR'] = str(worker_logs)
        if name.startswith('uab-one-time'):
            env['LIMEN_UAB_ONE_TIME'] = '1'
        if name == 'teardown-unused':
            env['LIMEN_KK_TEST_REGISTER_HOLD_APP'] = 'limen-lean-update-after-record'
        if lean is not None:
            env["LIMEN_KK_MSC_LEAN"] = str(lean)
        argv = [str(fixtures[fixture]), *map(str, arguments)]
        try:
            process = subprocess.run(argv, cwd=out, env=env, capture_output=True,
                                     text=True, timeout=90)
            stdout, stderr, returncode = process.stdout, process.stderr, process.returncode
        except subprocess.TimeoutExpired as error:
            stdout = error.stdout or b""
            stderr = error.stderr or b""
            stdout = stdout.decode(errors="replace") if isinstance(stdout, bytes) else stdout
            stderr = stderr.decode(errors="replace") if isinstance(stderr, bytes) else stderr
            returncode = -999
        (out / (name + ".stdout")).write_text(stdout)
        (out / (name + ".stderr")).write_text(stderr)
        summaries = [json.loads(line) for line in stdout.splitlines()
                     if line.startswith("{") and json.loads(line).get("kind") == "summary"]
        upgrades = re.findall(r"^LIMEN_KK_MSC lean-upgrade .*complete=1$", stderr, re.M)
        loaded = {Path(line.split("> ", 1)[1]).resolve()
                  for line in stderr.splitlines() if line.startswith("dyld[") and "> " in line
                  and line.count("dyld[") == 1
                  and line.endswith("/libvulkan_kosmickrisp.dylib")}
        correct_driver = loaded == {(selected_driver / "lib/libvulkan_kosmickrisp.dylib").resolve()}
        strict = ("LIMEN_KK_SHADER_COMPILER path=msc" in stderr or
                  "LIMEN_KK_MSC linked-stages=2 dxil-converts=0 source-compiles=0" in stderr)
        strict = strict and not re.search(
            r"path=(?:msl|failed)\b|lean-upgrade-failed|LIMEN_GPL:(?:body-source-request=1|linked-bodies=2)", stderr)
        output_ok = ("MSC_LEAN_GRAPHICS_OK:" in stdout) if graphics else (
            len(summaries) == 1 and summaries[0]["mismatches"] == 0)
        if expect_failure:
            passed = returncode == 1 and len(summaries) == 1 and summaries[0]["mismatches"] > 0
        else:
            passed = returncode == 0 and output_ok and bool(upgrades) == expect_upgrade
        passed = bool(passed and correct_driver and strict)
        audits = [dict(x.split('=', 1) for x in line.split(':')[1:] if '=' in x)
                  for line in stderr.splitlines() if line.startswith('LIMEN_MSC_AUDIT:')]
        if args.prune_emulation:
            def allowed(record):
                border = int(record['custom-border-feature'])
                return border | ((border and int(record['sampler-minmax-feature'])) << 1) | (int(record['view-min-lod-feature']) << 2)
            passed = passed and bool(audits) and all(
                a['prune'] == '1' and not (int(a['emulation']) & ~allowed(a)) for a in audits)
        if args.observed_emulation and fixture == 'msc_lean_update_after_record' and lean != 0:
            passed = passed and 'LIMEN_MSC_SUBMIT:' in stderr and 'rerecord=1 recorded=0 current=1' in stderr
            passed = passed and any(a['uab'] == '1' and a['emulation'] == '0' for a in audits)
        if name == 'teardown-unused':
            passed = passed and 'phase=test-register-held' in stderr and 'phase=preparation-not-enqueued' in stderr
        row = dict(name=name, command=argv, returncode=returncode, passed=passed,
                   expected_failure=expect_failure, lean_setting=lean,
                   prune_emulation=args.prune_emulation,
                   observed_emulation=args.observed_emulation,
                   executed_stage_policy=audits,
                   loaded_driver=sorted(map(str, loaded)),
                   correct_driver=correct_driver, strict_msc=bool(strict), summaries=summaries,
                   upgrades=upgrades)
        result["rows"].append(row)
        (out / "results.json").write_text(json.dumps(result, indent=2) + "\n")
        print(json.dumps(row), flush=True)
        if not passed:
            print("\n".join(stderr.splitlines()[-24:]), flush=True)
            raise SystemExit(1)

    def compute_args(kind=0, separate=0, minlod=0, reduction=0):
        name = ("float", "uint", "sint")[kind] + ("-separate" if separate else "-combined") + ".spv"
        return [args.shaders.resolve() / name, kind, separate, minlod, reduction]

    if args.baseline:
        for name, fixture in (("late", "msc_lean_late_objects"),
                              ("uab", "msc_lean_update_after_record")):
            run("baseline-" + name, args.baseline, fixture, compute_args(), 1, expect_failure=True)
    for name, fixture in (("late", "msc_lean_late_objects"),
                          ("uab", "msc_lean_update_after_record")):
        run("full-" + name, driver, fixture, compute_args(), 0)
    variants = [(0, 0, 0, 0)]
    if args.matrix:
        variants = [(k, s, l, r) for k in range(3) for s in range(2) for l in range(2)
                    for r in ((0, 1, 2) if k == 0 else (0,))]
    for k, s, l, r in variants:
        run(f"late-k{k}-s{s}-l{l}-r{r}", driver, "msc_lean_late_objects",
            compute_args(k, s, l, r), 1, expect_upgrade=True)
    for k, s in ([(k, s) for k in range(3) for s in range(2)] if args.matrix else [(0, 0)]):
        run(f"uab-k{k}-s{s}", driver, "msc_lean_update_after_record", compute_args(k, s), 1,
            expect_upgrade=args.observed_emulation)
    if args.observed_emulation:
        run("uab-one-time", driver, "msc_lean_update_after_record", compute_args(), 1,
            expect_upgrade=True)
        run("teardown-unused", driver, "msc_lean_update_after_record", compute_args(2), 1,
            expect_upgrade=True)
    if args.default_policy:
        run("default-late", driver, "msc_lean_late_objects", compute_args(), None,
            expect_upgrade=True)
        run("default-uab", driver, "msc_lean_update_after_record", compute_args(), None,
            expect_upgrade=args.observed_emulation)
    if args.vertex and args.fragment:
        for mode in ("mono", "gpl", "gpl-lto"):
            run("graphics-" + mode, driver, "msc_lean_graphics_lifetime",
                [args.vertex.resolve(), args.fragment.resolve(), mode], 1,
                expect_upgrade=True, graphics=True)
    result["finished_utc"] = datetime.datetime.now(datetime.timezone.utc).isoformat()
    result["all_passed"] = True
    (out / "results.json").write_text(json.dumps(result, indent=2) + "\n")
    print(f"PASS: {len(result['rows'])} processes", flush=True)


if __name__ == "__main__":
    main()
