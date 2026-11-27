"""Runtime-package metadata is sufficient to build a host-only app."""
import hashlib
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

from tools import runtime_requirement as rr

ROOT = Path(__file__).resolve().parents[2]


class RuntimeRequirementTests(unittest.TestCase):
    def test_delta_is_bounded_optional_and_uses_the_same_url_and_hash_rules(self):
        import copy
        record = self.record() | {"runtime_version": "5"}
        delta = dict(from_package_sha256="b" * 64, from_seed_sha256="c" * 64,
                     url="https://example.invalid/update.delta.tar.zst", sha256="d" * 64,
                     size=1024, workspace_bytes=1024**3)
        record["package_delta"] = delta
        self.assertEqual(rr.validate_record(record, "5", True), record)
        for field, value in (("url", "http://example.invalid/"), ("size", 4096),
                             ("workspace_bytes", -1), ("from_seed_sha256", "bad"),
                             ("sha256", "a" * 64)):
            bad = copy.deepcopy(record)
            bad["package_delta"][field] = value
            with self.assertRaises(ValueError):
                rr.validate_record(bad, "5", True)
        bad = copy.deepcopy(record)
        bad["package_delta"]["unknown"] = 1
        with self.assertRaises(ValueError):
            rr.validate_record(bad, "5", True)

    @unittest.skipUnless(shutil.which('zstd'), 'zstd is required for runtime packages')
    def test_first_manifest_consumes_zstd_tail_and_rejects_truncation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            expected = {'format_version': 1, 'runtime_version': '1'}
            raw = json.dumps(expected).encode()
            source = root / 'runtime.tar'
            with tarfile.open(source, 'w') as archive:
                for name, data in [('manifest.json', raw), ('payload.bin', os.urandom(1024 * 1024))]:
                    member = tarfile.TarInfo(name); member.size = len(data)
                    archive.addfile(member, io.BytesIO(data))
            package = root / 'runtime.tar.zst'
            subprocess.run(['zstd', '-q', str(source), '-o', str(package)], check=True)
            self.assertEqual(rr.read_package_manifest(package), expected)
            package.write_bytes(package.read_bytes()[:-64])
            with self.assertRaises((ValueError, RuntimeError, tarfile.TarError)):
                rr.read_package_manifest(package)

    def record(self):
        return {"format_version": 1, "runtime_version": "1", "package_url": "https://example.invalid/runtime-1.tar.zst",
                "package_sha256": "a" * 64, "package_size": 4096}

    def test_reviewed_metadata_needs_no_local_runtime_package(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "runtime.json"
            path.write_text(json.dumps(self.record()))
            result = subprocess.run([sys.executable, str(ROOT / "tools/runtime_requirement.py"),
                                     "--record", str(path), "--version", "1", "--release"],
                                    capture_output=True, text=True, check=False, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), self.record())
            self.assertEqual(list(Path(directory).iterdir()), [path])

    def test_record_url_cannot_be_overridden(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "runtime.json"
            path.write_text(json.dumps(self.record()))
            result = subprocess.run([sys.executable, str(ROOT / "tools/runtime_requirement.py"),
                                     "--record", str(path), "--version", "1", "--url", "https://other.invalid/runtime"],
                                    capture_output=True, text=True, check=False, timeout=5)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("cannot have its URL", result.stderr)

    def test_wrong_generation_is_rejected(self):
        with self.assertRaises(ValueError): rr.validate_record(self.record(), "2", True)

    def test_version_length_matches_the_runtime_and_machine_contract(self):
        record = dict(self.record(), runtime_version="v" * 65)
        with self.assertRaises(ValueError): rr.validate_record(record, "v" * 65, True)

    def test_unknown_fields_are_rejected(self):
        with self.assertRaises(ValueError): rr.validate_record(dict(self.record(), arbitrary="value"), "1", True)

    def test_invalid_sizes_and_hashes_are_rejected(self):
        for size in [0, -1, True, "4096", 2**64, 1.5]:
            with self.subTest(size=size), self.assertRaises(ValueError):
                rr.validate_record(dict(self.record(), package_size=size), "1", True)
        for digest in ["a" * 63, "G" * 64, None]:
            with self.subTest(digest=digest), self.assertRaises(ValueError):
                rr.validate_record(dict(self.record(), package_sha256=digest), "1", True)

    def test_local_urls_cannot_enter_release_records(self):
        record = dict(self.record(), package_url="file:///tmp/runtime.tar.zst")
        self.assertEqual(rr.validate_record(record, "1", False), record)
        with self.assertRaises(ValueError): rr.validate_record(record, "1", True)

    def test_invalid_urls_fail_before_download(self):
        for url in ["https://example.invalid:99999/file", "https://x.invalid/a\nb", "file://server/file"]:
            with self.subTest(url=url), self.assertRaises(ValueError): rr.validate_url(url, False)

    def test_package_metadata_matches_exact_bytes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "manifest.json").write_text(json.dumps({"format_version": 1, "runtime_version": "1"}))
            package = root / "runtime.tar.gz"
            subprocess.run(["/usr/bin/tar", "-C", str(root), "-czf", str(package), "manifest.json"], check=True)
            record = rr.from_package(package, "1", None, False)
            self.assertEqual(record["package_sha256"], hashlib.sha256(package.read_bytes()).hexdigest())
            self.assertEqual(record["package_size"], package.stat().st_size)
            self.assertEqual(record["package_url"], package.resolve().as_uri())
            with self.assertRaises(ValueError): rr.from_package(package, "2", None, False)
            with self.assertRaises(ValueError): rr.from_package(package, "1", None, True)

    def test_large_record_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "runtime.json"
            path.write_bytes(b" " * (rr.MAX_RECORD_BYTES + 1))
            with self.assertRaises(ValueError): rr.from_record(path, "1", True)

    def test_duplicate_metadata_fields_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "runtime.json"
            path.write_text(json.dumps(self.record())[:-1] + ', "runtime_version": "1"}')
            with self.assertRaises(ValueError): rr.from_record(path, "1", True)


if __name__ == "__main__":
    unittest.main()
