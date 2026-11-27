#!/usr/bin/env python3
# SPDX-License-Identifier: MIT. Assisted-by: LLM.
"""Build GPU binary archives from Limen's Metal capture with Apple's metal-tt.

A capture directory (LIMEN_KK_METAL_CAPTURE=1, tools/limen_metal4_capture.h)
holds libs/<sha256>.metallib and scripts/*.mtl4-json. This merges every
session's script, points each library at its captured file, drops pipelines
whose libraries are missing, and runs metal-tt once per GPU architecture.

metal-tt is given only the script: passing the libraries as inputs makes it
start one translator per library, each compiling the whole script.
"""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

REF = re.compile(r'fnd:([0-9A-Fa-f]{64})')


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"))


def merge(scripts):
    """Union of several scripts. Labels are content hashes, so equal labels are
    the same object; pipeline descriptors are deduplicated by their JSON."""
    merged = None
    for path in scripts:
        data = json.loads(Path(path).read_text())
        if merged is None:
            merged = dict(version=data.get("version"), generator=data.get("generator"),
                          libraries={}, function_descriptors={}, pipeline_descriptors={})
        for library in data.get("libraries", []):
            merged["libraries"].setdefault(library["label"].upper(), library)
        for section in ("function_descriptors", "pipeline_descriptors"):
            for kind, items in (data.get(section) or {}).items():
                bucket = merged[section].setdefault(kind, {})
                for item in items:
                    key = item.get("label", "").upper() if section == "function_descriptors" else canonical(item)
                    bucket.setdefault(key or canonical(item), item)
    return merged


def resolve(merged, libraries_dir):
    """Point libraries at captured files and keep only what they can build."""
    present = {}
    for label, library in merged["libraries"].items():
        path = Path(libraries_dir) / (label.lower() + ".metallib")
        if path.is_file():
            present[label] = dict(library, path=str(path.resolve()))
    functions = {}
    for kind, items in merged["function_descriptors"].items():
        for label, item in items.items():
            functions[label] = (kind, item)
    good = {}

    def usable(label, depth=0):
        if label in good:
            return good[label]
        if label not in functions or depth > 16:
            return False
        good[label] = False
        _, item = functions[label]
        library = item.get("library")
        ok = (library is None or library.upper() in present) and \
            all(usable(ref.upper(), depth + 1) for ref in REF.findall(canonical(item)))
        good[label] = ok
        return ok

    function_descriptors = {}
    for label, (kind, item) in functions.items():
        if usable(label):
            function_descriptors.setdefault(kind, []).append(item)
    pipeline_descriptors, counts = {}, {}
    for kind, items in merged["pipeline_descriptors"].items():
        kept = [item for item in items.values()
                if all(usable(ref.upper()) for ref in REF.findall(canonical(item)))]
        pipeline_descriptors[kind] = kept
        counts[kind] = dict(kept=len(kept), captured=len(items))
    script = dict(version=merged["version"], generator=merged["generator"],
                  libraries=sorted(present.values(), key=lambda l: l["label"]),
                  function_descriptors=function_descriptors,
                  pipeline_descriptors=pipeline_descriptors)
    missing = sorted(set(merged["libraries"]) - set(present))
    return script, dict(libraries=len(present), missing_libraries=len(missing),
                        missing_source_labels=sum(1 for l in missing
                            if "from_source" in merged["libraries"][l].get("path", "")),
                        pipelines=counts)


def build(capture, output, architectures, metal_tt="metal-tt"):
    capture = Path(capture)
    scripts = sorted((capture / "scripts").glob("*.mtl4-json"))
    if not scripts:
        raise SystemExit(f"no captured scripts in {capture}/scripts")
    script, summary = resolve(merge(scripts), capture / "libs")
    output = Path(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    script_path = output.with_suffix(".mtl4-json")
    script_path.write_text(json.dumps(script))
    command = ["xcrun", metal_tt] + sum((["-arch", a] for a in architectures), []) + \
        [str(script_path), "-o", str(output)]
    started = time.monotonic()
    result = subprocess.run(command, capture_output=True, text=True)
    summary.update(scripts=len(scripts), architectures=architectures, exit=result.returncode,
                   seconds=round(time.monotonic() - started, 1),
                   bytes=output.stat().st_size if output.exists() else 0,
                   stderr=result.stderr[-2000:])
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("capture", help="capture directory (holds libs/ and scripts/)")
    parser.add_argument("output", help="output .metalarc")
    parser.add_argument("--arch", action="append", required=True, help="e.g. applegpu_g17s; repeatable")
    args = parser.parse_args()
    summary = build(args.capture, args.output, args.arch)
    print(json.dumps(summary, indent=2, sort_keys=True))
    return 0 if summary["exit"] == 0 and summary["bytes"] else 1


if __name__ == "__main__":
    sys.exit(main())
