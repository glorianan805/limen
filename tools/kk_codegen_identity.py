#!/usr/bin/env python3
"""Declared KK code generation identity, independent of Mach-O link UUIDs.

Codegen patches are hashed whole, including context and hunk destinations.
Only reviewed exact cache hooks and 0149's two diagnostic-context lines are
normalized below. Both raw and normalized SHA values are recorded. Unknown
inputs always affect codegen.

The shader-local class is for admission policies enforced before cache reads.
Those inputs keep their raw SHA in the build record without changing every
shader's global namespace. They must bypass old results for affected shaders.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
FORMAT = 2


def sha(data):
    return hashlib.sha256(data).hexdigest()


# Reviewed 2026-11-07: chooses Metal's synchronous call instead of an
# MTL4CompilerTask while a pipeline data set serializer is attached (macOS
# 27.0.1 crash). Both calls produce the same pipeline binaries. Only this exact
# block is removed; any edit to it changes the identity.
METAL_ASYNC_SERIALIZER_GUARD = b'''         /* macOS 27.0.1: an async task on a compiler with a pipeline data set
          * serializer crashes Metal's request encoder (MTLHashKey::getHashTools
          * in MTLCompilerFunctionRequest::serializedRequest). The synchronous
          * calls are unaffected. This wrapper waits for every task, so the
          * synchronous call loses no concurrency. */
         BOOL serialized = [(id)compiler respondsToSelector:@selector(pipelineDataSetSerializer)] &&
            compiler.pipelineDataSetSerializer != nil;
         if (tasks->asynchronous && serialized) {
            tasks->asynchronous = NO;
            fprintf(stderr, "LIMEN_METAL_TASKS:async-refused=1 reason=pipeline-data-set-serializer\\n");
         }
'''


# Reviewed 2026-11-08: opt-in metal-tt input capture (tools/limen_metal4_capture.h,
# classified diagnostic). The hooks write files and swap a source library for
# the byte-identical library Metal serializes for it; pipelines compile from the
# same AIR. Each exact hook (with its expected count) is removed only when every
# hook matches; any other edit to them changes the identity.
METAL_CAPTURE_HOOKS = (
    (b'#include "limen_metal4_capture.h"\n\n', 1),
    (b'   limen_metal4_capture_open(self);\n', 1),
    (b'      if (serialized && bytes) limen_metal4_capture_script(self);\n', 1),
    (b'   library = limen_metal4_capture_source(cache, library);\n', 1),
    (b'   limen_metal4_capture_pipeline(cache, desc);\n', 2),
    (b'   limen_metal4_capture_binary(cache, desc);\n', 1),
)

# Reviewed 2026-11-09: cache the same executable AIR bytes used by capture.
# Exact substitutions restore the previous bridge; changed hooks remain bound.
# Library source/options, game code and ABI are unchanged. R11 uses the same
# reviewed archive-budget hook with the v2 local namespace instead of v1.
METAL_SOURCE_DISK_REPLACEMENTS = (
    (b'#include "limen_metal4_source_disk.h"\n', b''),
    (b'static inline void limen_metal4_source_log(LimenMetal4Cache *cache, NSString *key,\n   NSString *source, const char *phase, double started, int success);\n', b''),
    (b'   limen_metal4_source_disk_prune(self);\n', b''),
    (b'   limen_metal4_source_disk_report(self);\n', b''),
    (b'   uint64_t archiveBudget = diskBudget - (limen_metal4_capture_tree_bytes([directory stringByAppendingPathComponent:@"source-libraries-v1"]) ? limen_metal4_source_disk_budget(self) : 0);\n', b''),
    (b'      if (size > archiveBudget - total) {', b'      if (size > diskBudget - total) {'),
    (b'   double metalStarted = limen_metal4_clock();',
     b'   if (cache) __atomic_fetch_add(&cache->sourceCalls, 1, __ATOMIC_RELAXED);\n   limen_metal4_source_log(cache, key, source, "begin", requestStarted, -1);\n   double metalStarted = limen_metal4_clock();'),
    (b'   BOOL diskHit = NO;\n   id<MTLLibrary> library = limen_metal4_source_disk_library(cache, key, compiler, desc, error, &diskHit);',
     b'   id<MTLLibrary> library = [compiler newLibraryWithDescriptor:desc error:error];'),
    (b'   library = limen_metal4_capture_source(cache, library);\n',
     b'   library = limen_metal4_capture_source(cache, library);\n   if (cache) __atomic_fetch_add(&cache->sourceMetalNs,\n      (uint64_t)((limen_metal4_clock()-metalStarted)*1e9), __ATOMIC_RELAXED);\n'),
    (b'   limen_metal4_source_log(cache, key, source, diskHit ? "disk" : "end", metalStarted, library != nil);',
     b'   limen_metal4_source_log(cache, key, source, "end", metalStarted, library != nil);'),
    (b'   limen_metal4_end(cache, NO, "source", diskHit ? "disk" : "request", op);',
     b'   limen_metal4_end(cache, NO, "source", "request", op);'),
)


def codegen_bytes(name, data):
    if name == 'tools/limen_metal4_cache.h':
        old = METAL_SOURCE_DISK_REPLACEMENTS[4][0]
        new = old.replace(b'source-libraries-v1', b'source-libraries-v2')
        if data.count(new) == 1 and data.count(old) == 0:
            data = data.replace(new, old)
    if name == 'tools/limen_metal4_cache.h' and all(data.count(a) == 1 for a, _ in METAL_SOURCE_DISK_REPLACEMENTS):
        for new, old in METAL_SOURCE_DISK_REPLACEMENTS:
            data = data.replace(new, old)
    if name == 'tools/limen_metal4_cache.h' and data.count(METAL_ASYNC_SERIALIZER_GUARD) == 1:
        data = data.replace(METAL_ASYNC_SERIALIZER_GUARD, b'')
    if name == 'tools/limen_metal4_cache.h' and all(data.count(h) == n for h, n in METAL_CAPTURE_HOOKS):
        for hook, _ in METAL_CAPTURE_HOOKS:
            data = data.replace(hook, b'')
    if name == 'patches/kosmickrisp/0149-msc-pipeline-futures.patch':
        # These are CONTEXT in kk_shader_compile_event(), not added/deleted
        # pipeline code. No general context, metadata or hunk-number waiver.
        data = re.sub(rb'^       strstr\(reason, "unsupported"\)(?: \|\| strstr\(reason, "stages only"\))? \? "unsupported" : "other";$', b'       <diagnostic fallback reason classification>', data, flags=re.M)
        data = re.sub(rb'^    char line\[[0-9]+\];$', b'    char line[<diagnostic event buffer>];', data, flags=re.M)
    return data


def identity(revision, converter, inputs, classifications):
    records = []
    for name, data in sorted(inputs.items()):
        classification = classifications.get(name, "codegen")
        if classification not in {"codegen", "diagnostic", "shader-local"}:
            raise ValueError(f"invalid codegen classification: {name}")
        records.append(dict(path=name, classification=classification, sha256=sha(data),
                            codegen_sha256=sha(codegen_bytes(name, data))))
    declared = dict(key_format=FORMAT, mesa_revision=revision, converter_sha256=converter,
                    inputs=[(r["path"], r["codegen_sha256"]) for r in records if r["classification"] == "codegen"])
    digest = sha(json.dumps(declared, sort_keys=True, separators=(",", ":")).encode())
    return dict(codegen_identity=digest, **declared, records=records)


def builder_identity(root=ROOT, packed_draw_candidate=False):
    builder = (root / "scripts/build-kosmickrisp-host").read_text()
    paths = set(re.findall(r'\$project_dir/(patches/kosmickrisp/[^"\s]+\.patch|tools/[^"\s]+\.(?:h|c|m))', builder))
    if not packed_draw_candidate:
        paths.discard("patches/kosmickrisp/candidates/packed-msc-draw-record.patch")
    classes = dict(re.findall(r'^# codegen-class: (\S+) (codegen|diagnostic|shader-local)$', builder, re.M))
    revision = re.search(r'^mesa_revision=(\w+)$', builder, re.M)[1]
    pin = json.loads((root / "config/metal-shader-converter.json").read_text())
    converter = pin["files"]["lib/libmetalirconverter.dylib"]["sha256"]
    return identity(revision, converter, {p: (root/p).read_bytes() for p in paths}, classes)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--packed-draw-candidate", action="store_true")
    args = parser.parse_args()
    value = builder_identity(packed_draw_candidate=args.packed_draw_candidate)
    if args.output:
        args.output.write_text(json.dumps(value, sort_keys=True, indent=2) + "\n")
    print(value["codegen_identity"])
