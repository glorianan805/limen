"""Release staging reconstructs the exact package and refuses unsafe metadata."""
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import sys
import textwrap
import unittest

from tools import runtime_requirement as rr
from tools.runtime_release_gate import GateError
from tools.stage_github_runtime import preflight_release_inputs, read_source_review, stage

ROOT = Path(__file__).resolve().parents[2]
RESULTS = ROOT / "build/results/prerelease-notices-20261023/staging-tests"


@unittest.skipUnless(shutil.which("zstd"), "zstd is required for runtime packages")
class GitHubRuntimeTests(unittest.TestCase):
    def setUp(self):
        RESULTS.mkdir(parents=True, exist_ok=True)
        temporary = tempfile.TemporaryDirectory(dir=RESULTS)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def package(self, *, omit=None, corrupt=None, manifest_only=False):
        payloads = {
            "kernel/Image": b"kernel\n",
            "initrd/initramfs-limen": b"initrd\n",
            "guest-seed/runtime-root.ext4.tar.zst": b"seed-archive\n",
        }
        keys = ("kernel", "initrd", "guest_seed")
        manifest = dict(format_version=1, runtime_version="5", files={
            key: dict(path=name, size=len(data), sha256=hashlib.sha256(data).hexdigest())
            for key, (name, data) in zip(keys, payloads.items())
        })
        raw = self.root / "runtime.tar"
        with tarfile.open(raw, "w") as archive:
            members = {"manifest.json": json.dumps(manifest).encode()}
            if not manifest_only:
                members.update(payloads)
            for name, data in members.items():
                if name == omit:
                    continue
                if name == corrupt:
                    data = b"X" + data[1:]  # Same length; the manifest digest must reject it.
                info = tarfile.TarInfo(name)
                info.size = len(data)
                archive.addfile(info, io.BytesIO(data))
        package = raw.with_suffix(".tar.zst")
        subprocess.run(["zstd", "-q", "-T1", str(raw), "-o", str(package)], check=True)
        return package

    def test_parts_reconstruct_package_and_pin_hashes(self):
        package = self.package()
        output = self.root / "assets"
        record = stage(package, output, "example/limen", "runtime-5-test", "5", part_size=128)
        self.assertEqual(rr.from_record(output / "runtime-requirement.json", "5", True), record)
        self.assertEqual(b"".join((output / part["url"].split("/")[-1]).read_bytes()
                                 for part in record["package_parts"]), package.read_bytes())
        self.assertGreater(len(record["package_parts"]), 1)
        self.assertTrue(all(p["size"] <= 128 for p in record["package_parts"]))
        with self.assertRaises(ValueError):
            stage(package, output, "example/limen", "runtime-5-test", "5")
        record["package_parts"][0]["size"] += 1
        with self.assertRaisesRegex(ValueError, "do not match"):
            rr.validate_record(record, "5", True)

    def test_https_mirror_keeps_the_same_verified_bytes(self):
        package = self.package()
        record = stage(package, self.root / "mirror", "example/limen", "runtime-5", "5",
                       asset_base_url="https://cdn.example.org/immutable/runtime-5/")
        self.assertTrue(record["package_parts"][0]["url"].startswith("https://cdn.example.org/immutable/runtime-5/"))
        self.assertEqual(record["package_sha256"], hashlib.sha256(package.read_bytes()).hexdigest())
        for url in ("http://cdn.example.org/", "https://user:password@cdn.example.org/", "https://cdn.example.org/?x=1"):
            with self.assertRaises(ValueError):
                stage(package, self.root / "bad-mirror", "example/limen", "runtime-5", "5", asset_base_url=url)

    def test_delta_is_canonically_checked_and_uses_a_public_asset_identity(self):
        from tools.tests.runtime_delta_fixture import fixture
        fixture(self.root, bulk=True)
        record = stage(self.root / "new.tar.zst", self.root / "delta-assets", "example/limen", "runtime-5", "5",
                       delta=self.root / "delta.tar.zst", delta_base=self.root / "old.tar.zst")
        identity = record["package_delta"]
        self.assertTrue(identity["url"].startswith("https://github.com/example/limen/releases/download/runtime-5/"))
        asset = self.root / "delta-assets" / identity["url"].rsplit("/", 1)[1]
        self.assertEqual(hashlib.sha256(asset.read_bytes()).hexdigest(), identity["sha256"])
        self.assertLess(identity["size"], record["package_size"])
        split = stage(self.root / "new.tar.zst", self.root / "delta-split", "example/limen", "runtime-5", "5",
                      delta=self.root / "delta.tar.zst", delta_base=self.root / "old.tar.zst", part_size=16 * 1024)
        parts = split["package_delta"]["parts"]
        rebuilt = b"".join((self.root / "delta-split" / p["url"].rsplit("/", 1)[1]).read_bytes() for p in parts)
        self.assertEqual(rebuilt, (self.root / "delta.tar.zst").read_bytes())
        from tools.github_release import verify_delta_assets
        from unittest.mock import patch
        with patch.dict(os.environ, LIMEN_RUNTIME_DELTA_BASE_PACKAGE=str(self.root / "old.tar.zst")):
            self.assertEqual(verify_delta_assets(self.root / "delta-split", split["package_delta"], self.root / "new.tar.zst"),
                             {p["url"].rsplit("/", 1)[1] for p in parts})
            first = self.root / "delta-split" / parts[0]["url"].rsplit("/", 1)[1]
            first.write_bytes(b"corrupt")
            with self.assertRaisesRegex(ValueError, "part identity"):
                verify_delta_assets(self.root / "delta-split", split["package_delta"], self.root / "new.tar.zst")
        with self.assertRaisesRegex(ValueError, "previous package"):
            stage(self.root / "new.tar.zst", self.root / "no-base", "example/limen", "runtime-5", "5",
                  delta=self.root / "delta.tar.zst")

    def test_manifest_only_archive_is_rejected_before_assets_exist(self):
        package = self.package(manifest_only=True)
        output = self.root / "assets"
        with self.assertRaisesRegex(GateError, "missing runtime package members"):
            stage(package, output, "example/limen", "runtime-test", "5")
        self.assertFalse(output.exists())

    def test_missing_payload_is_rejected_before_assets_exist(self):
        package = self.package(omit="guest-seed/runtime-root.ext4.tar.zst")
        output = self.root / "assets"
        with self.assertRaisesRegex(GateError, "missing runtime package members"):
            stage(package, output, "example/limen", "runtime-test", "5")
        self.assertFalse(output.exists())

    def test_corrupt_payload_is_rejected_before_assets_exist(self):
        package = self.package(corrupt="kernel/Image")
        output = self.root / "assets"
        with self.assertRaisesRegex(GateError, "SHA-256 does not match"):
            stage(package, output, "example/limen", "runtime-test", "5")
        self.assertFalse(output.exists())

    def test_rejects_missing_repository_and_oversize_parts_before_writing(self):
        for repository, size in [('owner', 1024), ('owner/name', 2 * 1024**3)]:
            with self.assertRaises(ValueError):
                stage(Path('/missing'), Path('/missing-output'), repository, 'runtime-test', '5', part_size=size)

    def source_review(self):
        path = self.root / "prepared-review.json"
        path.write_text(json.dumps({
            "schema_version": 1, "corresponding_source_delivery_complete": False,
            "components": [{"id": "wine", "revision": "dc26e618",
                            "preparation": "partial"}],
            "ledgers": [{"name": "SOURCE_PREPARATION.json", "size": 42,
                         "sha256": "a" * 64}],
        }))
        return path

    def test_source_receipt_binds_package_without_claiming_delivery(self):
        package = self.package()
        prepared = self.source_review()
        output = self.root / "assets"
        record = stage(package, output, "example/limen", "runtime-test", "5",
                       source_review=prepared)
        receipt = json.loads((output / "source-review.json").read_text())
        self.assertEqual(receipt["package"], {
            "size": record["package_size"], "sha256": record["package_sha256"]})
        self.assertEqual(receipt["package_members"]["kernel/Image"]["sha256"],
                         hashlib.sha256(b"kernel\n").hexdigest())
        self.assertEqual(receipt["preparation"]["input"]["sha256"],
                         hashlib.sha256(prepared.read_bytes()).hexdigest())
        self.assertFalse(receipt["source_binary_correspondence_verified"])
        self.assertFalse(receipt["corresponding_source_delivery_complete"])
        self.assertFalse(receipt["source_archives_included"])
        self.assertNotIn(str(self.root), (output / "source-review.json").read_text())
        self.assertEqual({p.name for p in output.iterdir()},
                         {"runtime-requirement.json", "source-review.json",
                          *(p["url"].rsplit("/", 1)[1] for p in record["package_parts"])})

    def test_missing_source_input_is_visible_in_receipt(self):
        package = self.package()
        output = self.root / "assets"
        stage(package, output, "example/limen", "runtime-test", "5")
        receipt = json.loads((output / "source-review.json").read_text())
        self.assertEqual(receipt["review_state"], "prepared-input-not-provided")
        self.assertIsNone(receipt["preparation"])
        self.assertFalse(receipt["corresponding_source_delivery_complete"])

    def test_source_review_rejects_completion_claim_and_paths_before_staging(self):
        prepared = self.source_review()
        original = json.loads(prepared.read_text())
        for field, value in (
            ("corresponding_source_delivery_complete", True),
            ("private_path", "/private/not-for-publication"),
            ("ledgers", [{"name": "../private", "size": 1, "sha256": "a" * 64}]),
        ):
            prepared.write_text(json.dumps(dict(original, **{field: value})))
            with self.assertRaises(ValueError):
                stage(Path("/package-not-needed"), self.root / "assets",
                      "example/limen", "runtime-test", "5", source_review=prepared)
            self.assertFalse((self.root / "assets").exists())

    def test_prepared_initrd_is_required_before_build(self):
        for path in ("", "relative", str(self.root / "missing")):
            with self.assertRaisesRegex(ValueError, "LIMEN_INITRD_NOTICES"):
                preflight_release_inputs(path)
        root = self.root / "initrd-notices"
        root.mkdir()
        inventory = {"schema_version": 1, "kind": "alpine-initrd",
                     "notices_complete": False, "gaps": ["historical-module-inputs"],
                     "artifacts": [{"path": "initrd/initramfs-limen", "size": 12,
                                    "sha256": "b" * 64}]}
        path = root / "inventory.json"
        path.write_text(json.dumps(inventory))
        preflight_release_inputs(str(root), str(self.source_review()))
        inventory["kind"] = "guest"
        path.write_text(json.dumps(inventory))
        with self.assertRaisesRegex(ValueError, "Alpine initrd"):
            preflight_release_inputs(str(root))

    def test_workflow_uses_prepared_input_check_before_costly_build(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        self.assertIn("python3 tools/github_release.py plan", workflow)
        self.assertIn("needs: plan", workflow)
        # Exercise the preflight independently; never launch a build or gh.
        with self.assertRaisesRegex(ValueError, "LIMEN_INITRD_NOTICES"):
            preflight_release_inputs("")

    def test_review_json_rejects_duplicates_symlinks_and_oversize(self):
        path = self.source_review()
        duplicate = path.read_text().replace('"schema_version": 1',
                                            '"schema_version": 1, "schema_version": 1')
        path.write_text(duplicate)
        with self.assertRaisesRegex(ValueError, "duplicate review JSON"):
            read_source_review(path)
        target = self.root / "symlink.json"
        target.symlink_to(path)
        with self.assertRaisesRegex(ValueError, "linked"):
            read_source_review(target)
        with path.open("wb") as stream:
            stream.truncate(4 * 1024**2 + 1)
        with self.assertRaisesRegex(ValueError, "oversized"):
            read_source_review(path)


if __name__ == '__main__':
    unittest.main()
