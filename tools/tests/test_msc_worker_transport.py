#!/usr/bin/env python3
"""Exercise the production MSC pipe/deadline/owned-child helpers without a GPU."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess


def extract_header(patch):
    marker = "+++ b/src/kosmickrisp/vulkan/kk_msc_worker_transport.h\n"
    body = patch.read_text().split(marker, 1)[1].split("\ndiff --git ", 1)[0]
    return "".join(line[1:] + "\n" for line in body.splitlines() if line.startswith("+"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--header", type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    patch = root / "patches/kosmickrisp/0120-msc-worker-fault-containment.patch"
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    header = output / "kk_msc_worker_transport.h"
    header.write_text(args.header.read_text() if args.header else extract_header(patch))
    source = root / "tools/tests/msc_worker_transport.c"
    results = []
    for assertions in (True, False):
        binary = output / ("transport-assertions-on" if assertions else "transport-assertions-off")
        command = ["/usr/bin/clang", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror",
                   "-fblocks", "-I" + str(output), str(source), "-o", str(binary)]
        if not assertions:
            command.insert(1, "-DNDEBUG")
        build = subprocess.run(command, capture_output=True, text=True, timeout=60)
        (binary.with_suffix(".build.txt")).write_text(build.stdout + build.stderr)
        if build.returncode:
            raise RuntimeError(build.stderr)
        run = subprocess.run([str(binary)], capture_output=True, text=True, timeout=15)
        binary.with_suffix(".stdout").write_text(run.stdout)
        binary.with_suffix(".stderr").write_text(run.stderr)
        result = {"assertions": assertions, "command": command, "returncode": run.returncode}
        if run.returncode:
            raise RuntimeError(run.stdout + run.stderr)
        result.update(json.loads(run.stdout))
        results.append(result)
    report = {"passed": True, "gpu_work": False, "results": results,
              "sha256": {str(p): hashlib.sha256(p.read_bytes()).hexdigest()
                         for p in (source, Path(__file__), header)}}
    (output / "results.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report))


if __name__ == "__main__":
    main()
