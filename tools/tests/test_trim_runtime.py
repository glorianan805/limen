import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from tools.trim_runtime import image_identity, trim


class RuntimeTrimTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.work = Path(self.temp.name)
        self.root = self.work / "root"
        self.root.mkdir()
        self.objcopy = shutil.which("llvm-objcopy") or "/opt/homebrew/opt/llvm/bin/llvm-objcopy"

    def file(self, path, contents=b"fixture"):
        result = self.root / path
        result.parent.mkdir(parents=True, exist_ok=True)
        result.write_bytes(contents)
        return result

    def test_unused_payload_removed_but_locales_licences_and_software_routes_survive(self):
        alias = self.root / "opt/limen/x86-rootfs/root" / ("." + "cache") / "rosetta"
        alias.parent.mkdir(parents=True)
        alias.symlink_to("/host-only-cache")
        removed = ["usr/share/i18n/locales/fr_FR", "usr/include/unused.h",
                   "usr/share/perl/5.40.1/Pod/perldiag.pod", "usr/share/doc/fixture/MANPAGE.md",
                   "opt/limen/x86-rootfs/usr/lib/x86_64-linux-gnu/wine/x86_64-windows/kernel32.dll",
                   "usr/lib/aarch64-linux-gnu/libvulkan_gfxstream.so",
                   "usr/lib/aarch64-linux-gnu/perl/5.40.1/CORE/perl.h"]
        kept = ["usr/lib/locale/locale-archive", "usr/share/fonts/default.ttf",
                "usr/share/perl/5.40.1/Pod/Simple.pm",
                "usr/share/doc/libc6/copyright", "usr/share/doc/earlyoom/limen/limen-pressure.h",
                "usr/lib/aarch64-linux-gnu/libvulkan_lvp.so",
                "usr/lib/aarch64-linux-gnu/libvulkan_virtio.so",
                "opt/limen/proton/files/lib/wine/i386-windows/kernel32.dll",
                "opt/limen/x86-rootfs/usr/lib/x86_64-linux-gnu/libc.so.6",
                "usr/lib/aarch64-linux-gnu/perl/5.40.1/auto/Encode/Encode.so"]
        for path in removed + kept:
            self.file(path)
        record = trim(self.root, self.work / "symbols", self.objcopy)
        self.assertFalse(alias.is_symlink())
        for path in removed:
            self.assertFalse((self.root / path).exists(), path)
        for path in kept:
            self.assertEqual((self.root / path).read_bytes(), b"fixture", path)
        self.assertTrue(record["removed"])

    def test_hardlinks_keep_paths_bytes_and_modes_without_coalescing_state(self):
        first = self.file("opt/limen/proton/files/a.dll", b"a" * 8192)
        second = self.file("opt/limen/proton/files/b.dll", b"a" * 8192)
        other_mode = self.file("opt/limen/proton/files/c.dll", b"a" * 8192)
        other_mode.chmod(0o755)
        state = self.file("home/limen/state", b"a" * 8192)
        trim(self.root, self.work / "symbols", self.objcopy)
        self.assertTrue(os.path.samefile(first, second))
        self.assertFalse(os.path.samefile(first, other_mode))
        self.assertFalse(os.path.samefile(first, state))

    def test_docker_rosetta_directory_is_not_a_runtime_component(self):
        path = self.root / "opt/limen/x86-rootfs/root" / ("." + "cache") / "rosetta"
        path.mkdir(parents=True)
        trim(self.root, self.work / "symbols", self.objcopy)
        self.assertFalse(path.exists())

    def test_developer_overlay_keeps_compilation_headers_and_existing_player_index(self):
        header = self.file("usr/include/fixture.h")
        docs = self.file("usr/share/doc/compiler/README")
        index = self.file("usr/local/share/limen/runtime-symbols.json", b"player index")
        trim(self.root, self.work / "developer-symbols", self.objcopy, preserve_index=True)
        self.assertTrue(header.exists())
        self.assertTrue(docs.exists())
        self.assertEqual(index.read_bytes(), b"player index")

    def test_real_aarch64_elf_keeps_loaded_segments_build_id_and_debug_link(self):
        compiler = shutil.which("clang")
        if Path("/opt/homebrew/opt/llvm/bin/clang").exists():
            compiler = "/opt/homebrew/opt/llvm/bin/clang"
        if not compiler or not Path(self.objcopy).is_file() and not shutil.which(self.objcopy):
            self.skipTest("LLVM compiler/objcopy unavailable")
        source = self.work / "entry.c"
        source.write_text('asm(".section .debug_gdb_scripts,\\\"a\\\",@progbits\\n.byte 1,2,3\\n.text");\nint entry(void) { return 42; }\n')
        binary = self.root / "probe"
        subprocess.run([compiler, "--target=aarch64-none-elf", "-fuse-ld=lld", "-g", "-nostdlib",
                        "-Wl,--build-id=sha1", "-Wl,-e,entry", str(source), "-o", str(binary)],
                       check=True, capture_output=True)
        original = image_identity(binary)
        original_bytes = binary.read_bytes()
        self.assertIsNotNone(original[1])
        record = trim(self.root, self.work / "symbols", self.objcopy)
        self.assertEqual(original, image_identity(binary))
        row, = record["split_debug"]
        self.assertLess(row["size"], row["original_size"])
        self.assertTrue((self.work / "symbols" / row["symbols"]).exists())
        self.assertIn(b".gnu_debuglink", binary.read_bytes())
        self.assertEqual(json.loads((self.root / "usr/local/share/limen/runtime-symbols.json").read_text()), record)
        shipped = binary.read_bytes()
        # Developer export reintroduces the same unstripped distro binary.
        # Reapplying must reproduce the player bytes and keep its signed index.
        binary.write_bytes(original_bytes)
        trim(self.root, self.work / "developer-symbols", self.objcopy, preserve_index=True)
        self.assertEqual(binary.read_bytes(), shipped)
        self.assertEqual(json.loads((self.root / "usr/local/share/limen/runtime-symbols.json").read_text()), record)

    def test_real_pe_keeps_loader_header_and_detects_entrypoint_changes(self):
        compiler = Path("/opt/homebrew/opt/llvm/bin/clang")
        if not compiler.exists():
            self.skipTest("LLVM cross compiler unavailable")
        source = self.work / "entry.c"
        source.write_text("int entry(void) { return 42; }\n")
        binary = self.root / "probe.exe"
        subprocess.run([str(compiler), "--target=i686-w64-mingw32", "-fuse-ld=lld",
                        "-g", "-nostdlib", "-Wl,--entry,_entry", "-Wl,--file-alignment,4096",
                        str(source), "-o", str(binary)],
                       check=True, capture_output=True)
        original = image_identity(binary)
        trim(self.root, self.work / "symbols", self.objcopy)
        self.assertEqual(original, image_identity(binary))
        data = bytearray(binary.read_bytes())
        offset = int.from_bytes(data[60:64], "little") + 24 + 16
        data[offset] ^= 1
        binary.write_bytes(data)
        self.assertNotEqual(original, image_identity(binary))


if __name__ == "__main__":
    unittest.main()
