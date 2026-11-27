#!/usr/bin/env python3
"""Failure-oriented CPU checks for the offline libkk generator in patch 0140."""
from __future__ import annotations

import copy
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile
import unittest

PATCH = Path(__file__).resolve().parents[2] / "patches/kosmickrisp/0140-precompile-internal-metal-libraries.patch"
SCRIPT = "src/kosmickrisp/libkk/precompile_libkk.py"


def generator_source():
    override = os.environ.get("LIMEN_LIBKK_GENERATOR")
    if override:
        return Path(override).read_text()
    text = PATCH.read_text()
    marker = "+++ b/" + SCRIPT + "\n"
    if text.count(marker) != 1:
        raise AssertionError("patch must add exactly one offline generator")
    section = text.split(marker, 1)[1]
    lines = []
    for line in section.splitlines():
        if line.startswith("--- ") or line.startswith("diff --git "):
            break
        if line.startswith("+"):
            lines.append(line[1:])
    return "\n".join(lines) + "\n"


def generated_pair(programs=None):
    if programs is None:
        programs = [
            ("LIBKK_FIRST", (32, 1, 1), b"kernel void main_entrypoint() {}\n"),
            ("LIBKK_SECOND", (1, 1, 1), b"kernel void main_entrypoint() { int different = 1; }\n"),
        ]
    names, arrays, mappings = [], [], []
    for i, (name, workgroup, source) in enumerate(programs):
        names.append(f"    {name} = {i},")
        data = struct.pack("<3H", *workgroup) + source + b"\0"
        data += bytes((-len(data)) % 4)
        words = struct.unpack("<" + "I" * (len(data) // 4), data)
        symbol = "program_" + str(i)
        arrays.append(f"static const uint32_t {symbol}[{len(words)}] = {{ " +
                      ", ".join(f"0x{x:08x}" for x in words) + " };")
        mappings.append(f"    [{name}] = {symbol},")
    header = "enum libkk_program {\n" + "\n".join(names) + "\n    LIBKK_NUM_PROGRAMS,\n};\n"
    source = "\n".join(arrays) + "\nconst uint32_t *libkk_AppleSilicon[LIBKK_NUM_PROGRAMS] = {\n" + "\n".join(mappings) + "\n};\n"
    return header, source


class OfflineLibkkTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.source = generator_source()
        cls.generator = {"__name__": "libkk_generator_test"}
        exec(compile(cls.source, SCRIPT, "exec"), cls.generator)
        cls.parse = staticmethod(cls.generator["programs_from_generated"])

    def test_complete_table_source_and_metadata(self):
        programs = self.parse(*generated_pair())
        self.assertEqual([p["name"] for p in programs], ["LIBKK_FIRST", "LIBKK_SECOND"])
        self.assertEqual(programs[0]["workgroup_size"], (32, 1, 1))
        self.assertEqual(programs[0]["source"], b"kernel void main_entrypoint() {}\n")
        self.assertEqual(programs[0]["source_sha256"],
                         hashlib.sha256(programs[0]["source"]).hexdigest())

    def test_new_enum_program_cannot_be_silently_omitted(self):
        header, source = generated_pair()
        header = header.replace("LIBKK_NUM_PROGRAMS,", "LIBKK_THIRD = 2, LIBKK_NUM_PROGRAMS,")
        with self.assertRaisesRegex(ValueError, "match exactly"):
            self.parse(header, source)

    def test_table_duplicate_alias_and_extra_blob_rejected(self):
        header, source = generated_pair()
        corruptions = [
            source.replace("[LIBKK_SECOND]", "[LIBKK_FIRST]"),
            source.replace("[LIBKK_SECOND] = program_1", "[LIBKK_SECOND] = program_0"),
            source + "\nstatic const uint32_t extra[1] = {0x00000000};\n",
        ]
        for corrupted in corruptions:
            with self.subTest(corruption=corrupted[-100:]), self.assertRaises(ValueError):
                self.parse(header, corrupted)

    def test_noncontiguous_or_duplicate_program_ids_rejected(self):
        header, source = generated_pair()
        for corrupted in (header.replace("SECOND = 1", "SECOND = 2"),
                          header.replace("LIBKK_SECOND", "LIBKK_FIRST")):
            with self.subTest(header=corrupted), self.assertRaises(ValueError):
                self.parse(corrupted, source)

    def test_word_count_and_expressions_rejected(self):
        header, source = generated_pair()
        array = re.search(r"program_0\[(\d+)\]", source)
        count = int(array.group(1))
        corruptions = [source.replace(f"program_0[{count}]", f"program_0[{count + 1}]"),
                       source.replace("0x00010020", "(1 << 16) | 32")]
        for corrupted in corruptions:
            with self.subTest(corruption=corrupted[:100]), self.assertRaises(ValueError):
                self.parse(header, corrupted)

    def test_zero_workgroup_and_trailing_source_data_rejected(self):
        for dims, code in [((0, 1, 1), b"kernel void main_entrypoint() {}"),
                           ((1, 1, 1), b"kernel void main_entrypoint() {}\0garbage")]:
            with self.subTest(dims=dims, code=code), self.assertRaises(ValueError):
                self.parse(*generated_pair([("LIBKK_FIRST", dims, code)]))

    def test_missing_or_multiple_entrypoints_rejected(self):
        for code in (b"kernel void renamed() {}",
                     b"kernel void main_entrypoint() {} kernel void surprise() {}"):
            with self.subTest(code=code), self.assertRaises(ValueError):
                self.parse(*generated_pair([("LIBKK_FIRST", (1, 1, 1), code)]))

    def test_identity_changes_for_source_binary_entry_options_and_workgroup(self):
        identity = self.generator["program_identity"]
        build = {"format": "libkk-metallib-v1", "msl_version": 0x40000,
                 "math_mode": "fast", "math_floating_point_functions": "fast",
                 "compiler_version": "test", "sdk_build_version": "test"}
        program = self.parse(*generated_pair())[0]
        program = {k: v for k, v in program.items() if k != "source"}
        program.update(binary_sha256="a" * 64, binary_size=24)
        original = identity(build, program)
        for field, value in (("source_sha256", "b" * 64), ("binary_sha256", "c" * 64),
                             ("entry_point", "other"), ("workgroup_size", (64, 1, 1))):
            changed = copy.deepcopy(program)
            changed[field] = value
            self.assertNotEqual(original, identity(build, changed), field)
        for field, value in (("msl_version", 0x40001), ("math_mode", "safe"),
                             ("math_floating_point_functions", "precise"),
                             ("compiler_version", "other"), ("sdk_build_version", "other")):
            changed = copy.deepcopy(build)
            changed[field] = value
            self.assertNotEqual(original, identity(changed, program), field)
        self.assertEqual(original, identity(dict(reversed(list(build.items()))), program))

    def run_failing_build(self, tool):
        with tempfile.TemporaryDirectory(prefix="libkk-generator-test-") as name:
            directory = Path(name)
            header, source = generated_pair()
            script = directory / "precompile_libkk.py"
            script.write_text(self.source)
            (directory / "input.h").write_text(header)
            (directory / "input.c").write_text(source)
            if tool == "missing":
                xcrun = directory / "missing-xcrun"
            else:
                xcrun = directory / "fake-xcrun"
                xcrun.write_text("#!" + sys.executable + "\nimport sys\n"
                                 "if '--version' in sys.argv or '--show-sdk-build-version' in sys.argv:\n"
                                 " print('fake toolchain')\n"
                                 "else:\n"
                                 " print('deliberate compiler failure', file=sys.stderr)\n"
                                 " sys.exit(9)\n")
                xcrun.chmod(0o755)
            command = [sys.executable, str(script),
                       "--input-header", str(directory / "input.h"),
                       "--input-source", str(directory / "input.c"),
                       "--output-header", str(directory / "output.h"),
                       "--output-source", str(directory / "output.c"),
                       "--output-manifest", str(directory / "output.json"),
                       "--xcrun", str(xcrun)]
            result = subprocess.run(command, text=True, capture_output=True, timeout=15)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("libkk offline compilation:", result.stderr)
            for suffix in ("h", "c", "json"):
                self.assertFalse((directory / ("output." + suffix)).exists())
            if tool != "missing":
                self.assertIn("deliberate compiler failure", result.stderr)

    def test_missing_tool_does_not_publish_source_fallback(self):
        self.run_failing_build("missing")

    def test_failed_compile_does_not_publish_partial_artifacts(self):
        self.run_failing_build("fails")


if __name__ == "__main__":
    unittest.main()
