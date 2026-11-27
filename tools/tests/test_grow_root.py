"""limen-grow-root grows the guest's ext4 root only when its disk grew."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "guest/runtime/limen-grow-root"
MKE2FS = shutil.which("mke2fs") or "/opt/homebrew/opt/e2fsprogs/sbin/mke2fs"


def run(*args):
    result = subprocess.run([sys.executable, "-I", str(SCRIPT), *args],
                            capture_output=True, text=True)
    return result.returncode, result.stdout.strip()


@unittest.skipUnless(Path(MKE2FS).exists(), "needs e2fsprogs' mke2fs")
class GrowRootTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.image = Path(self.directory.name) / "root.ext4"
        with self.image.open("wb") as handle:
            handle.truncate(64 * 1024 * 1024)
        # The runtime image's options: 4 KiB blocks, 64bit, resize_inode.
        subprocess.run([MKE2FS, "-q", "-F", "-t", "ext4", "-b", "4096", "-m", "0",
                        "-O", "64bit", str(self.image)], check=True)
        self.size = Path(self.directory.name) / "size"

    def tearDown(self):
        self.directory.cleanup()

    def sectors(self, mib):
        self.size.write_text(f"{mib * 2048}\n")

    def test_reports_the_grow_it_would_make(self):
        self.sectors(256)
        self.assertEqual(run("--dry-run", str(self.image), str(self.size), "/"),
                         (0, f"LIMEN_ROOT_SIZE:grown:{64 << 20}->{256 << 20}"))

    def test_never_shrinks_or_regrows(self):
        for mib in (64, 32):
            with self.subTest(mib=mib):
                self.sectors(mib)
                self.assertEqual(run(str(self.image), str(self.size), "/"),
                                 (0, f"LIMEN_ROOT_SIZE:unchanged:{64 << 20}"))

    def test_a_disk_without_ext4_fails_without_growing(self):
        self.sectors(256)
        other = Path(self.directory.name) / "blank"
        other.write_bytes(bytes(4096))
        status, out = run(str(other), str(self.size), "/")
        self.assertEqual(status, 1)
        self.assertTrue(out.startswith("LIMEN_ROOT_SIZE:grow-failed:"), out)


if __name__ == "__main__":
    unittest.main()
