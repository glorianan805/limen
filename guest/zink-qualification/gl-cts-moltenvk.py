#!/usr/bin/env python3
"""Run GL CTS selectors or flat shards on the caller's explicit guest lane.

Use the CTS default framebuffer unless --gl-config is explicitly supplied.
Hidden guest windows do not imply host window activation.
MoltenVK, KosmicKrisp and software controls use the same result handling;
loader logs must identify which one actually executed each shard.
"""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess

DEFAULT_CASES = (
    "KHR-GL32.draw_buffers.*",
    "KHR-GL33.transform_feedback.limits_test",
    "KHR-GL44.buffer_storage.errors",
    "KHR-GL44.buffer_storage.get_buffer_parameter",
    "KHR-GL44.buffer_storage.dynamic_storage",
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cts-root", type=Path, default=Path("/opt/limen/gl-cts"))
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--case", action="append")
    parser.add_argument("--case-list", type=Path, action="append",
                        help="CTS flat case-list shards, mutually exclusive with --case")
    parser.add_argument("--timeout", type=float, default=120,
                        help="seconds per selector; an interrupted selector is never a pass")
    parser.add_argument("--gl-config", help="optional diagnostic GLX config override")
    args = parser.parse_args()
    if args.case and args.case_list:
        parser.error("--case and --case-list are mutually exclusive")
    args.cts_root = args.cts_root.resolve()
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=True)
    results = []
    env = dict(os.environ, MESA_DEBUG="1", LD_DEBUG="libs", VK_LOADER_DEBUG="driver")
    for index, case in enumerate([str(path.resolve()) for path in args.case_list] if args.case_list else
                                 args.case or DEFAULT_CASES):
        qpa = args.output / f"{index}.qpa"
        if qpa.exists():
            raise RuntimeError(f"refusing stale result: {qpa}")
        selector = "--deqp-caselist-file=" if args.case_list else "--deqp-case="
        command = [str(args.cts_root / "glcts"), selector + case,
                   "--deqp-surface-type=window", "--deqp-visibility=hidden",
                   "--deqp-log-filename=" + str(qpa)]
        if args.gl_config:
            command.append("--deqp-gl-config-name=" + args.gl_config)
        with (args.output / f"{index}.log").open("w") as log:
            try:
                process = subprocess.run(command, cwd=args.cts_root, env=env,
                                         stdout=log, stderr=subprocess.STDOUT, timeout=args.timeout)
                exit_code = process.returncode
            except subprocess.TimeoutExpired:
                exit_code = 124
        text = qpa.read_text() if qpa.exists() else ""
        statuses = re.findall(r'<Result StatusCode="([^"]+)"',
                              text)
        complete = ("#endSession" in text and
                    len(re.findall(r"^#beginTestCaseResult\s", text, re.M)) ==
                    len(re.findall(r"^#endTestCaseResult\s*$", text, re.M)) == len(statuses))
        results.append({"case": case, "gl_config": args.gl_config or "default",
                        "exit": exit_code, "complete": complete, "statuses": statuses})
        (args.output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
        subprocess.run(["sync"], check=True)
        print(json.dumps(results[-1]), flush=True)
    return int(any(result["exit"] or not result["complete"] or not result["statuses"] or
                   any(status != "Pass" for status in result["statuses"])
                   for result in results))


if __name__ == "__main__":
    raise SystemExit(main())
