#!/usr/bin/env python3
"""Inventory recorded MSC address/memory exclusions without compiling or executing.

Read Fossilize records and SPIR-V directly. Reachability follows function calls,
not constant-folding/control-flow feasibility; this is a conservative source
inventory, not proof that a memory access executes for a particular draw.
"""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import struct
import zlib


def sha(data):
    return hashlib.sha256(data).hexdigest()


def archive(path):
    data = path.read_bytes()
    if data[:12] != b"\x81FOSSILIZEDB":
        raise ValueError(f"invalid archive magic: {path}")
    records = []
    offset = 16
    while offset < len(data):
        if offset + 56 > len(data):
            raise ValueError("truncated record header")
        ident = data[offset:offset + 40].decode("ascii")
        size, fmt, crc, inflated = struct.unpack_from("<IIII", data, offset + 40)
        offset += 56
        payload = data[offset:offset + size]
        offset += size
        if len(payload) != size:
            raise ValueError("truncated record payload")
        if fmt == 2:
            payload = zlib.decompress(payload)
        elif fmt != 1:
            raise ValueError(f"unknown payload format {fmt}")
        if len(payload) != inflated:
            raise ValueError("inflated payload length mismatch")
        end = payload.find(b"\0")
        document = json.loads(payload if end < 0 else payload[:end])
        records.append((int(ident[:24], 16), ident[24:], document,
                        payload[end + 1:] if end >= 0 else b""))
    return data, records


def varint_words(payload, count):
    words, offset = [], 0
    for _ in range(count):
        word, shift = 0, 0
        while True:
            byte = payload[offset]
            offset += 1
            word |= (byte & 127) << shift
            if not byte & 128:
                break
            shift += 7
            if shift > 28:
                raise ValueError("oversized SPIR-V varint")
        words.append(word)
    if offset != len(payload):
        raise ValueError("unconsumed SPIR-V varint data")
    return words


def module(words, grammar):
    ops = {item["opcode"]: item for item in grammar["instructions"]}
    cap_names = {int(e["value"]): e["enumerant"]
                 for kind in grammar["operand_kinds"] if kind["kind"] == "Capability"
                 for e in kind["enumerants"]}
    instructions, offset, function = [], 5, None
    if len(words) < 5 or words[0] != 0x07230203:
        raise ValueError("invalid SPIR-V module")
    while offset < len(words):
        count, opcode = words[offset] >> 16, words[offset] & 65535
        if not count or offset + count > len(words):
            raise ValueError("truncated SPIR-V instruction")
        spec = ops[opcode]
        args = words[offset + 1:offset + count]
        if spec["opname"] == "OpFunction":
            function = args[1]
        instructions.append((spec, args, function))
        if spec["opname"] == "OpFunctionEnd":
            function = None
        offset += count
    id_types, pointers, constants, calls, entries = {}, {}, {}, {}, []
    capabilities, memory_models = [], []
    for spec, args, function in instructions:
        name = spec["opname"]
        if any(x["kind"] == "IdResultType" for x in spec.get("operands", [])):
            id_types[args[1]] = args[0]
        if name == "OpTypePointer":
            pointers[args[0]] = args[1]
        elif name in ("OpConstant", "OpSpecConstant") and len(args) == 3:
            constants[args[1]] = args[2]
        elif name == "OpCapability":
            capabilities.append(cap_names.get(args[0], str(args[0])))
        elif name == "OpMemoryModel":
            memory_models.append(args)
        elif name == "OpEntryPoint":
            entries.append(args[1])
        elif name == "OpFunctionCall":
            calls.setdefault(function, set()).add(args[2])
    reachable, todo = set(), list(entries)
    while todo:
        function = todo.pop()
        if function not in reachable:
            reachable.add(function)
            todo.extend(calls.get(function, ()))
    physical, relevant, barriers = Counter(), Counter(), Counter()
    for spec, args, function in instructions:
        if function not in reachable:
            continue
        name = spec["opname"]
        pointer_arg = 2 if name == "OpLoad" or (
            name.startswith("OpAtomic") and name != "OpAtomicStore") else 0
        if name in ("OpLoad", "OpStore") or name.startswith("OpAtomic"):
            if pointers.get(id_types.get(args[pointer_arg])) == 5349:
                physical[name] += 1
        if (name.startswith(("OpGroupNonUniform", "OpAtomic")) or name in
                ("OpControlBarrier", "OpMemoryBarrier", "OpConvertUToPtr", "OpConvertPtrToU")):
            relevant[name] += 1
        if name in ("OpControlBarrier", "OpMemoryBarrier"):
            barriers[(name, tuple(constants.get(x, f"id:{x}") for x in args))] += 1
    return {
        "sha256": sha(struct.pack(f"<{len(words)}I", *words)),
        "word_count": len(words),
        "capabilities": capabilities,
        "memory_models": memory_models,
        "physical_pointer_type_count": sum(v == 5349 for v in pointers.values()),
        "entry_reachable_function_count": len(reachable),
        "reachable_physical_memory_ops": dict(sorted(physical.items())),
        "reachable_synchronization_and_subgroup_ops": dict(sorted(relevant.items())),
        "barriers": [{"opcode": name, "constant_operands": list(args), "count": count}
                     for (name, args), count in sorted(barriers.items())],
        "legacy_capability_rejections": sorted(set(capabilities) & {
            "VulkanMemoryModel", "GroupNonUniformShuffleRelative", "ShaderLayer"}),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--grammar", type=Path, required=True)
    parser.add_argument("--build11-logs", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    grammar_bytes = args.grammar.read_bytes()
    grammar = json.loads(grammar_bytes)
    result = {
        "schema": 1, "method": __doc__.strip(),
        "tool_sha256": sha(Path(__file__).read_bytes()),
        "grammar_sha256": sha(grammar_bytes), "archives": {},
    }
    for game in ("re4", "warframe"):
        path = args.corpus / f"{game}.foz"
        data, records = archive(path)
        shaders, pipelines = {}, {}
        for tag, ident, doc, payload in records:
            if tag == 4:
                for key, mod in doc["shaderModules"].items():
                    start, size = mod["varintOffset"], mod["varintSize"]
                    shaders[key] = module(varint_words(payload[start:start + size],
                                                       mod["codeSize"] // 4), grammar)
            if tag in (6, 7):
                kind = "graphics" if tag == 6 else "compute"
                for key, rec in doc[kind + "Pipelines"].items():
                    stages = rec["stages"] if kind == "graphics" else [rec["stage"]]
                    pipelines[key] = {
                        "kind": kind,
                        "stages": [{"stage": stage["stage"], "module": stage["module"]}
                                   for stage in stages],
                    }
        log_path = args.build11_logs / f"{game}-msc-1.stderr"
        log = log_path.read_bytes()
        matches = re.findall(
            r"physical buffer address or Vulkan memory model\n"
            r"Fossilize ERROR: Failed to create (\w+) pipeline for hash 0x([0-9a-f]+)",
            log.decode())
        excluded = []
        for kind, key in matches:
            record = pipelines[key]
            assert kind == record["kind"]
            excluded.append({"hash": key, **record})
        physical_records = {
            kind: sorted(key for key, record in pipelines.items()
                         if record["kind"] == kind and any(
                             shaders[stage["module"]]["reachable_physical_memory_ops"]
                             for stage in record["stages"]))
            for kind in ("compute", "graphics")}
        relevant_ids = {
            stage["module"] for record in pipelines.values() for stage in record["stages"]
            if (shaders[stage["module"]]["physical_pointer_type_count"] or
                shaders[stage["module"]]["legacy_capability_rejections"])}
        result["archives"][game] = {
            "path": str(path), "sha256": sha(data),
            "build11_log_sha256": sha(log),
            "pipeline_counts": dict(Counter(r["kind"] for r in pipelines.values())),
            "shader_module_count": len(shaders),
            "build11_reason_count": len(excluded),
            "build11_reason_records": excluded,
            "all_reachable_physical_memory_pipeline_counts":
                {kind: len(keys) for kind, keys in physical_records.items()},
            "all_reachable_physical_memory_pipeline_hashes": physical_records,
            "relevant_modules": {key: shaders[key] for key in sorted(relevant_ids)},
        }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps({game: {
        "legacy_reason_records": data["build11_reason_count"],
        "physical_memory_pipeline_counts": data["all_reachable_physical_memory_pipeline_counts"],
        "relevant_modules": len(data["relevant_modules"]),
    } for game, data in result["archives"].items()}, indent=2))


if __name__ == "__main__":
    main()
