#!/usr/bin/env python3
"""Test exact SHM pitch with Metal, without rebuilding a running renderer.

Uses the pinned renderer's headers/static format tables, but copies and patches
vrend_metal.m in the result directory. Never writes to the renderer source or
build. The result is a constructor/layout control, not desktop qualification.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("renderer_source", type=Path)
    parser.add_argument("result_dir", type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    source = args.renderer_source.resolve()
    build = source / "build-limen"
    result = args.result_dir.resolve()
    result.relative_to(root / "build/results")
    result.mkdir(parents=True, exist_ok=False)
    # Without a local repository, git apply discovers Limen's parent repo and
    # silently skips paths relative to this nested result directory.
    subprocess.run(["git", "init", "--quiet", str(result)], check=True)
    local = result / "source/src/vrend/vrend_metal.m"
    local.parent.mkdir(parents=True)
    local.write_bytes((source / "src/vrend/vrend_metal.m").read_bytes())
    patch = root / "patches/virglrenderer/0013-metal-exact-scanout-pitch.patch"
    apply = ["git", "apply", "--directory=source", str(patch)]
    already_applied = subprocess.run(
        apply[:2] + ["--reverse", "--check"] + apply[2:],
        cwd=result, capture_output=True,
    ).returncode == 0
    if not already_applied:
        subprocess.run(apply[:2] + ["--check"] + apply[2:], cwd=result, check=True)
        subprocess.run(apply, cwd=result, check=True)
    commands = json.loads((build / "compile_commands.json").read_text())
    entry = next(item for item in commands if item["file"].endswith("vrend_metal.m"))
    compile_args = shlex.split(entry["command"])
    compile_args = compile_args[:compile_args.index("-MD")]
    compile_args += ["-I../src/vrend"]
    obj = result / "vrend_metal.o"
    executable = result / "probe-metal-scanout"
    invocations = [
        compile_args + ["-c", str(local), "-o", str(obj)],
        compile_args + ["-UNDEBUG", str(root / "tools/probe_metal_scanout.m"), str(obj),
                        "src/libvirgl.a", "-framework", "Metal", "-framework",
                        "Foundation", "-o", str(executable)],
    ]
    with (result / "build.log").open("w") as log:
        for invocation in invocations:
            subprocess.run(invocation, cwd=build, stdout=log, stderr=log, check=True)
    env = dict(os.environ, MTL_DEBUG_LAYER="1", DYLD_PRINT_LIBRARIES="1")
    with (result / "metal-control.log").open("w") as log:
        run = subprocess.run([str(executable)], env=env, stdout=log, stderr=log)
    hashes = {
        str(path): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in [patch, local, executable, build / "src/libvirgl.a",
                     build / "config.h", root / "tools/probe_metal_scanout.m"]
    }
    record = {
        "renderer_revision": subprocess.check_output(
            ["git", "-C", str(source), "rev-parse", "HEAD"], text=True).strip(),
        "commands": invocations, "sha256": hashes, "returncode": run.returncode,
        "MTL_DEBUG_LAYER": "1", "DYLD_PRINT_LIBRARIES": "1",
        "scope": "host-only SHM constructor; no Vulkan driver or VM",
    }
    (result / "probe.json").write_text(json.dumps(record, indent=2) + "\n")
    if run.returncode:
        raise SystemExit(f"Metal control failed ({run.returncode}); see {result}/metal-control.log")
    print((result / "metal-control.log").read_text())


if __name__ == "__main__":
    main()
