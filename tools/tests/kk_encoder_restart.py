#!/usr/bin/env python3
"""CPU-only test of the production KK barrier/encoder lifecycle.

No Vulkan instance, Metal device, VM, or game is created. A private copy of the
source is patched; the original checkout is read-only. The C bridge models
attachment effects and counts Metal calls. This verifies call order and lazy
state transitions, not real-device GPU correctness or a frame-rate gain.
"""
import argparse
import json
import os
import pathlib
import re
import subprocess

FUNCTIONS = (
    "kk_get_attachment_store_op", "kk_apply_attachment_store_ops", "end_encoder",
    "cs_end", "cs_start_render", "cs_get_render", "cs_get_compute",
    "kk_barrier_requires_encoder_split", "kk_CmdPipelineBarrier2",
)


def extract(source, name):
    match = re.search(r"^" + re.escape(name) + r"\(", source, re.M)
    if not match:
        raise RuntimeError(f"missing production function {name}")
    start = source.rfind("\n", 0, match.start() - 1) + 1
    opening = source.index("{", match.end())
    depth = 1
    end = opening + 1
    while depth:
        depth += (source[end] == "{") - (source[end] == "}")
        end += 1
    return source[start:end] + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mesa-source", type=pathlib.Path, required=True)
    parser.add_argument("--output", type=pathlib.Path, required=True,
                        help="new private results directory, must not exist")
    args = parser.parse_args()
    root = pathlib.Path(__file__).resolve().parents[2]
    args.output.mkdir(parents=True, exist_ok=False)
    output = args.output.resolve()
    relative = pathlib.Path("src/kosmickrisp/vulkan/kk_cmd_buffer.c")
    source = (args.mesa_source / relative).read_text()
    private = output / "patched-source" / relative
    private.parent.mkdir(parents=True)
    private.write_text(source)
    patch = root / "patches/kosmickrisp/0136-defer-render-restart-after-barrier.patch"
    applied = subprocess.run(["patch", "-f", "-p1", "-i", str(patch)],
                             cwd=output / "patched-source", check=True,
                             stdin=subprocess.DEVNULL, text=True,
                             capture_output=True, timeout=10)
    (output / "patch-apply.log").write_text(applied.stdout + applied.stderr)
    patched = private.read_text()
    assert patched != source, "patch did not change the private production source"
    assert (args.mesa_source / relative).read_text() == source
    # These invariants must remain production code, not just the mock bridge.
    for name in FUNCTIONS:
        if name != "kk_CmdPipelineBarrier2":
            assert extract(source, name) == extract(patched, name), name
    initial_begin = (args.mesa_source / "src/kosmickrisp/vulkan/kk_cmd_draw.c").read_text()
    assert "if (!no_framebuffer)\n      cs_start_render(cmd);" in initial_begin
    assert "if (!cmd->metal.render)\n      return;" in extract(patched, "kk_apply_attachment_store_ops")
    assert "mtl_barrier_after_stages(encoder, MTL_STAGE_ALL, MTL_STAGE_ALL);" in extract(patched, "end_encoder")
    results = []
    for name, content, deferred in (("baseline", source, 0), ("deferred", patched, 1)):
        work = output / name
        work.mkdir()
        (work / "kk_encoder_restart_production.inc").write_text(
            "\n".join(extract(content, fn) for fn in FUNCTIONS))
        exe = work / "kk-encoder-restart-test"
        subprocess.run(["clang", "-std=c11", "-O0", "-g", "-Wall", "-Wextra",
                        "-Werror", "-fsanitize=address,undefined",
                        f"-DEXPECT_DEFERRED={deferred}", "-I", str(work),
                        str(root / "tools/tests/kk_encoder_restart.c"), "-o", str(exe)],
                       check=True)
        result = subprocess.run([str(exe)], text=True, capture_output=True,
                                env={**os.environ,
                                     "UBSAN_OPTIONS": "halt_on_error=1",
                                     "ASAN_OPTIONS": "halt_on_error=1"})
        (work / "stderr.log").write_text(result.stderr)
        if result.returncode:
            raise RuntimeError(f"{name}: {result.stdout}{result.stderr}")
        (work / "result.json").write_text(result.stdout)
        results.append(json.loads(result.stdout))
    report = {"scope": "CPU mock-Metal production-function lifecycle",
              "source": str(args.mesa_source), "patch": str(patch),
              "unchanged_production_functions": len(FUNCTIONS) - 1,
              "results": results,
              "not_validated": ["Metal GPU output", "Vulkan CTS", "game FPS",
                                "frequency of redundant barriers in Warframe"]}
    (output / "summary.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
