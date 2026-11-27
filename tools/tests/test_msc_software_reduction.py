#!/usr/bin/env python3
"""GPU output check for software min/max reduction samplers (KosmicKrisp 0199).

Builds tools/tests/msc_software_reduction.c and its shader, then runs it
against one driver directory with the hardware's own GPU family and with
LIMEN_KK_GPU_FAMILY=8, the M1/M2 route: reduction samplers are created after
the pipeline, so the converter must build and adopt the emulation variant.
Native offscreen Vulkan only; outputs stay below a new build/results
directory. Assisted-by: LLM.
"""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[2]

# name, extra environment, converter expected (True, False or "refused"), late upgrade expected
CASES = [
    ("hardware", {}, True, None),
    ("family8", {"LIMEN_KK_GPU_FAMILY": "8"}, True, True),
    ("family8-no-custom-border", {"LIMEN_KK_GPU_FAMILY": "8", "TEST_NO_CUSTOM_BORDER": "1"}, True, True),
    ("family8-full-emulation", {"LIMEN_KK_GPU_FAMILY": "8", "LIMEN_KK_MSC_LEAN": "0"}, True, False),
    ("family8-msl", {"LIMEN_KK_GPU_FAMILY": "8", "LIMEN_KK_SHADER_COMPILER": "msl"}, False, False),
    # The A/B switch: the converter refuses again and the pipeline compiles as MSL.
    ("family8-switch-off", {"LIMEN_KK_GPU_FAMILY": "8", "LIMEN_KK_MSC_SOFTWARE_REDUCTION": "0"}, "refused", False),
]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", type=Path, required=True)
    parser.add_argument("--headers", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--pre-apple10-hardware", action="store_true",
                        help="the Mac itself is an M1-M4, where the family override does nothing")
    parser.add_argument("--driver-env", action="append", default=[], help="explicit runtime switch NAME=VALUE")
    args = parser.parse_args()
    out = args.out.resolve()
    if not out.is_relative_to((ROOT / "build/results").resolve()):
        parser.error("--out must be under build/results")
    out.mkdir(parents=True, exist_ok=False)
    driver = args.driver.resolve()
    shader = out / "msc_software_reduction.spv"
    subprocess.run(["glslangValidator", "-V", str(ROOT / "tools/tests/msc_software_reduction.comp"),
                    "-o", str(shader)], check=True, capture_output=True)
    binary = out / "msc_software_reduction"
    subprocess.run(["xcrun", "clang", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror",
                    "-I" + str(args.headers.resolve()), str(ROOT / "tools/tests/msc_software_reduction.c"),
                    "-L" + str(driver / "loader/lib"), "-Wl,-rpath," + str(driver / "loader/lib"),
                    "-lvulkan", "-o", str(binary)], check=True)
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_", "MTL_", "TEST_"))}
    base.update(DYLD_LIBRARY_PATH=f"{driver / 'lib'}:{driver / 'loader/lib'}", DYLD_PRINT_LIBRARIES="1",
                VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_METAL_CACHE_DIR="0", MESA_SHADER_CACHE_DISABLE="true",
                MESA_KK_EXPERIMENTAL="custom_border", LIMEN_KK_SHADER_COMPILER="msc",
                LIMEN_KK_MSC_LEAN="1", LIMEN_KK_MSC_OBSERVED="1", LIMEN_KK_MSC_PRUNE="1",
                LIMEN_KK_COMPILE_QOS="1", LIMEN_KK_FUTURE_WAIT_IDLE="1")
    for setting in args.driver_env:
        name, sep, value = setting.partition("=")
        if not sep or not name.startswith("LIMEN_KK_"):
            parser.error("--driver-env requires LIMEN_KK_NAME=VALUE")
        base[name] = value
    (out / "driver-environment.json").write_text(json.dumps({k: v for k, v in base.items() if k.startswith("LIMEN_KK_")}, indent=2) + "\n")
    rows, failed = [], False
    for name, extra, converter, upgrade in CASES:
        process = subprocess.run([str(binary), str(shader)], cwd=out, env={**base, **extra},
                                 capture_output=True, text=True, timeout=120)
        (out / f"{name}.stdout").write_text(process.stdout)
        (out / f"{name}.stderr").write_text(process.stderr)
        summaries = [json.loads(line) for line in process.stdout.splitlines()
                     if line.startswith("{") and '"summary"' in line]
        loaded = {Path(line.split("> ", 1)[1]).resolve() for line in process.stderr.splitlines()
                  if line.startswith("dyld[") and line.endswith("/libvulkan_kosmickrisp.dylib")}
        forced = re.search(r"^LIMEN_KK_GPU_FAMILY:hardware=(\d+) forced=(\d+)$", process.stderr, re.M)
        software = bool(forced) or "family8" not in name or args.pre_apple10_hardware
        msc = "LIMEN_KK_SHADER_COMPILER path=msc" in process.stderr
        msl = bool(re.search(r"path=(?:msl|failed)\b", process.stderr))
        upgrades = re.findall(r"^LIMEN_KK_MSC lean-upgrade .*mask=(0x[0-9a-f]+) .*complete=1$",
                              process.stderr, re.M)
        checks = {
            "runtime_verification": not re.search(r"LIMEN_KK_[^\n]*(?:mismatch|VERIFY_FAIL)", process.stderr, re.I),
            "exit": process.returncode == 0,
            "output": len(summaries) == 1 and summaries[0]["mismatches"] == 0 and summaries[0]["checked"] == 240,
            "driver": loaded == {(driver / "lib/libvulkan_kosmickrisp.dylib").resolve()},
            "family": software,
            "converter": ("reason=runtime sampler reduction may require MSL" in process.stderr and not msc)
                         if converter == "refused" else (msc and not msl) if converter else not msc,
            "upgrade": upgrade is None or bool(upgrades) == upgrade,
            "no-failed-upgrade": "lean-upgrade-failed" not in process.stderr,
        }
        row = dict(name=name, environment=extra, returncode=process.returncode, checks=checks,
                   summaries=summaries, upgrades=upgrades, forced_family=forced.group(0) if forced else None,
                   loaded_driver=sorted(map(str, loaded)))
        rows.append(row)
        print(json.dumps(row), flush=True)
        if not all(checks.values()):
            failed = True
            print("\n".join(process.stderr.splitlines()[-20:]), flush=True)
    (out / "results.json").write_text(json.dumps({"rows": rows, "all_passed": not failed}, indent=2) + "\n")
    if failed:
        raise SystemExit(1)
    print(f"PASS: {len(rows)} processes", flush=True)


if __name__ == "__main__":
    main()
