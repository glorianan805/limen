"""Offline tests for exact-version, budgeted Debian source preparation."""
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from tools import prepare_debian_sources as sources

ROOT = Path(__file__).resolve().parents[2]
RESULTS = ROOT / "build/results/prerelease-notices-20261023/tests"


class DebianSourcePreparationTests(unittest.TestCase):
    def setUp(self):
        RESULTS.mkdir(parents=True, exist_ok=True)
        directory = tempfile.TemporaryDirectory(dir=RESULTS)
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def record(self, body):
        return dict(size=len(body), sha256=hashlib.sha256(body).hexdigest())

    def test_rejects_escape_duplicate_and_malformed_signed_paths(self):
        for path in ("../outside", "/outside", "a/../b", "./a", "a//b", ""):
            with self.subTest(path=path), self.assertRaises(ValueError):
                sources.safe_relative(path)
        row = "a" * 64 + " 1 file\n"
        with self.assertRaises(ValueError):
            sources.checksums(row * 2)
        with self.assertRaises(ValueError):
            sources.checksums("invalid 1 file")

    def test_cached_file_must_still_match_signed_size_and_digest(self):
        target = self.root / "source.tar.xz"
        target.write_bytes(b"changed")
        with patch.object(sources.subprocess, "run") as run:
            with self.assertRaisesRegex(ValueError, "existing source file differs"):
                sources.fetch("https://snapshot.debian.org/archive/fixture", target,
                              self.record(b"original"))
            run.assert_not_called()

    def test_matching_cached_file_is_reused_without_network(self):
        target = self.root / "source.tar.xz"
        target.write_bytes(b"original")
        with patch.object(sources.subprocess, "run") as run:
            sources.fetch("https://snapshot.debian.org/archive/fixture", target,
                          self.record(b"original"))
            run.assert_not_called()

    def test_redirect_allowance_does_not_allow_an_oversized_final_payload(self):
        target = self.root / "tiny.asc"
        def curl(arguments, **kwargs):
            # Permit a redirect body larger than the signed final file, then
            # require the exact final payload size independently of curl.
            self.assertEqual(arguments[arguments.index("--max-filesize") + 1], "1048576")
            Path(arguments[arguments.index("--output") + 1]).write_bytes(b"oversized final payload")
            return subprocess.CompletedProcess(arguments, 0)
        with patch.object(sources.subprocess, "run", side_effect=curl):
            with self.assertRaisesRegex(ValueError, "exceeded its bound"):
                sources.fetch("https://snapshot.debian.org/archive/tiny.asc", target,
                              self.record(b"tiny"))
        self.assertFalse(target.exists())
        self.assertFalse(target.with_name("tiny.asc.download").exists())

    def test_failed_signature_never_reads_sources_index(self):
        calls = []
        def fetch(url, destination, expected=None):
            calls.append(url)
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(b"not a signed release")
        failure = subprocess.CompletedProcess([], 1, "", "bad signature")
        with patch.object(sources, "fetch", side_effect=fetch), \
             patch.object(sources.subprocess, "run", return_value=failure):
            with self.assertRaisesRegex(ValueError, "signature"):
                sources.signed_index("https://snapshot.debian.org/archive/debian/date",
                                     "trixie", self.root, self.root / "keyring")
        self.assertEqual(len(calls), 1)

    def test_dsc_must_bind_exact_version_and_entire_source_file_set(self):
        directory = self.root / "pool/main/f/fixture"
        directory.mkdir(parents=True)
        expected = self.record(b"source")
        row = dict(package="fixture", version="1.0-1", directory="pool/main/f/fixture",
                   files={"fixture.dsc": self.record(b"irrelevant"),
                          "fixture.orig.tar.xz": expected})
        body = ("Source: fixture\nVersion: 1.0-1\nChecksums-Sha256:\n "
                + expected["sha256"] + " 6 fixture.orig.tar.xz\n")
        dsc = directory / "fixture.dsc"
        dsc.write_text(body)
        sources.validate_dsc(row, self.root)
        dsc.write_text(body.replace("1.0-1", "1.0-2"))
        with self.assertRaisesRegex(ValueError, "identity"):
            sources.validate_dsc(row, self.root)
        dsc.write_text(body.replace(" 6 ", " 7 "))
        with self.assertRaisesRegex(ValueError, "closure"):
            sources.validate_dsc(row, self.root)

    def test_exact_versions_and_complete_packages_survive_budget_deferral(self):
        manifest = self.root / "wanted.json"
        manifest.write_text(json.dumps(dict(source_packages=[
            dict(source_package="small", source_version="1.0"),
            dict(source_package="large", source_version="1.0"),
            dict(source_package="missing", source_version="1.0")])))
        rows = {}
        for name, size in (("small", 2), ("large", 20), ("missing", 1)):
            version = "2.0" if name == "missing" else "1.0"
            rows[name, version] = dict(package=name, version=version, suite="trixie",
                snapshot="https://snapshot.debian.org/archive/debian/date",
                directory="pool/main/" + name, files={name + ".dsc": dict(size=size, sha256="a" * 64)})
        args = SimpleNamespace(output=self.root / "out", manifest=manifest,
            keyring=self.root / "keyring", minimum_free_bytes=0, snapshot="20260919T000000Z",
            max_bytes=5, max_seconds=1, jobs=1, plan_only=True)
        with patch.object(sources, "signed_index", return_value=(rows, {})), \
             patch("sys.stdout", new_callable=io.StringIO):
            data = sources.prepare(args)
        by_name = {row["source_package"]: row for row in data["source_packages"]}
        self.assertEqual(by_name["missing"]["status"], "exact-version-not-in-verified-indices")
        self.assertEqual(by_name["large"]["status"], "budget-deferred")
        self.assertEqual(by_name["small"]["status"], "incomplete-fetch")
        self.assertEqual(data["planned_source_bytes"], 2)
        self.assertFalse(data["corresponding_source_delivery_complete"])
        self.assertTrue((args.output / "SOURCE_PREPARATION.json").is_file())


if __name__ == "__main__":
    unittest.main()
