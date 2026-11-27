#!/usr/bin/env python3
"""Run inside a disposable Limen guest after copying the three fixture files.

Use the live desktop's graphics environment, then require the Venus ICD and
Zink renderer. The host must separately retain worker loader proof.
Assisted-by: LLM.
"""
import argparse
import json
import os
from pathlib import Path
import subprocess


def desktop_environment():
    for process in Path("/proc").glob("[0-9]*"):
        try:
            if (process / "comm").read_text().strip() == "limen-window-co":
                return dict(s.split("=", 1) for s in
                    (process / "environ").read_text().split("\0") if "=" in s)
        except (OSError, UnicodeError):
            pass
    raise RuntimeError("desktop window-control process not found")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("output")
    p.add_argument("--frames", type=int, default=10)
    p.add_argument("--repeats", type=int, default=3)
    p.add_argument("--draw-counts", type=int, nargs="+", default=[100, 1000, 10000, 50000])
    a = p.parse_args()
    if not 1 <= a.frames <= 10000 or not 1 <= a.repeats <= 10:
        p.error("frames/repeats outside limits")
    if any(not 1 <= n <= 100000 for n in a.draw_counts):
        p.error("draw counts must be 1..100000")
    root = Path.home() / "r12"
    out = root / a.output
    if out.parent != root or out.name in (".", ".."):
        p.error("output must be a simple name")
    out.mkdir(exist_ok=False)
    env = desktop_environment()
    env.update(VK_DRIVER_FILES="/usr/share/vulkan/icd.d/virtio_icd.json",
        VN_LIMEN_HOST_LANE="kosmickrisp", MESA_LOADER_DRIVER_OVERRIDE="zink",
        GALLIUM_DRIVER="zink")
    env.pop("LD_DEBUG", None)
    if os.getpriority(os.PRIO_PROCESS, 0) != 0:
        raise RuntimeError("nice 0 required")
    (out / "environment.json").write_text(json.dumps({k: v for k, v in env.items()
        if k.startswith(("LD_", "MESA_", "GALLIUM_", "VK_", "VN_", "ZINK_"))}, indent=2) + "\n")
    rows = []
    for rep in range(a.repeats):
        for draws in a.draw_counts:
            for variant, groups, period in [("same", 1, 16), ("push", 1, 16),
                ("descriptor", 1, 16), ("vertex", 1, 16), ("pipeline", 1, 1),
                ("pipeline", 1, 16), ("dynamic", 1, 16), ("indexed", 1, 16),
                ("same", min(draws, 64), 16)]:
                for api in (("vulkan", "gles") if rep % 2 == 0 else ("gles", "vulkan")):
                    command = [str(root / ("draw-cost-aarch64" if api == "vulkan" else "draw-cost-gles-aarch64"))]
                    if api == "vulkan":
                        command += [str(root / "draw.vert.spv"), str(root / "draw.frag.spv")]
                    command += list(map(str, [variant, draws, a.frames, groups, period]))
                    tag = f"{api}-{rep}-{draws}-{variant}-{groups}-{period}"
                    proc = subprocess.run(command, env=env, text=True, capture_output=True, timeout=180)
                    (out / (tag + ".stdout")).write_text(proc.stdout)
                    (out / (tag + ".stderr")).write_text(proc.stderr)
                    result = json.loads(proc.stdout) if proc.stdout.strip() else {}
                    passed = proc.returncode == 0 and result.get("output_verified")
                    rows.append(dict(api=api, repeat=rep, command=command, measurement=result,
                                     exit=proc.returncode, passed=bool(passed)))
                    (out / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
                    print(tag, result.get("cpu_ns_per_draw"), result.get("drained_ns_per_draw"), passed, flush=True)
                    if not passed:
                        raise RuntimeError(f"failed {tag}: {proc.stderr[-2000:]}")


if __name__ == "__main__":
    main()
