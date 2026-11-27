#!/usr/bin/env python3
"""Measure a stopped guest's extracted tree, without following guest symlinks.

Bytes are logical regular-file bytes, not APFS allocation. Component and directory
tables overlap deliberately; duplicate savings require matching mode as well as
content. No file is removed by this tool.
"""
from __future__ import annotations

import argparse
from collections import defaultdict
import hashlib
import json
import os
from pathlib import Path
import stat
import struct


def elf_sections(path: Path) -> dict[str, int]:
    """Read section sizes only; never load or execute a guest binary."""
    with path.open("rb") as source:
        header = source.read(64)
        if header[:4] != b"\x7fELF" or header[4] not in (1, 2) or header[5] not in (1, 2):
            return {}
        endian = "<" if header[5] == 1 else ">"
        wide = header[4] == 2
        offset = struct.unpack_from(endian + ("Q" if wide else "I"), header, 40 if wide else 32)[0]
        stride, count, strings = struct.unpack_from(endian + "HHH", header, 58 if wide else 46)
        if not count or strings >= count or stride < (64 if wide else 40):
            return {}
        source.seek(offset)
        table = source.read(stride * count)
        fmt = endian + ("IIQQQQIIQQ" if wide else "IIIIIIIIII")
        rows = [struct.unpack_from(fmt, table, i * stride) for i in range(count)]
        source.seek(rows[strings][4])
        names = source.read(rows[strings][5])
        return {names[row[0]:].split(b"\0", 1)[0].decode("ascii", "replace"): row[5]
                for row in rows if row[1] != 8}  # SHT_NOBITS occupies no file bytes


def pe_debug_bytes(path: Path) -> int:
    with path.open("rb") as source:
        header = source.read(64)
        if header[:2] != b"MZ" or len(header) < 64:
            return 0
        source.seek(int.from_bytes(header[60:64], "little"))
        coff = source.read(24)
        if coff[:4] != b"PE\0\0":
            return 0
        count = int.from_bytes(coff[6:8], "little")
        symbols = int.from_bytes(coff[12:16], "little")
        symbol_count = int.from_bytes(coff[16:20], "little")
        source.seek(int.from_bytes(coff[20:22], "little"), 1)
        sections = source.read(count * 40)
        strings = b""
        if symbols:
            source.seek(symbols + symbol_count * 18)
            length = int.from_bytes(source.read(4), "little")
            strings = b"\0" * 4 + source.read(max(0, length - 4))
        total = symbol_count * 18 + len(strings)
        for offset in range(0, len(sections), 40):
            name = sections[offset:offset + 8].rstrip(b"\0")
            if name.startswith(b"/") and name[1:].isdigit():
                name = strings[int(name[1:]):].split(b"\0", 1)[0]
            if name.startswith((b".debug", b".zdebug")):
                total += int.from_bytes(sections[offset + 16:offset + 20], "little")
        return total


COMPONENTS = {
    "Proton/Wine": ("opt/limen/proton/",),
    "FEX": ("usr/bin/FEX", "usr/lib/fex-emu/", "usr/lib/aarch64-linux-gnu/fex-emu/", "usr/share/fex-emu/"),
    "x86 compatibility root": ("opt/limen/x86-rootfs/",),
    "Steam client": ("opt/limen/steam/", "opt/limen/steam-client/"),
    "FEX Steam tool": ("opt/limen/fex-steam/",),
    "Neptune": ("opt/limen/neptune/",),
    "Chromium": ("opt/limen/chromium/",),
}


def measure(root: Path) -> dict:
    directories = defaultdict(int)
    components = defaultdict(int)
    categories = defaultdict(int)
    duplicates = defaultdict(list)
    files = []
    debug = []
    seen = set()
    unique = 0
    for parent, dirs, names in os.walk(root, followlinks=False):
        dirs.sort()
        for name in sorted(names):
            path = Path(parent) / name
            metadata = path.lstat()
            if not stat.S_ISREG(metadata.st_mode):
                continue
            relative = path.relative_to(root).as_posix()
            size = metadata.st_size
            files.append({"path": relative, "size": size})
            identity = (metadata.st_dev, metadata.st_ino)
            if identity not in seen:
                unique += size
                seen.add(identity)
            pieces = relative.split("/")
            for depth in range(1, min(5, len(pieces))):
                directories["/" + "/".join(pieces[:depth])] += size
            for component, prefixes in COMPONENTS.items():
                if relative.startswith(prefixes):
                    components[component] += size
            for label in ("i386-windows", "x86_64-windows", "aarch64-windows", "aarch64-unix", "i386-unix", "x86_64-unix"):
                if label in pieces:
                    categories[label] += size
            for label, matched in {
                "docs": "doc" in pieces or "docs" in pieces,
                "man": "man" in pieces,
                "locales": any(p in pieces for p in ("locale", "locales", "locale-archive")),
                "headers": "include" in pieces or name.endswith(".h"),
                "static libraries": name.endswith(".a"),
                "firmware": "firmware" in pieces,
                "Python": any(p.startswith("python") for p in pieces),
                "fonts": "fonts" in pieces,
                "icons": "icons" in pieces,
                "prewarm caches": any("prewarm" in p for p in pieces),
                "Mesa libraries": ("mesa" in relative.lower() or "/dri/" in relative
                                   or name.startswith(("libvulkan_", "libgallium", "libEGL_mesa", "libGLX_mesa"))),
            }.items():
                if matched:
                    categories[label] += size
            sections = elf_sections(path)
            categories["PE debug and COFF symbols"] += pe_debug_bytes(path)
            debug_size = sum(value for key, value in sections.items() if key.startswith((".debug", ".zdebug")))
            if debug_size:
                debug.append({"path": relative, "bytes": debug_size, "build_id": ".note.gnu.build-id" in sections})
                categories["ELF DWARF sections"] += debug_size
            if size >= 4096:
                with path.open("rb") as source:
                    digest = hashlib.file_digest(source, "sha256").hexdigest()
                duplicates[(size, stat.S_IMODE(metadata.st_mode), digest)].append(relative)
    groups = [{"size": key[0], "sha256": key[2], "paths": paths,
               "potential_saving": key[0] * (len(paths) - 1)}
              for key, paths in duplicates.items() if len(paths) > 1]
    return {"logical_bytes": sum(row["size"] for row in files), "unique_inode_bytes": unique,
            "regular_files": len(files), "directories": dict(sorted(directories.items())),
            "components": dict(sorted(components.items())), "categories": dict(sorted(categories.items())),
            "largest_files": sorted(files, key=lambda row: row["size"], reverse=True)[:100],
            "debug_files": debug, "duplicates": sorted(groups, key=lambda row: row["potential_saving"], reverse=True)}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output.write_text(json.dumps(measure(args.root), indent=2, sort_keys=True) + "\n")


if __name__ == "__main__":
    main()
