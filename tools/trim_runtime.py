#!/usr/bin/env python3
"""Prepare a staged player tree; never operate on an ext4 image or live disk.

Keep licences, source/build records, compiled locales and every selectable
graphics path. Debug splitting verifies executable sections/segments byte for
byte before publishing the replacement. The optional symbols archive's index
maps original and shipped hashes, GNU build IDs and retained PE CodeView data.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import struct
import subprocess
import tempfile

try:
    from tools.runtime_size import elf_sections, pe_debug_bytes
except ImportError:
    from runtime_size import elf_sections, pe_debug_bytes


def sha(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def image_identity(path: Path) -> tuple[dict, str | None]:
    """Fingerprint loader-visible payload; ignore debug sections and COFF table."""
    data = path.read_bytes()
    if data[:4] == b"\x7fELF":
        wide = data[4] == 2
        endian = "<" if data[5] == 1 else ">"
        # Section-table coordinates aren't used by the loader. Objcopy moves
        # that table while preserving program headers and segment contents.
        normalized = bytearray(data)
        normalized[40 if wide else 32:48 if wide else 36] = bytes(8 if wide else 4)
        normalized[58 if wide else 46:64 if wide else 52] = bytes(6)
        offset = struct.unpack_from(endian + ("Q" if wide else "I"), data, 32 if wide else 28)[0]
        stride, count = struct.unpack_from(endian + "HH", data, 54 if wide else 42)
        identity = {}
        build_id = None
        for i in range(count):
            row = struct.unpack_from(endian + ("IIQQQQQQ" if wide else "IIIIIIII"), data, offset + i * stride)
            kind = row[0]
            start, size = (row[2], row[5]) if wide else (row[1], row[4])
            if kind in (1, 2, 3, 4):  # LOAD, DYNAMIC, INTERP, NOTE
                identity[str(i)] = hashlib.sha256(normalized[start:start + size]).hexdigest()
            if kind == 4:
                pos = start
                while pos + 12 <= start + size:
                    names, desc, note = struct.unpack_from(endian + "III", data, pos)
                    name = data[pos + 12:pos + 12 + names]
                    desc_start = pos + 12 + ((names + 3) & ~3)
                    if name == b"GNU\0" and note == 3:
                        build_id = data[desc_start:desc_start + desc].hex()
                    pos = desc_start + ((desc + 3) & ~3)
        return identity, build_id
    if data[:2] == b"MZ":
        offset = int.from_bytes(data[60:64], "little")
        coff = data[offset:offset + 24]
        count = int.from_bytes(coff[6:8], "little")
        optional = int.from_bytes(coff[20:22], "little")
        symbols = int.from_bytes(coff[12:16], "little")
        nsyms = int.from_bytes(coff[16:20], "little")
        strings = data[symbols + nsyms * 18:] if symbols else b""
        identity = {"machine": coff[4:6].hex(), "wine_marker": data[64:96].hex()}
        # Keep entry point, image base, alignments, subsystem, mitigation flags,
        # sizes and every data-directory RVA/length as well as section bytes.
        header = bytearray(data[offset + 24:offset + 24 + optional])
        # Discarded debug sections reduce initialized-data and reserved-image
        # totals. Every retained section must still fit the declared image.
        image_size = int.from_bytes(header[56:60], "little")
        header[8:12] = bytes(4)
        header[56:60] = bytes(4)
        # LLVM clears the optional file checksum after editing a user-mode
        # image. Distribution hashes authenticate the new bytes instead.
        header[64:68] = bytes(4)
        identity["optional_header"] = header.hex()
        for i in range(count):
            row = data[offset + 24 + optional + i * 40:offset + 24 + optional + (i + 1) * 40]
            name = row[:8].rstrip(b"\0")
            if name.startswith(b"/") and name[1:].isdigit():
                name = strings[int(name[1:]):].split(b"\0", 1)[0]
            if name.startswith((b".debug", b".zdebug")):
                continue
            size, raw = struct.unpack_from("<II", row, 16)
            virtual_size = int.from_bytes(row[8:12], "little")
            if int.from_bytes(row[12:16], "little") + virtual_size > image_size:
                raise ValueError("retained PE section exceeds SizeOfImage")
            # Preserve RVAs, virtual sizes, flags, bytes (including CodeView,
            # imports/exports, relocations, unwind and ARM64EC CHPE metadata).
            identity[name.decode("ascii", "replace")] = [row[8:16].hex(), row[36:40].hex(),
                hashlib.sha256(data[raw:raw + min(size, virtual_size or size)]).hexdigest()]
        return identity, None
    raise ValueError("not an executable image")


def split_debug(path: Path, root: Path, symbols: Path, objcopy: str) -> dict | None:
    with path.open("rb") as source:
        magic = source.read(4)
    if magic == b"\x7fELF":
        sections = elf_sections(path)
        if not any(s in sections for s in (".debug_info", ".zdebug_info")):
            return None
        before, build_id = image_identity(path)
        # An old component without a mapped build ID must be rebuilt first.
        if not build_id:
            return None
        symbol_name = f".build-id/{build_id[:2]}/{build_id[2:]}.debug"
    elif magic[:2] == b"MZ" and pe_debug_bytes(path):
        before, build_id = image_identity(path)
        symbol_name = f"pe/{sha(path)}.debug"
    else:
        return None
    original_size, original_sha = path.stat().st_size, sha(path)
    debug = symbols / symbol_name
    debug.parent.mkdir(parents=True, exist_ok=True)
    if not debug.exists():
        subprocess.run([objcopy, "--only-keep-debug", str(path), str(debug)], check=True, capture_output=True)
    fd, name = tempfile.mkstemp(prefix=".strip-", dir=path.parent)
    os.close(fd)
    replacement = Path(name)
    try:
        strip_args = (["--strip-debug", "--keep-section=.debug_gdb_scripts"]
                      if magic == b"\x7fELF" else ["--strip-all"])
        # Rust marks this debugger-registration section SHF_ALLOC. Although it
        # isn't executable, keep its mapped bytes just like every other LOAD.
        subprocess.run([objcopy, *strip_args, str(path), str(replacement)],
                       check=True, capture_output=True)
        if build_id:
            subprocess.run([objcopy, f"--add-gnu-debuglink={debug}", str(replacement)], check=True, capture_output=True)
        if image_identity(replacement) != (before, build_id):
            raise ValueError(f"debug split changed loaded bytes: {path.relative_to(root)}")
        replacement.chmod(stat.S_IMODE(path.stat().st_mode))
        os.replace(replacement, path)
    finally:
        replacement.unlink(missing_ok=True)
    return {"path": path.relative_to(root).as_posix(), "original_sha256": original_sha,
            "sha256": sha(path), "original_size": original_size, "size": path.stat().st_size,
            "build_id": build_id, "symbols": symbol_name, "symbols_sha256": sha(debug)}


def trim(root: Path, symbols: Path, objcopy: str, preserve_index: bool = False) -> dict:
    if root.is_symlink() or not root.is_dir() or symbols.exists():
        raise ValueError("need a staging directory and a new symbols directory")
    symbols.mkdir(parents=True)
    removed = []
    # The app only launches native Proton. FEX still needs this root's ELF
    # loader/shared libraries, never its root login or parallel Wine. The
    # Docker-exported root home can contain an unused host-emulation alias.
    unused = ["opt/limen/x86-rootfs/usr/lib/x86_64-linux-gnu/wine",
              "opt/limen/x86-rootfs/usr/lib/wine",
              "opt/limen/x86-rootfs/root",
              "opt/limen/proton/proton.orig"]
    # This VMM exposes virtio-gpu, never PCI/platform hardware. Keep Venus and
    # Lavapipe, including diagnostic menu rows; gfxstream isn't shipped.
    for name in ("asahi", "broadcom", "freedreno", "gfxstream", "intel", "nouveau", "panfrost", "powervr_mesa", "radeon"):
        unused.append(f"usr/lib/aarch64-linux-gnu/libvulkan_{name}.so")
    for name in ("asahi", "broadcom", "freedreno", "gfxstream_vk", "intel", "nouveau", "panfrost", "powervr_mesa", "radeon"):
        unused.append(f"usr/share/vulkan/icd.d/{name}_icd.json")
    for relative in unused:
        path = root / relative
        if not path.exists() or path.is_symlink():
            continue
        size = (sum(p.stat().st_size for p in path.rglob("*") if p.is_file() and not p.is_symlink())
                if path.is_dir() else path.stat().st_size)
        removed.append({"path": relative, "bytes": size})
        if path.is_dir():
            shutil.rmtree(path)
        else:
            path.unlink()
    rows = []
    # Only immutable executable payload. Don't touch user state or fixtures.
    for parent, dirs, names in os.walk(root, followlinks=False):
        dirs.sort()
        for name in sorted(names):
            path = Path(parent) / name
            if path.is_symlink() or not path.is_file():
                continue
            row = split_debug(path, root, symbols, objcopy)
            if row:
                rows.append(row)
    # Compiled locale-archive remains. Keep original copyright/licence and
    # independently built component records consumed by the notice collector.
    prune_dirs = ("usr/share/man", "usr/share/info", "usr/include", "usr/share/i18n",
                     "opt/limen/x86-rootfs/usr/share/man", "opt/limen/x86-rootfs/usr/share/info",
                     "opt/limen/x86-rootfs/usr/include", "opt/limen/x86-rootfs/usr/share/i18n")
    # Developer overlays need their compilation headers/docs. Only reapply
    # binary splitting there so signed player artifacts remain identical.
    for relative in (() if preserve_index else prune_dirs):
        directory = root / relative
        if directory.is_dir() and not directory.is_symlink():
            size = sum(p.stat().st_size for p in directory.rglob("*") if p.is_file() and not p.is_symlink())
            removed.append({"path": relative, "bytes": size})
            shutil.rmtree(directory)
    for prefix in (() if preserve_index else ("usr/share/doc", "opt/limen/x86-rootfs/usr/share/doc")):
        for path in sorted((root / prefix).rglob("*")):
            if (not path.is_symlink() and path.is_file() and "limen-build" not in path.parts
                    and path.name.lower().startswith(("changelog", "readme", "news", "todo", "manpage"))):
                removed.append({"path": path.relative_to(root).as_posix(), "bytes": path.stat().st_size})
                path.unlink()
    # Standalone POD files are manuals. Perl's .pm/.al/.bs modules and their
    # embedded documentation remain byte-identical for installed loaders.
    for prefix in (() if preserve_index else ("usr/share/perl", "opt/limen/x86-rootfs/usr/share/perl")):
        for path in sorted((root / prefix).rglob("*.pod")):
            if path.is_file() and not path.is_symlink():
                removed.append({"path": path.relative_to(root).as_posix(), "bytes": path.stat().st_size})
                path.unlink()
    # Perl's interpreter and compiled modules stay. These are XS development
    # headers, used to build extensions rather than load an installed module.
    header_patterns = ("usr/lib/aarch64-linux-gnu/perl/*/CORE/*.h", "usr/share/perl/*/Encode/encode.h")
    for pattern in (() if preserve_index else header_patterns):
        for path in sorted(root.glob(pattern)):
            if path.is_file() and not path.is_symlink():
                removed.append({"path": path.relative_to(root).as_posix(), "bytes": path.stat().st_size})
                path.unlink()
    # Hardlink only immutable, root-owned Proton payload. Keep paths and modes;
    # never coalesce configuration, Python caches, home files or package records.
    seen = {}
    links = []
    for path in sorted((root / "opt/limen/proton").rglob("*")):
        if path.is_symlink() or not path.is_file() or path.stat().st_size < 4096:
            continue
        metadata = path.stat()
        key = (metadata.st_size, stat.S_IMODE(metadata.st_mode), metadata.st_uid, metadata.st_gid, sha(path))
        if key in seen and not os.path.samefile(path, seen[key]):
            temporary = path.with_name(path.name + ".limen-link")
            os.link(seen[key], temporary)
            os.replace(temporary, path)
            links.append({"path": path.relative_to(root).as_posix(), "target": seen[key].relative_to(root).as_posix(), "bytes": metadata.st_size})
        else:
            seen[key] = path
    record = {"schema_version": 1, "split_debug": rows, "removed": removed, "hardlinks": links}
    (symbols / "index.json").write_text(json.dumps(record, indent=2, sort_keys=True) + "\n")
    index = root / "usr/local/share/limen/runtime-symbols.json"
    index.parent.mkdir(parents=True, exist_ok=True)
    if not preserve_index:
        index.write_text(json.dumps(record, indent=2, sort_keys=True) + "\n")
    return record


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--symbols", required=True, type=Path)
    parser.add_argument("--objcopy", default="llvm-objcopy")
    parser.add_argument("--preserve-index", action="store_true",
                        help="reapply after developer overlay without changing signed player index")
    args = parser.parse_args()
    record = trim(args.root, args.symbols, args.objcopy, args.preserve_index)
    print(json.dumps({"split_files": len(record["split_debug"]),
                      "debug_bytes_removed": sum(r["original_size"] - r["size"] for r in record["split_debug"]),
                      "data_bytes_removed": sum(r["bytes"] for r in record["removed"]),
                      "hardlink_bytes_saved": sum(r["bytes"] for r in record["hardlinks"])}))


if __name__ == "__main__":
    main()
