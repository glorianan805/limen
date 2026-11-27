"""Produce distribution metadata without build-machine paths or review prose."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re


def catalogue(text):
    """Keep product choices; omit source-checkout discovery and comments."""
    lines = []
    omit = False
    for line in text.splitlines():
        if line.startswith("["):
            omit = line.startswith("[host_vulkan_lanes.")
            if omit:
                lines.extend((line, 'driver_name = "' + (
                    "MoltenVK" if "moltenvk]" in line else "KosmicKrisp") + '"',
                    'library = "Frameworks/' + (
                        'libMoltenVK.dylib' if "moltenvk]" in line else 'libvulkan.1.dylib') + '"'))
        if omit and any(line.startswith(key + " = ") for key in (
            "shader_compiler", "msc_workers", "msc_lean", "maximize_compilation",
            "pipeline_futures", "pipeline_threads", "pipeline_promote", "pipeline_dedupe",
            "pipeline_guest_creation", "metal_async", "metal_inflight", "metal_capture", "flexible_pipelines", "msc_warm_workers", "msc_prune",
            "draw_skip", "draw_skip_wait_ms", "draw_skip_min_frames", "draw_skip_occlusion", "compile_qos", "msc_observed", "query_audit",
            "indirect_count_vertex", "indirect_count_vertex_apps",
            "draw_upload_reuse", "draw_upload_reuse_apps",
            "unroll_vertex", "unroll_vertex_apps"
        )):
            # Compiler policy is a launch input, unlike checkout discovery
            # paths. Dropping it silently restores the MSL driver default.
            lines.append(line.split(" #", 1)[0])
        if not omit and not line.lstrip().startswith("#"):
            lines.append(line)
    return "\n".join(lines).strip() + "\n"


def provenance(value):
    """Preserve revisions and hashes, replacing raw local locks with identities.

    Original locks remain build inputs outside the distribution. A digest still
    binds the exact original bytes, without publishing their local path strings.
    """
    if isinstance(value, list):
        return [provenance(item) for item in value]
    if not isinstance(value, dict):
        return value
    result = {}
    for key, item in value.items():
        if key in {"lock_text", "build_lock_text", "ordered_text", "submodules_lock_text"}:
            result[key + "_sha256"] = hashlib.sha256(item.encode()).hexdigest()
            if key == "submodules_lock_text":
                result["submodule_revisions"] = {
                    match[2]: match[1] for match in re.finditer(
                        r"^\s*([a-f0-9]{40})\s+(\S+)", item, re.MULTILINE)
                }
        elif key in {"built_at", "inspection_date", "approval", "decision"}:
            continue
        elif key == "artifacts" and isinstance(item, dict):
            # Host artifact records use absolute build paths as dictionary keys.
            for name, digest in item.items():
                if not re.fullmatch(r"[a-f0-9]{64}", digest):
                    raise ValueError("invalid artifact identity")
            result[key] = {Path(name).name: digest for name, digest in item.items()}
            if len(result[key]) != len(item):
                raise ValueError("artifact basename collision")
        else:
            result[key] = provenance(item)
    return result


def neutral_lock(text):
    """Retain lock keys, revisions and checksums with portable input names."""
    text = re.sub(r"/(?:Users|home)/(?!limen/)[^\s\"'<>;,]+", lambda m:
                  "/build/input/" + m[0].rsplit("/", 1)[-1], text)
    text = re.sub(r"(?<![\w])(?:\.?/)?\build/[^\s\"'<>;,]+", lambda m:
                  "build/input/" + m[0].rsplit("/", 1)[-1], text)
    return "\n".join(line for line in text.splitlines()
                     if not line.lstrip().startswith("#")
                     and not re.match(r"(?:built_at|inspection_date|notes?|approval)=", line)) + "\n"


def guest_locks(root):
    """Normalize only build records before the guest manifest hashes them."""
    for path in sorted((root / "opt/limen").rglob("*")):
        if path.is_file() and path.name in {"build.lock", "pe32.build.lock", "build.json"}:
            text = path.read_text()
            try:
                record = json.loads(text)
            except ValueError:
                clean = neutral_lock(text)
                if not re.search(r"^source_build_record_sha256=", clean, re.MULTILINE):
                    clean += "source_build_record_sha256=" + hashlib.sha256(text.encode()).hexdigest() + "\n"
                path.write_text(clean)
            else:
                clean = provenance(record)
                clean.setdefault("source_build_record_sha256", hashlib.sha256(text.encode()).hexdigest())
                path.write_text(neutral_lock(json.dumps(clean, indent=2)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=("catalogue", "provenance", "guest-locks"))
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path, nargs="?")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    if args.kind == "guest-locks":
        guest_locks(args.source)
        return
    if not args.output:
        parser.error("output is required")
    text = args.source.read_text()
    result = catalogue(text) if args.kind == "catalogue" else (
        json.dumps(provenance(json.loads(text)), indent=2, sort_keys=True) + "\n")
    if args.check:
        if args.output.read_text() != result:
            parser.exit(1, "Distribution metadata needs regeneration\n")
    else:
        args.output.write_text(result)


if __name__ == "__main__":
    main()
