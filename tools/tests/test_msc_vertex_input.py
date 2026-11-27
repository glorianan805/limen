#!/usr/bin/env python3
"""Expected-pixel controls for native MSC vertex pulling and backend transitions.
Assisted-by: LLM. Self-authored shader inputs only.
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

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_compiler_selection, verify_loaded_libraries


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "fixture", "output"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--skip-zero-stride", action="store_true",
                   help="Only for the intermediate pre-stride-repair generation")
    p.add_argument("--signed16", action="store_true", help="Also test negative16-bit vertex format sign extension")
    p.add_argument("--partial-position", action="store_true",
                   help="Also test conditional Z stores with a separately written W")
    p.add_argument("--gpl-separated", action="store_true",
                   help="Use four separate GPL libraries for the GPL output controls")
    p.add_argument("--runtime-layout", action="store_true",
                   help="LIMEN_KK_MSC_STATIC_VERTEX=0: vertex bodies read their layout at run time")
    p.add_argument("--legacy-admission", action="store_true",
                   help="Reproduce the committed build11 guard, before native vertex pulling")
    p.add_argument("--driver-env", action="append", default=[], help="explicit runtime switch NAME=VALUE")
    a = p.parse_args()
    driver, converter, fixture, output = [
        getattr(a, name).resolve() for name in ("driver", "converter", "fixture", "output")]
    output.mkdir(parents=True, exist_ok=False)
    executable = fixture / "msc-vertex-robustness"
    base = {k: v for k, v in os.environ.items()
            if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_KK_", "LIMEN_TEST_"))}
    base.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib",
                DYLD_PRINT_LIBRARIES="1",
                VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                LIMEN_KK_MSC_DYLIB=str(converter),
                LIMEN_KK_CACHE_LOG="1", LIMEN_KK_GPL="1",
                LIMEN_KK_MSC_VERTEX_LOG="1",
                MESA_SHADER_CACHE_DISABLE="false")
    for setting in a.driver_env:
        name, sep, value = setting.partition("=")
        if not sep or not name.startswith("LIMEN_KK_"):
            p.error("--driver-env requires LIMEN_KK_NAME=VALUE")
        base[name] = value
    if a.runtime_layout:
        base["LIMEN_KK_MSC_STATIC_VERTEX"] = "0"
    files = [driver / "lib/libvulkan_kosmickrisp.dylib", driver / "build.lock",
             converter, executable, fixture / "build-manifest.json", Path(__file__).resolve(),
             Path(__file__).resolve().parents[1] / "msc_host_common.py",
             *sorted(fixture.glob("*.spv"))]
    inputs = {
        "scope": "Same-command-buffer full/range-or-null/full vertex color output; guard tile; explicit fixture-only feature profiles",
        "default_stride": 16, "attribute_offset": 16, "binding_offset": 16,
        "full_binding_range": 64, "short_binding_range": 16, "buffer_size": 128,
        "environment": {k: v for k, v in base.items()
                        if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))},
        "sha256": {str(f): hashlib.sha256(f.read_bytes()).hexdigest() for f in files},
        "skip_zero_stride": a.skip_zero_stride,
        "legacy_admission": a.legacy_admission,
        "signed16": a.signed16,
        "gpl_separated": a.gpl_separated,
        "ordinary_cts_and_fossilize_profiles_changed": False,
    }
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    rows = []

    def run(mode, profile, *, normal=False, no_input=False, gpl=False,
            zero_stride=False, warm=False, signed16=False, partial_position=False,
            depth_clip=False, negative_depth=False):
        strict = mode == "msc" and not normal
        reject_creation = a.legacy_admission and strict and profile in ("range", "null") and not no_input
        reject_override = a.legacy_admission and strict and profile == "override" and not no_input
        tag = "-".join([mode, profile] + (["normal"] if normal else []) +
                       (["no-input"] if no_input else []) + (["gpl-separated" if a.gpl_separated else "gpl"] if gpl else []) +
                       (["zero-stride"] if zero_stride else []) + (["warm"] if warm else []) +
                       (["signed16"] if signed16 else []) +
                       (["partial-position"] if partial_position else []) +
                       (["clip-feature"] if depth_clip else []) +
                       (["negative-depth"] if negative_depth else []))
        env = dict(base, LIMEN_KK_SHADER_COMPILER=mode,
                   LIMEN_KK_MSC_COMPARE="0" if normal else "1",
                   MESA_SHADER_CACHE_DIR=str(output / mode / "mesa"),
                   LIMEN_KK_METAL_CACHE_DIR=str(output / mode / "metal"))
        args = [str(fixture / "msc-depth-clip-control" if depth_clip else executable)]
        if negative_depth:
            args += ["--negative-one-to-one"]
        args += [str(fixture / ("negative-depth.vert.spv" if negative_depth else
                               "partial-position.vert.spv" if partial_position else
                               "signed16.vert.spv" if signed16 else
                               "no-input.vert.spv" if no_input else "active.vert.spv")),
                str(fixture / "color.frag.spv"), profile]
        args += ["--no-input"] if no_input else []
        args += ["--gpl-separated" if a.gpl_separated else "--gpl"] if gpl else []
        args += ["--zero-stride"] if zero_stride else []
        args += ["--signed16"] if signed16 else []
        args += ["--expect-cache-rejection"] if reject_override else []
        child = subprocess.Popen(args, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            stdout, stderr = child.communicate(timeout=45)
        except subprocess.TimeoutExpired:
            child.kill()
            child.communicate()
            raise
        proc = subprocess.CompletedProcess(args, child.returncode, stdout, stderr)
        (output / (tag + ".stdout")).write_text(proc.stdout)
        (output / (tag + ".stderr")).write_text(proc.stderr)
        pixels = json.loads(proc.stdout) if proc.stdout.strip() else {}
        loaded = verify_loaded_libraries(proc.stderr, driver, converter, mode, parent_pid=child.pid)
        paths = Counter(re.findall(r"LIMEN_KK_SHADER_COMPILER path=(\S+)", proc.stderr))
        evidence = verify_compiler_selection(proc.stderr)
        selected_msc = bool(paths.get("msc") or evidence["msc_gpl_links"])
        selected_msl = bool(paths.get("msl") or evidence["msl_gpl_body_requests"] or evidence["msl_gpl_links"])
        reason = ("runtime null vertex input requires MSL" if profile == "null"
                  else "robust vertex input requires MSL")
        profile_ok = (pixels.get("profile") == profile and
                      pixels.get("no_input") == no_input and pixels.get("gpl") == gpl and
                      pixels.get("signed16", False) == signed16)
        if reject_creation:
            success = (proc.returncode == 1 and not pixels and loaded["verified"] and
                       paths.get("failed", 0) > 0 and not selected_msl and
                       reason in proc.stderr)
            after = proc.stderr.split("MSC_VERTEX_PIPELINE first=begin", 1)[-1]
            success = success and (gpl or "LIMEN_KK_MSC_CACHE kind=" not in after)
        else:
            success = (proc.returncode == 0 and loaded["verified"] and profile_ok and
                       pixels.get("pixels_checked") == 1024 and
                       pixels.get("channel_mismatches") == 0)
            if mode == "msl":
                success = success and not selected_msc and not paths.get("failed")
            if mode == "msc":
                if reject_override:
                    success = (success and paths.get("failed", 0) > 0 and
                               not selected_msl and selected_msc and
                               pixels.get("robust_override_result") != 0 and reason in proc.stderr)
                    override_part = proc.stderr.split(
                        "MSC_VERTEX_PIPELINE robust_override=begin\n", 1)[-1].split(
                        "MSC_VERTEX_PIPELINE robust_override=result:", 1)[0]
                    success = success and (gpl or "LIMEN_KK_MSC_CACHE kind=" not in override_part)
                elif a.legacy_admission and normal and profile in ("range", "null", "override") and not no_input:
                    success = (success and selected_msl and
                               not paths.get("failed") and reason in proc.stderr)
                    if profile == "override":
                        success = success and selected_msc
                else:
                    success = (success and evidence["verified"] and not selected_msl and
                               not paths.get("failed") and pixels.get("robust_override_result") == 0)
            if gpl and a.gpl_separated and not reject_override:
                parts = re.findall(r"MSC_VERTEX_GPL_LIBRARY_BEGIN part=(\d+) flags=(\d+)", proc.stderr)
                expected_parts = [("0", "1"), ("1", "2"), ("2", "4"), ("3", "8")]
                success = (success and bool(parts) and len(parts) % 4 == 0 and
                           all(parts[i:i + 4] == expected_parts for i in range(0, len(parts), 4)))
            if zero_stride and mode == "msc" and not warm:
                app = proc.stderr.split("MSC_VERTEX_PIPELINE first=begin", 1)[-1]
                if a.legacy_admission:
                    success = success and "LIMEN_METAL_CACHE:kind=render:archive-hit=0:" in app
                elif a.runtime_layout:
                    success = (success and app.count("LIMEN_KK_MSC_CACHE kind=air result=hit ") >= 2 and
                               "LIMEN_KK_MSC_CACHE kind=dxil result=miss " not in app and
                               "LIMEN_METAL_CACHE:kind=render:archive-hit=1:" in app)
                else:
                    # A pipeline's layout is folded into its vertex body: the new layout
                    # converts one new vertex body and reuses the fragment body.
                    success = (success and app.count("LIMEN_KK_MSC_CACHE kind=air result=miss ") == 1 and
                               app.count("LIMEN_KK_MSC_CACHE kind=air result=hit ") >= 1)
            if warm:
                app = proc.stderr.split("MSC_VERTEX_PIPELINE first=begin", 1)[-1]
                success = (success and app.count("LIMEN_KK_MSC_CACHE kind=air result=hit ") >= 2 and
                           "LIMEN_METAL_CACHE:kind=render:archive-hit=1:" in app)
        runtime_verification = not re.search(r"LIMEN_KK_[^\n]*(?:mismatch|VERIFY_FAIL)", proc.stderr, re.I)
        success = success and runtime_verification
        row = {"runtime_verification": runtime_verification, "tag": tag, "pid": child.pid, "mode": mode, "normal_request": normal,
               "command": args, "exit": proc.returncode, "pixels": pixels,
               "loader": loaded, "compiler_paths": dict(paths), "compiler_evidence": evidence,
               "vertex_metadata_uploads": proc.stderr.count("LIMEN_KK_MSC_VERTEX metadata=upload "),
               "vertex_metadata_reuses": proc.stderr.count("LIMEN_KK_MSC_VERTEX metadata=reuse"),
               "expected_creation_rejection": reject_creation,
               "expected_override_rejection": reject_override,
               "gpl": gpl, "gpl_separated": gpl and a.gpl_separated,
               "zero_stride": zero_stride, "warm": warm, "signed16": signed16,
               "partial_position": partial_position, "depth_clip": depth_clip,
               "negative_depth": negative_depth,
               "cross_layout_cache_reuse": zero_stride and mode == "msc" and
                   not warm and not a.legacy_admission and a.runtime_layout,
               "success": bool(success)}
        rows.append(row)
        (output / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
        print(json.dumps({k: row[k] for k in
                          ("tag", "exit", "pixels", "compiler_paths", "success")}), flush=True)
        assert success, (tag, proc.returncode, proc.stderr[-2400:])

    if a.partial_position:
        for mode in ("msl", "msc"):
            run(mode, "valid", partial_position=True)
            run(mode, "valid", partial_position=True, gpl=True)
        for negative_depth in (False, True):
            run("msc", "valid", partial_position=True, depth_clip=True,
                negative_depth=negative_depth)
            run("msc", "valid", partial_position=True, depth_clip=True,
                negative_depth=negative_depth, gpl=True)
    for profile in ("valid", "range", "null", "override", "disabled"):
        run("msl", profile)
        if profile in ("range", "null", "override"):
            run("msc", profile, normal=True)
        run("msc", profile)
    for profile in ("valid", "range", "override"):
        run("msl", profile, gpl=True)
        if profile in ("range", "override"):
            run("msc", profile, normal=True, gpl=True)
        run("msc", profile, gpl=True)
    run("msc", "range", no_input=True)
    run("msc", "null", no_input=True)
    run("msc", "valid", warm=True)
    if not a.skip_zero_stride:
        run("msl", "valid", zero_stride=True)
        run("msc", "valid", zero_stride=True)
        run("msc", "valid", zero_stride=True, warm=True)
    if a.signed16:
        for profile in ("valid", "range", "null"):
            run("msl", profile, signed16=True)
            run("msc", profile, signed16=True)
    summary = {
        "processes": len(rows), "successful_controls": sum(row["success"] for row in rows),
        "positive_output_processes": sum(bool(row["pixels"]) for row in rows),
        "pixels_checked": sum(row["pixels"].get("pixels_checked", 0) for row in rows),
        "expected_creation_rejections": sum(row["expected_creation_rejection"] for row in rows),
        "expected_same_process_override_rejections": sum(row["expected_override_rejection"] for row in rows),
        "channel_mismatches": sum(row["pixels"].get("channel_mismatches", 0) for row in rows),
    }
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print("MSC_VERTEX_INPUT_OK " + json.dumps(summary), flush=True)


if __name__ == "__main__":
    main()
