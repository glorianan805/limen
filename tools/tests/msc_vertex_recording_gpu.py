#!/usr/bin/env python3
"""Scoped MSC-B3 GPU snapshots. Preparation never builds or submits work.
Assisted-by: LLM. Lane 0 authorizes each native build and GPU execution phase.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
from msc_host_common import verify_compiler_selection, verify_loaded_libraries

SOURCE_HASH = "f9fcb58900c78b7e9bcbb07622dfa75567fbf803c4e233d37ff4a596a41b177d"
HELPER_HASH = "e1d4632f8f3c70385ed58675c54eaabf9560c75f073e47be556a9100b0cfbf5e"
RETAINED = {
    "msc-vertex-robustness": "32a74e071b9b4df2bff19d14fe08cba75610d4899b82342db00608e89c48eb4e",
    "active.vert.spv": "fd79dae0b118c78d99be1df7d2ce9dd69210d4be155eb48a36a559f8d52bdcb3",
    "color.frag.spv": "1885061df8e03764285b965ab1472464af8f12a678b3cd46f7a6d23362bf220e",
}
CASES = [
    ("valid", "msc-vertex-robustness", "valid", []),
    ("short", "msc-vertex-robustness", "range", []),
    ("null", "msc-vertex-robustness", "null", []),
    ("gpl-short", "msc-vertex-robustness", "range", ["--gpl-separated"]),
    ("tail8-short", "msc-vertex-robustness", "range", ["--logical-tail=8"]),
    ("tail16-short", "msc-vertex-robustness", "range", ["--logical-tail=16"]),
    ("offset4g-short", "msc-vertex-robustness", "range", ["--large-offset=4"]),
    ("offset-snapshot", "msc-vertex-recording-offsets", "valid", ["--zero-stride"]),
]

def sha(p):
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()

def write_json(p, value):
    Path(p).write_text(json.dumps(value, indent=2) + "\n")

def replace_once(text, old, new):
    if text.count(old) != 1:
        raise ValueError("fixture source anchor changed: " + repr(old))
    return text.replace(old, new, 1)

def check_inputs(plan):
    for p, h in plan["sha256"].items():
        if sha(p) != h:
            raise ValueError("prepared input changed: " + p)

def derive_source(text):
    text = replace_once(text, "int main(int argc,char **argv) {\n",
        "int main(int argc,char **argv) {\n"
        "    /* Only this exact offset-only snapshot control is supported. */\n"
        "    if(argc!=5 || strcmp(argv[3],\"valid\") || strcmp(argv[4],\"--zero-stride\"))return 2;\n")
    text = replace_once(text,
        "    VkMappedMemoryRange mapped={.sType=VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,.memory=upload_memory,.size=VK_WHOLE_SIZE};",
        "    /* Same buffer/range; the middle draw reads a different color at byte96. */\n"
        "    vertices[24]=0.75f;vertices[25]=0.25f;vertices[26]=0.5f;vertices[27]=1.0f;\n"
        "    VkMappedMemoryRange mapped={.sType=VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,.memory=upload_memory,.size=VK_WHOLE_SIZE};")
    text = replace_once(text,
        "    VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};",
        "    fprintf(stderr,\"MSC_VERTEX_RECORDING_BEGIN\\n\");\n"
        "    VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};")
    text = replace_once(text,
        "        VkDeviceSize offset=vertex?16:0,size=(i==1 && (range||override))?16:64;",
        "        VkDeviceSize offset=i==1?80:16,size=32;")
    text = replace_once(text,
        "        if(logical_tail_bits || large_offset)fprintf(stderr,\"MSC_VERTEX_DRAW",
        "        fprintf(stderr,\"MSC_VERTEX_DRAW")
    text = replace_once(text,
        "    CHECK(vkEndCommandBuffer(cmd));",
        "    CHECK(vkEndCommandBuffer(cmd));\n"
        "    fprintf(stderr,\"MSC_VERTEX_RECORDING_END\\n\");")
    text = replace_once(text,
        "        unsigned region=x/tile;int expected[4]={64,128,191,255};",
        "        unsigned region=x/tile;int expected[4]={64,128,191,255};\n"
        "        if(region==1){expected[0]=191;expected[1]=64;expected[2]=128;}")
    text = replace_once(text,
        '    printf("{\\"profile\\":\\"%s\\",\\"no_input\\":%s,',
        '    printf("{\\"snapshot_offsets\\":[16,80,16],\\"snapshot_range\\":32,\\"profile\\":\\"%s\\",\\"no_input\\":%s,')
    return text

def prepare(a):
    source = ROOT / "tools/tests/msc_vertex_robustness.c"
    helper = ROOT / "tools/tests/kosmickrisp_geometry_shader.c"
    assert sha(source) == SOURCE_HASH and sha(helper) == HELPER_HASH
    retained_manifest = json.loads((a.retained / "build-manifest.json").read_text())
    assert retained_manifest["success"]
    assert retained_manifest["sha256"][str(source)] == SOURCE_HASH
    assert retained_manifest["sha256"][str(helper)] == HELPER_HASH
    a.output.mkdir(parents=True, exist_ok=False)
    pins = {str(source): SOURCE_HASH, str(helper): HELPER_HASH,
            str(Path(__file__)): sha(__file__),
            str(ROOT / "tools/msc_host_common.py"): sha(ROOT / "tools/msc_host_common.py")}
    for name, expected in RETAINED.items():
        path = a.retained / name
        assert sha(path) == expected, path
        pins[str(path)] = expected
        shutil.copy2(path, a.output / name)
        pins[str(a.output / name)] = expected
    shutil.copy2(a.retained / "build-manifest.json", a.output / "retained-build-manifest.json")
    shutil.copy2(helper, a.output / helper.name)
    generated = a.output / "msc_vertex_recording_offsets.c"
    generated.write_text(derive_source(source.read_text()))
    pins[str(generated)] = sha(generated)
    pins[str(a.output / helper.name)] = HELPER_HASH
    pins[str(a.output / "retained-build-manifest.json")] = sha(a.output / "retained-build-manifest.json")
    # The fresh candidate copies these exact loader headers and library bytes.
    for p in sorted(a.loader.rglob("*.h")):
        pins[str(p)] = sha(p)
    pins[str(a.loader / "lib/libvulkan.dylib")] = sha(a.loader / "lib/libvulkan.dylib")
    command = ["/usr/bin/clang", "-arch", "arm64", "-O2", "-Wall", "-Wextra",
               "-I" + str(a.loader), str(generated), "-L" + str(a.loader / "lib"),
               "-lvulkan", "-Wl,-rpath," + str(a.loader / "lib"),
               "-o", str(a.output / "msc-vertex-recording-offsets")]
    plan = {"scope": "GPU output and immutable multiple-draw snapshots; no timing claim.",
            "driver": str(a.driver), "retained_fixture": str(a.retained),
            "loader": str(a.loader), "compile": command, "sha256": pins,
            "cases": CASES, "processes": len(CASES) * 2,
            "process_timeout_seconds": 45,
            "offset_control": {"draws_before_one_submit": 3, "same_buffer": True,
                               "stride": 0, "attribute_offset": 16, "range": 32,
                               "offsets": [16, 80, 16], "colors": ["A", "B", "A"]}}
    write_json(a.output / "fixture-plan.json", plan)
    print(json.dumps({"prepared": True, "source_sha256": sha(generated),
                      "processes": plan["processes"], "native_build_launched": False}))

def compile_fixture(a):
    plan = json.loads((a.output / "fixture-plan.json").read_text())
    check_inputs(plan)
    assert not (a.output / "fixture-build.json").exists()
    result = subprocess.run(plan["compile"], text=True, capture_output=True, timeout=60)
    (a.output / "fixture-build.stdout").write_text(result.stdout)
    (a.output / "fixture-build.stderr").write_text(result.stderr)
    record = {"command": plan["compile"], "exit": result.returncode,
              "success": result.returncode == 0,
              "source_sha256": sha(a.output / "msc_vertex_recording_offsets.c")}
    if result.returncode == 0:
        record["binary_sha256"] = sha(a.output / "msc-vertex-recording-offsets")
        record["clang_version"] = subprocess.check_output(["/usr/bin/clang", "--version"], text=True)
    write_json(a.output / "fixture-build.json", record)
    print(json.dumps(record), flush=True)
    return 0 if record["success"] else 1

def run_process(command, env, output, tag, timeout):
    timed_out = False
    with (output / (tag + ".stdout")).open("w") as stdout, (output / (tag + ".stderr")).open("w") as stderr:
        p = subprocess.Popen(command, env=env, stdout=stdout, stderr=stderr, start_new_session=True)
        try:
            code = p.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            timed_out = True
            os.killpg(p.pid, signal.SIGTERM)
            try:
                code = p.wait(timeout=10)
            except subprocess.TimeoutExpired:
                os.killpg(p.pid, signal.SIGKILL)
                code = p.wait()
    return code, timed_out

def run_gpu(a):
    plan = json.loads((a.output / "fixture-plan.json").read_text())
    check_inputs(plan)
    built = json.loads((a.output / "fixture-build.json").read_text())
    assert built["success"]
    assert sha(a.output / "msc_vertex_recording_offsets.c") == built["source_sha256"]
    assert sha(a.output / "msc-vertex-recording-offsets") == built["binary_sha256"]
    driver = Path(plan["driver"])
    converter = driver / "lib/libmetalirconverter.dylib"
    assert converter.is_file()
    result_root = a.output / "gpu-output"
    result_root.mkdir(exist_ok=False)
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))}
    env.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib",
               DYLD_PRINT_LIBRARIES="1",
               VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
               LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_MSC_COMPARE="1",
               LIMEN_KK_GPL="1", LIMEN_KK_CACHE_LOG="1", LIMEN_KK_MSC_VERTEX_LOG="1")
    pins = {str(p): sha(p) for p in [driver / "build.lock",
            driver / "lib/libvulkan_kosmickrisp.dylib", converter,
            driver / "lib/libSPIRV-Tools.dylib", driver / "loader/lib/libvulkan.dylib",
            driver / "bin/limen-msc-compile-worker", driver / "libkk-metallib.json",
            a.output / "fixture-build.json", a.output / "fixture-plan.json"]}
    write_json(result_root / "inputs.json",
               {"scope": plan["scope"], "sha256": pins,
                "environment": {k: v for k, v in env.items()
                                if k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_"))},
                "expected_processes": plan["processes"]})
    rows = []
    for name, binary, profile, flags in plan["cases"]:
        for mode in ("msl", "msc"):
            tag = mode + "-" + name
            command = [str(a.output / binary), str(a.output / "active.vert.spv"),
                       str(a.output / "color.frag.spv"), profile, *flags]
            current = dict(env, LIMEN_KK_SHADER_COMPILER=mode,
                           MESA_SHADER_CACHE_DIR=str(result_root / tag / "mesa"),
                           LIMEN_KK_METAL_CACHE_DIR=str(result_root / tag / "metal"))
            code, timed_out = run_process(command, current, result_root, tag, plan["process_timeout_seconds"])
            stdout = (result_root / (tag + ".stdout")).read_text()
            stderr = (result_root / (tag + ".stderr")).read_text()
            try:
                pixels = json.loads(stdout)
            except (ValueError, TypeError):
                pixels = {}
            loader = verify_loaded_libraries(stderr, driver, converter, mode)
            selection = verify_compiler_selection(stderr)
            paths = selection["paths"]
            success = (code == 0 and not timed_out and loader["verified"] and
                       pixels.get("pixels_checked") == 1024 and pixels.get("channel_mismatches") == 0 and
                       pixels.get("profile") == profile and
                       pixels.get("gpl") == ("--gpl-separated" in flags))
            # Force-MSL does not print a path=msl record: that label is a
            # fallback diagnostic. Require application source requests after
            # pipeline creation begins, and no converter/native selection.
            application = stderr.split("MSC_VERTEX_PIPELINE first=begin", 1)[-1] if "MSC_VERTEX_PIPELINE first=begin" in stderr else ""
            source_requests = len(re.findall(r"^LIMEN_METAL_SOURCE_REQUEST:phase=begin:", application, re.M))
            body_requests = len(re.findall(r"LIMEN_GPL:body-source-request=1:", application))
            if mode == "msc":
                success = success and selection["verified"]
            else:
                success = (success and bool(source_requests or body_requests) and
                           not paths.get("msc") and not paths.get("failed") and
                           not selection["msc_gpl_links"] and not loader["loaded"]["converter"])
            tail = 8 if "--logical-tail=8" in flags else 16 if "--logical-tail=16" in flags else 0
            large = (4 << 30) if "--large-offset=4" in flags else 0
            expected_features = {"robustBufferAccess": int(profile == "range"),
                "robustBufferAccess2": int(profile == "range"), "nullDescriptor": int(profile == "null"),
                "pipelineRobustness": 0, "graphicsPipelineLibrary": int("--gpl-separated" in flags),
                "storageInputOutput16": 0, "shaderInt16": 0,
                "sparseBinding": int(bool(large)), "sparseResidencyBuffer": int(bool(large))}
            edge = pixels.get("edge", {})
            vertex_size = large + 65536 if large else 4 + tail // 8 if tail else 128
            success = (success and pixels.get("enabled_features") == expected_features and
                       edge.get("logical_tail_bits") == tail and edge.get("large_offset_gib") == (4 if large else 0) and
                       edge.get("vertex_buffer_size") == vertex_size and
                       edge.get("first_vertex") == large // 16 and edge.get("padded_tail_poison") == (0xe7 if tail else 0))
            if large:
                success = success and edge.get("vertex_backing_bytes") == 65536
            if tail or large:
                draws = re.findall(r"MSC_VERTEX_DRAW region=(\d+) null=(\d+) offset=(\d+) size=(\d+) first_vertex=(\d+) attribute_offset=(\d+)", stderr)
                expected_draws = []
                for region in range(3):
                    offset = (tail // 8 if region == 1 else 0) if tail else 16
                    size = (1 << 64) - 1 if tail else (large + 16 if region == 1 else vertex_size - 16)
                    expected_draws.append(tuple(map(str, [region, 0, offset, size, large // 16, 4 if tail else 16])))
                success = success and draws == expected_draws
            uploads = stderr.count("LIMEN_KK_MSC_VERTEX metadata=upload ")
            captures = stderr.count("LIMEN_KK_MSC_VERTEX metadata=bindings ")
            reuses = stderr.count("LIMEN_KK_MSC_VERTEX metadata=reuse")
            offset_observation = None
            if name == "offset-snapshot":
                draws = re.findall(r"MSC_VERTEX_DRAW region=(\d+) null=(\d+) offset=(\d+) size=(\d+) first_vertex=(\d+) attribute_offset=(\d+)", stderr)
                expected_draws = [("0","0","16","32","0","16"), ("1","0","80","32","0","16"),
                                  ("2","0","16","32","0","16")]
                success = (success and draws == expected_draws and
                           pixels.get("snapshot_offsets") == [16,80,16] and pixels.get("snapshot_range") == 32)
                marked = re.findall(r"MSC_VERTEX_RECORDING_BEGIN\n(.*?)MSC_VERTEX_RECORDING_END\n", stderr, re.S)
                requests = re.findall(r"LIMEN_KK_SHADER_COMPILER|LIMEN_METAL_SOURCE_REQUEST:phase=begin|LIMEN_KK_MSC_CACHE kind=(?:dxil|air) result=miss", marked[0]) if len(marked) == 1 else ["missing-phase-marker"]
                # Diagnostic log observation only; this is not interposition proof of all draw-time APIs.
                offset_observation = {"binds": draws, "visible_compiler_requests_during_recording": requests,
                                      "full_no_draw_compile_gate_closed": False}
                success = success and not requests
                if mode == "msc":
                    success = success and (uploads, captures, reuses) == (1, 3, 0)
            if "--gpl-separated" in flags:
                parts = re.findall(r"MSC_VERTEX_GPL_LIBRARY_BEGIN part=(\d+) flags=(\d+)", stderr)
                success = success and parts == [("0","1"),("1","2"),("2","4"),("3","8")]
                if mode == "msc":
                    success = success and selection["msc_gpl_links"] == 1
            row = dict(tag=tag, command=command, exit=code, timed_out=timed_out, success=bool(success),
                       pixels=pixels, loader=loader, compiler=selection,
                       application_source_requests=source_requests, application_body_requests=body_requests,
                       layout_uploads=uploads, binding_captures=captures, unchanged_reuses=reuses,
                       offset_observation=offset_observation)
            rows.append(row)
            write_json(result_root / "results.json", rows)
            print(json.dumps({k: row[k] for k in ("tag", "exit", "success", "pixels",
                                                   "layout_uploads", "binding_captures", "unchanged_reuses")}), flush=True)
            if not success:
                write_json(result_root / "summary.json", {"passed": False, "processes_completed": len(rows),
                           "expected_processes": plan["processes"], "failed_tag": tag, "timing_claim": "none"})
                return 1
    assert all(sha(p) == h for p, h in pins.items()), "GPU input changed during execution"
    summary = {"passed": True, "processes": len(rows), "pixels_checked": sum(r["pixels"]["pixels_checked"] for r in rows),
               "channel_mismatches": 0, "timing_claim": "none", "full_no_draw_compile_gate_closed": False,
               "scope": plan["scope"]}
    write_json(result_root / "summary.json", summary)
    print(json.dumps(summary), flush=True)
    return 0

def main():
    p = argparse.ArgumentParser(description=__doc__)
    action = p.add_mutually_exclusive_group(required=True)
    action.add_argument("--prepare", action="store_true")
    action.add_argument("--compile-fixture", action="store_true")
    action.add_argument("--run-gpu", action="store_true")
    p.add_argument("--driver", type=Path)
    p.add_argument("--loader", type=Path)
    p.add_argument("--retained", type=Path)
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    for name in ("driver", "loader", "retained", "output"):
        value = getattr(a, name)
        if value is not None:
            setattr(a, name, value.resolve())
    if a.prepare:
        if not (a.driver and a.loader and a.retained):
            p.error("--prepare requires --driver, --loader, and --retained")
        prepare(a)
        return 0
    return compile_fixture(a) if a.compile_fixture else run_gpu(a)

if __name__ == "__main__":
    raise SystemExit(main())
