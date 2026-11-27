"""The app build's seed index staging: made once per seed, never trusted from the cache."""
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest

ZSTD = shutil.which("zstd")
TOOL = Path(__file__).resolve().parents[1] / "runtime_seed_index.py"


def package(directory: Path, seed: bytes) -> tuple[Path, str]:
    import hashlib
    digest = hashlib.sha256(seed).hexdigest()
    manifest = json.dumps({"files": {"guest_seed": {"sha256": digest}}}).encode()
    raw = directory / "package.tar"
    with tarfile.open(raw, "w") as archive:
        for name, data in (("manifest.json", manifest), ("kernel/Image", b"kernel"),
                           ("guest-seed/runtime-root.ext4.tar.zst", seed)):
            info = tarfile.TarInfo(name); info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
    packed = directory / "package.tar.zst"
    subprocess.run([ZSTD, "-q", "-f", str(raw), "-o", str(packed)], check=True)
    return packed, digest


@unittest.skipUnless(ZSTD, "needs zstd")
class SeedIndexStagingTests(unittest.TestCase):
    def run_tool(self, directory, packed, tool):
        return subprocess.run([sys.executable, str(TOOL), "--package", str(packed),
                               "--output", str(directory / "bundle/config/runtime-seed-index.json.zst"),
                               "--tool", str(tool), "--zstd", ZSTD, "--debugfs", "/usr/bin/true",
                               "--e2fsck", "/usr/bin/true", "--cache", str(directory / "cache")],
                              capture_output=True, text=True)

    def test_index_is_made_once_and_a_wrong_cached_one_is_remade(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            image = io.BytesIO()
            with tarfile.open(fileobj=image, mode="w") as archive:
                data = b"\0" * 8192 + b"ext4 image bytes"
                info = tarfile.TarInfo("runtime-root.ext4"); info.size = len(data)
                archive.addfile(info, io.BytesIO(data))
            (directory / "seed.tar").write_bytes(image.getvalue())
            subprocess.run([ZSTD, "-q", "-f", str(directory / "seed.tar"), "-o", str(directory / "seed.tar.zst")],
                           check=True)
            packed, digest = package(directory, (directory / "seed.tar.zst").read_bytes())
            # A stand-in for limen-seed-index: records its calls, checks it was
            # given the unpacked image and the seed, and writes a valid index.
            tool = directory / "limen-seed-index"
            tool.write_text(f"""#!{sys.executable}
import hashlib, json, subprocess, sys
from pathlib import Path
args = dict(zip(sys.argv[1::2], sys.argv[2::2]))
assert Path(args["--image"]).read_bytes().endswith(b"ext4 image bytes")
seed = hashlib.sha256(Path(args["--seed-archive"]).read_bytes()).hexdigest()
zstd = Path(sys.argv[0]).parent / "zstd"
assert zstd.exists(), "zstd must sit beside the tool"
plain = Path(args["--output"] + ".json")
plain.write_text(json.dumps(dict(format_version=1, seed_archive_sha256=seed, entries=[dict(p="/opt")])))
subprocess.run([str(zstd), "-q", "-f", str(plain), "-o", args["--output"]], check=True)
with open({str(directory / "calls")!r}, "a") as log:
    log.write("made\\n")
""")
            tool.chmod(0o755)
            first = self.run_tool(directory, packed, tool)
            self.assertEqual(first.returncode, 0, first.stderr)
            self.assertIn("made for seed", first.stdout)
            second = self.run_tool(directory, packed, tool)
            self.assertIn("reused for seed", second.stdout)
            self.assertEqual((directory / "calls").read_text(), "made\n")
            staged = directory / "bundle/config/runtime-seed-index.json.zst"
            value = json.loads(subprocess.run([ZSTD, "-qdc", str(staged)], check=True, capture_output=True).stdout)
            self.assertEqual(value["seed_archive_sha256"], digest)
            # A cached file that names another seed is not used.
            kept = directory / "cache" / (digest + ".json.zst")
            (directory / "other.json").write_text(json.dumps(dict(format_version=1, seed_archive_sha256="0" * 64,
                                                                   entries=[dict(p="/opt")])))
            subprocess.run([ZSTD, "-q", "-f", str(directory / "other.json"), "-o", str(kept)], check=True)
            third = self.run_tool(directory, packed, tool)
            self.assertIn("made for seed", third.stdout)
            self.assertEqual((directory / "calls").read_text(), "made\nmade\n")

    def test_a_package_whose_seed_does_not_match_its_manifest_is_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            packed, _ = package(directory, b"some seed")
            # Rewrite the manifest to claim another seed.
            raw = directory / "bad.tar"
            with tarfile.open(raw, "w") as archive:
                manifest = json.dumps({"files": {"guest_seed": {"sha256": "1" * 64}}}).encode()
                for name, data in (("manifest.json", manifest),
                                   ("guest-seed/runtime-root.ext4.tar.zst", b"some seed")):
                    info = tarfile.TarInfo(name); info.size = len(data)
                    archive.addfile(info, io.BytesIO(data))
            subprocess.run([ZSTD, "-q", "-f", str(raw), "-o", str(packed)], check=True)
            result = self.run_tool(directory, packed, Path("/usr/bin/true"))
            self.assertEqual(result.returncode, 1)
            self.assertIn("doesn't match its manifest", result.stderr)
            self.assertFalse((directory / "bundle").exists())


if __name__ == "__main__":
    unittest.main()
