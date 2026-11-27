"""Exercise the built Venus SHM helper's mapping and lifetime contract."""
import pathlib
import shutil
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
SOURCE = ROOT / "build/upstream/virglrenderer/src"


class VenusShmImportTests(unittest.TestCase):
    def test_mapping_survives_resource_and_original_allocation_release(self):
        header = SOURCE / "venus/vkr_host_memory.h"
        if not header.is_file() or "vkr_shm_import(" not in header.read_text():
            self.skipTest("build the pinned Venus host with the SHM import patch first")
        compiler = shutil.which("cc")
        if compiler is None:
            self.skipTest("C compiler unavailable")
        with tempfile.TemporaryDirectory(prefix="limen-shm-test-") as directory:
            binary = pathlib.Path(directory) / "test"
            subprocess.run([
                compiler, "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror",
                "-I", str(SOURCE), "-I", str(SOURCE / "mesa"),
                str(pathlib.Path(__file__).with_name("venus_shm_import.c")),
                "-o", str(binary),
            ], check=True, capture_output=True, text=True)
            completed = subprocess.run([str(binary)], check=True, capture_output=True, text=True)
            self.assertIn("independent lifetime", completed.stdout)
