from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from tools import runtime_release_gate as gate


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def requirement(version: str = "1", package_url: str = "file:///tmp/runtime.tar.zst",
                package_size: int = 1, package_sha256: str = "0" * 64) -> dict:
    return {
        "format_version": 1,
        "runtime_version": version,
        "package_url": package_url,
        "package_sha256": package_sha256,
        "package_size": package_size,
    }


def manifest(version: str, payloads: dict[str, bytes]) -> dict:
    result = {
        "format_version": 1,
        "runtime_version": version,
        "files": {
            "kernel": {
                "path": "kernel/Image",
                "size": len(payloads["kernel/Image"]),
                "sha256": digest(payloads["kernel/Image"]),
            },
            "initrd": {
                "path": "initrd/initramfs-limen",
                "size": len(payloads["initrd/initramfs-limen"]),
                "sha256": digest(payloads["initrd/initramfs-limen"]),
            },
            "guest_seed": {
                "path": "guest-seed/runtime-root.ext4.tar.zst",
                "size": len(payloads["guest-seed/runtime-root.ext4.tar.zst"]),
                "sha256": digest(payloads["guest-seed/runtime-root.ext4.tar.zst"]),
            },
        },
    }
    if gate.NOTICES_PATH in payloads:
        data = payloads[gate.NOTICES_PATH]
        result["files"]["notices"] = {"path": gate.NOTICES_PATH, "size": len(data), "sha256": digest(data)}
    return result


@unittest.skipUnless(shutil.which("zstd"), "zstd is required")
class GateFixture(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="limen-release-gate-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.payloads = {
            "kernel/Image": b"kernel\n",
            "initrd/initramfs-limen": b"initrd\n",
            "guest-seed/runtime-root.ext4.tar.zst": b"seed-archive\n",
        }

    def make_stage(self, version="1") -> Path:
        stage = self.root / ("stage-" + version)
        for name, data in self.payloads.items():
            path = stage / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        (stage / "manifest.json").write_text(
            json.dumps(manifest(version, self.payloads), indent=2, sort_keys=True) + "\n"
        )
        return stage

    def custom_package(self, members: list[tuple[str, bytes, str]]) -> Path:
        raw = self.root / f"custom-{len(list(self.root.glob('custom-*.tar')))}.tar"
        with tarfile.open(raw, "w", format=tarfile.USTAR_FORMAT) as archive:
            for name, data, kind in members:
                info = tarfile.TarInfo(name)
                info.mtime = 0
                if kind == "file":
                    info.size = len(data)
                    info.type = tarfile.REGTYPE
                    from io import BytesIO
                    archive.addfile(info, BytesIO(data))
                elif kind == "symlink":
                    info.type = tarfile.SYMTYPE
                    info.linkname = "target"
                    archive.addfile(info)
                else:
                    raise AssertionError(kind)
        output = raw.with_suffix(".tar.zst")
        subprocess.run(["zstd", "-q", "-T1", "-f", str(raw), "-o", str(output)],
                       check=True)
        return output

    def valid_members(self, version="1") -> list[tuple[str, bytes, str]]:
        m = manifest(version, self.payloads)
        return [("manifest.json", json.dumps(m, sort_keys=True).encode(), "file")] + [
            (name, data, "file") for name, data in self.payloads.items()
        ]


class VersionAndURLTests(unittest.TestCase):
    def test_version_accepts_release_generation(self):
        gate.validate_runtime_version("1.2_rc-3")

    def test_version_rejects_empty(self):
        with self.assertRaises(gate.GateError):
            gate.validate_runtime_version("")

    def test_version_rejects_dot(self):
        with self.assertRaises(gate.GateError):
            gate.validate_runtime_version("..")

    def test_version_rejects_slash(self):
        with self.assertRaises(gate.GateError):
            gate.validate_runtime_version("../1")

    def test_dev_file_url_is_allowed(self):
        gate.validate_runtime_url("file:///tmp/runtime.tar.zst", False)

    def test_release_file_url_is_rejected(self):
        with self.assertRaises(gate.GateError):
            gate.validate_runtime_url("file:///tmp/runtime.tar.zst", True)

    def test_release_http_url_is_rejected(self):
        with self.assertRaises(gate.GateError):
            gate.validate_runtime_url("http://example.invalid/runtime", True)

    def test_release_https_url_is_allowed(self):
        gate.validate_runtime_url("https://example.invalid/runtime", True)

    def test_release_credentials_are_rejected(self):
        with self.assertRaises(gate.GateError):
            gate.validate_runtime_url("https://user:pw@example.invalid/runtime", True)

    def test_release_fragment_is_rejected(self):
        with self.assertRaises(gate.GateError):
            gate.validate_runtime_url("https://example.invalid/runtime#x", True)

    def test_release_config_rejects_ad_hoc_identity(self):
        with self.assertRaises(gate.GateError):
            gate.validate_release_config(
                version="1", url="https://example.invalid/runtime",
                codesign_identity="-"
            )

    def test_release_config_rejects_test_support_root(self):
        with self.assertRaises(gate.GateError):
            gate.validate_release_config(
                version="1", url="https://example.invalid/runtime",
                codesign_identity="Developer ID Application: Example",
                test_application_support_root="/tmp/test"
            )

    def test_release_config_rejects_test_cache_root(self):
        with self.assertRaises(gate.GateError):
            gate.validate_release_config(
                version="1", url="https://example.invalid/runtime",
                codesign_identity="Developer ID Application: Example",
                test_cache_root="/tmp/cache"
            )

    def test_release_config_accepts_realistic_values(self):
        gate.validate_release_config(
            version="1", url="https://example.invalid/runtime",
            codesign_identity="Developer ID Application: Example"
        )


@unittest.skipUnless(shutil.which("zstd"), "zstd is required")
class PackageTests(GateFixture):
    def test_optional_notices_roundtrip_preserves_exact_bytes(self):
        data = b'{"schema_version":1,"original":"Y29weXJpZ2h0DQo="}\n'
        self.payloads[gate.NOTICES_PATH] = data
        output = self.root / "with-notices.tar.zst"
        result = gate.pack_stage(self.make_stage(), output)
        self.assertEqual(result["members"][gate.NOTICES_PATH], {"size": len(data), "sha256": digest(data)})
        restored = subprocess.check_output(["tar", "-xOf", str(output), gate.NOTICES_PATH])
        self.assertEqual(restored, data)

    def test_notice_member_requires_a_manifest_record(self):
        members = self.valid_members() + [(gate.NOTICES_PATH, b"{}", "file")]
        with self.assertRaisesRegex(gate.GateError, "match manifest"):
            gate.inspect_package(self.custom_package(members))

    def test_notice_manifest_record_requires_the_member(self):
        self.payloads[gate.NOTICES_PATH] = b"{}"
        members = self.valid_members()[:-1]
        with self.assertRaisesRegex(gate.GateError, "match manifest"):
            gate.inspect_package(self.custom_package(members))

    def test_notice_size_limit_applies_to_manifest_and_archive(self):
        self.payloads[gate.NOTICES_PATH] = b'{"large":"0123456789"}'
        stage = self.make_stage()
        package = self.custom_package(self.valid_members())
        with mock.patch.object(gate, "MAX_NOTICES_BYTES", 16):
            with self.assertRaises(gate.GateError):
                gate.validate_stage(stage)
            with self.assertRaises(gate.GateError):
                gate.inspect_package(package)

    def test_notice_hash_and_json_are_checked(self):
        self.payloads[gate.NOTICES_PATH] = b'{"valid":true}'
        stage = self.make_stage()
        (stage / gate.NOTICES_PATH).write_bytes(b'{"valid":null}')
        with self.assertRaises(gate.GateError):
            gate.validate_stage(stage)
        self.payloads[gate.NOTICES_PATH] = b'not json'
        with self.assertRaisesRegex(gate.GateError, "invalid runtime notices JSON"):
            gate.inspect_package(self.custom_package(self.valid_members()))

    def test_notice_duplicates_symlinks_and_traversal_are_rejected(self):
        self.payloads[gate.NOTICES_PATH] = b"{}"
        valid = self.valid_members()
        malformed = [
            valid + [(gate.NOTICES_PATH, b"{}", "file")],
            valid[:-1] + [(gate.NOTICES_PATH, b"", "symlink")],
            valid[:-1] + [("third-party/../notices.json", b"{}", "file")],
        ]
        for members in malformed:
            with self.subTest(member=members[-1][0]), self.assertRaises(gate.GateError):
                gate.inspect_package(self.custom_package(members))

    def test_notice_record_cannot_select_a_different_path(self):
        self.payloads[gate.NOTICES_PATH] = b"{}"
        record = manifest("1", self.payloads)
        record["files"]["notices"]["path"] = "third-party/another.json"
        with self.assertRaisesRegex(gate.GateError, "path mismatch"):
            gate._validate_manifest(record)

    def test_pack_and_inspect_valid_stage(self):
        output = self.root / "runtime.tar.zst"
        packed = gate.pack_stage(self.make_stage(), output)
        inspected = gate.inspect_package(output, version="1")
        self.assertEqual(packed["sha256"], inspected["sha256"])
        self.assertEqual(inspected["runtime_version"], "1")

    def test_pack_is_deterministic_for_unchanged_stage(self):
        stage = self.make_stage()
        first = self.root / "first.tar.zst"
        second = self.root / "second.tar.zst"
        gate.pack_stage(stage, first)
        time.sleep(0.01)
        gate.pack_stage(stage, second)
        self.assertEqual(first.read_bytes(), second.read_bytes())

    def test_pack_refuses_overwrite(self):
        stage = self.make_stage()
        output = self.root / "runtime.tar.zst"
        output.write_bytes(b"keep")
        with self.assertRaises(gate.GateError):
            gate.pack_stage(stage, output)
        self.assertEqual(output.read_bytes(), b"keep")

    def test_stage_rejects_extra_member(self):
        stage = self.make_stage()
        (stage / "extra").write_text("x")
        with self.assertRaises(gate.GateError):
            gate.validate_stage(stage)

    def test_stage_rejects_missing_member(self):
        stage = self.make_stage()
        (stage / "kernel/Image").unlink()
        with self.assertRaises(gate.GateError):
            gate.validate_stage(stage)

    def test_stage_rejects_symlink(self):
        stage = self.make_stage()
        target = stage / "kernel/Image"
        target.unlink()
        target.symlink_to("/tmp/nope")
        with self.assertRaises(gate.GateError):
            gate.validate_stage(stage)

    def test_stage_rejects_payload_hash_mismatch(self):
        stage = self.make_stage()
        (stage / "kernel/Image").write_bytes(b"changed")
        with self.assertRaises(gate.GateError):
            gate.validate_stage(stage)

    def test_package_rejects_missing_member(self):
        members = self.valid_members()[:-1]
        with self.assertRaises(gate.GateError):
            gate.inspect_package(self.custom_package(members), version="1")

    def test_package_rejects_unexpected_member(self):
        members = self.valid_members() + [("oops", b"x", "file")]
        with self.assertRaises(gate.GateError):
            gate.inspect_package(self.custom_package(members), version="1")

    def test_package_rejects_duplicate_member(self):
        members = self.valid_members() + [("kernel/Image", b"kernel\n", "file")]
        with self.assertRaises(gate.GateError):
            gate.inspect_package(self.custom_package(members), version="1")

    def test_package_rejects_non_regular_member(self):
        members = self.valid_members()
        members[1] = ("kernel/Image", b"", "symlink")
        with self.assertRaises(gate.GateError):
            gate.inspect_package(self.custom_package(members), version="1")

    def test_package_rejects_wrong_version(self):
        with self.assertRaises(gate.GateError):
            gate.inspect_package(self.custom_package(self.valid_members("2")), version="1")

    def test_package_rejects_bad_manifest_hash(self):
        members = self.valid_members()
        broken = json.loads(members[0][1])
        broken["files"]["kernel"]["sha256"] = "0" * 64
        members[0] = ("manifest.json", json.dumps(broken).encode(), "file")
        with self.assertRaises(gate.GateError):
            gate.inspect_package(self.custom_package(members), version="1")

    def test_package_rejects_bad_manifest_size(self):
        members = self.valid_members()
        broken = json.loads(members[0][1])
        broken["files"]["kernel"]["size"] += 1
        members[0] = ("manifest.json", json.dumps(broken).encode(), "file")
        with self.assertRaises(gate.GateError):
            gate.inspect_package(self.custom_package(members), version="1")

    def test_package_requirement_matches_exact_bytes(self):
        package = self.root / "runtime.tar.zst"
        gate.pack_stage(self.make_stage(), package)
        record = requirement(package_size=package.stat().st_size,
                             package_sha256=gate.sha256_file(package))
        record_path = self.root / "requirement.json"
        record_path.write_text(json.dumps(record))
        result = gate.inspect_package(package, version="1", requirement=record_path)
        self.assertEqual(result["requirement"]["package_sha256"], gate.sha256_file(package))

    def test_package_requirement_rejects_wrong_hash(self):
        package = self.root / "runtime.tar.zst"
        gate.pack_stage(self.make_stage(), package)
        record = requirement(package_size=package.stat().st_size, package_sha256="0" * 64)
        record_path = self.root / "requirement.json"
        record_path.write_text(json.dumps(record))
        with self.assertRaises(gate.GateError):
            gate.inspect_package(package, version="1", requirement=record_path)

    def test_package_requirement_rejects_wrong_size(self):
        package = self.root / "runtime.tar.zst"
        gate.pack_stage(self.make_stage(), package)
        record = requirement(package_size=package.stat().st_size + 1,
                             package_sha256=gate.sha256_file(package))
        record_path = self.root / "requirement.json"
        record_path.write_text(json.dumps(record))
        with self.assertRaises(gate.GateError):
            gate.inspect_package(package, version="1", requirement=record_path)


@unittest.skipUnless(shutil.which("zstd"), "zstd is required")
class SeedCacheTests(GateFixture):
    def make_seed_archive(self, seed: Path, data: bytes | None = None) -> Path:
        raw = self.root / "seed-cache.tar"
        payload = seed.read_bytes() if data is None else data
        from io import BytesIO
        with tarfile.open(raw, "w", format=tarfile.USTAR_FORMAT) as archive:
            info = tarfile.TarInfo(seed.name)
            info.size = len(payload)
            archive.addfile(info, BytesIO(payload))
        output = self.root / "seed-cache.tar.zst"
        subprocess.run(["zstd", "-q", "-T1", "-f", str(raw), "-o", str(output)], check=True)
        return output

    def test_matching_seed_archive_is_reused(self):
        seed = self.root / "runtime-root.ext4"
        seed.write_bytes(b"seed-data")
        archive = self.make_seed_archive(seed)
        self.assertTrue(gate.seed_cache_matches(seed, archive))

    def test_stale_newer_archive_is_rejected(self):
        seed = self.root / "runtime-root.ext4"
        seed.write_bytes(b"new-seed")
        archive = self.make_seed_archive(seed, b"old-seed")
        future = time.time() + 60
        os.utime(archive, (future, future))
        self.assertFalse(gate.seed_cache_matches(seed, archive))

    def test_archive_with_extra_member_is_rejected(self):
        seed = self.root / "runtime-root.ext4"
        seed.write_bytes(b"seed-data")
        raw = self.root / "two.tar"
        from io import BytesIO
        with tarfile.open(raw, "w") as archive:
            for name in (seed.name, "extra"):
                data = seed.read_bytes()
                info = tarfile.TarInfo(name)
                info.size = len(data)
                archive.addfile(info, BytesIO(data))
        output = self.root / "two.tar.zst"
        subprocess.run(["zstd", "-q", "-T1", "-f", str(raw), "-o", str(output)], check=True)
        self.assertFalse(gate.seed_cache_matches(seed, output))

    def test_missing_archive_is_not_a_match(self):
        seed = self.root / "runtime-root.ext4"
        seed.write_bytes(b"seed-data")
        self.assertFalse(gate.seed_cache_matches(seed, self.root / "missing.tar.zst"))

    def test_corrupt_archive_is_not_a_match(self):
        seed = self.root / "runtime-root.ext4"
        seed.write_bytes(b"seed-data")
        archive = self.root / "bad.tar.zst"
        archive.write_bytes(b"not-zstd")
        self.assertFalse(gate.seed_cache_matches(seed, archive))


class BundleTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="limen-bundle-gate-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.app = self.root / "Limen.app"
        resources = self.app / "Contents/Resources/config"
        resources.mkdir(parents=True)
        record = requirement()
        (resources / "runtime-requirement.json").write_text(json.dumps(record))
        macos = self.app / "Contents/MacOS"
        macos.mkdir(parents=True)
        self.write_macho(macos / "Limen", gate.ARM64_CPU_TYPE)

    def write_macho(self, path: Path, cpu: int):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(gate.MACHO64_LE + struct.pack("<I", cpu) + b"\0" * 24)
        path.chmod(0o755)

    def test_valid_host_only_bundle_passes(self):
        result = gate.inspect_bundle(self.app)
        self.assertIn("Contents/MacOS/Limen", result["mach_o_files"])

    def make_embedded_package(self):
        stage = self.root / 'stage'
        payloads = {name: b'test payload' for name in gate.PAYLOAD_MEMBERS}
        for name, data in payloads.items():
            path = stage / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        (stage / 'manifest.json').write_text(json.dumps(manifest('5', payloads)))
        package = self.app / 'Contents/Resources/runtime-package.tar.zst'
        gate.pack_stage(stage, package)
        record = requirement('5')
        record['package_size'] = package.stat().st_size
        record['package_sha256'] = gate.sha256_file(package)
        lock = self.app / 'Contents/Resources/config/runtime-requirement.json'
        lock.write_text(json.dumps(record))
        return lock, record

    @unittest.skipUnless(shutil.which('zstd'), 'zstd required')
    def test_exact_embedded_package_passes_with_matching_requirement(self):
        self.make_embedded_package()
        self.assertEqual(gate.inspect_bundle(self.app)['runtime_version'], '5')

    @unittest.skipUnless(shutil.which('zstd'), 'zstd required')
    def test_embedded_package_rejects_mismatched_hash(self):
        lock, record = self.make_embedded_package()
        record['package_sha256'] = '0' * 64
        lock.write_text(json.dumps(record))
        with self.assertRaisesRegex(gate.GateError, 'checksum mismatch'):
            gate.inspect_bundle(self.app)

    def test_bundle_rejects_ext4_payload(self):
        path = self.app / "Contents/Resources/runtime-root.ext4"
        path.write_bytes(b"x")
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)

    def test_bundle_rejects_tar_zst_payload(self):
        path = self.app / "Contents/Resources/runtime.tar.zst"
        path.write_bytes(b"x")
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)

    def test_bundle_rejects_kernel_image_payload(self):
        path = self.app / "Contents/Resources/Image"
        path.write_bytes(b"x")
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)

    def test_bundle_rejects_initrd_payload(self):
        path = self.app / "Contents/Resources/initramfs-limen"
        path.write_bytes(b"x")
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)

    def test_bundle_rejects_runtime_directory(self):
        path = self.app / "Contents/Resources/runtime/manifest.json"
        path.parent.mkdir(parents=True)
        path.write_text("{}")
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)

    def test_bundle_rejects_elf(self):
        path = self.app / "Contents/MacOS/guest"
        path.write_bytes(b"\x7fELF" + b"\0" * 20)
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)

    def test_bundle_rejects_x86_64_macho(self):
        self.write_macho(self.app / "Contents/MacOS/x86", 0x01000007)
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)

    def test_bundle_rejects_fat_macho(self):
        path = self.app / "Contents/MacOS/fat"
        path.write_bytes(b"\xca\xfe\xba\xbe" + b"\0" * 20)
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)

    def test_converter_filename_alone_is_not_an_exception(self):
        path = self.app / gate.msc_bundle.APP_LIBRARY
        path.parent.mkdir()
        path.write_bytes(b"\xca\xfe\xba\xbe" + b"\0" * 20)
        with self.assertRaisesRegex(gate.GateError, "Metal Shader Converter"):
            gate.inspect_bundle(self.app)

    def test_converter_record_without_library_fails(self):
        record = self.app / gate.msc_bundle.LAYOUTS["app"][2]
        record.write_text("{}")
        with self.assertRaisesRegex(gate.GateError, "Metal Shader Converter"):
            gate.inspect_bundle(self.app)

    def test_exception_applies_only_to_one_exact_app_path(self):
        path = self.app / gate.msc_bundle.APP_LIBRARY
        path.parent.mkdir()
        path.write_bytes(b"\xca\xfe\xba\xbe" + b"\0" * 20)
        verified = {"library": {"decision": "ADR 0012", "path": str(path)}}
        with mock.patch.object(gate.msc_bundle, "verify", return_value=verified):
            result = gate.inspect_bundle(self.app)
            self.assertEqual(result["architecture_exceptions"], [verified["library"]])
            (path.parent / "other.dylib").write_bytes(path.read_bytes())
            with self.assertRaisesRegex(gate.GateError, "not ARM64-only"):
                gate.inspect_bundle(self.app)

    def test_bundle_allows_internal_relative_symlink(self):
        frameworks = self.app / "Contents/Frameworks"
        frameworks.mkdir()
        (frameworks / "lib.real").write_bytes(b"data")
        (frameworks / "lib.link").symlink_to("lib.real")
        gate.inspect_bundle(self.app)

    def test_bundle_rejects_absolute_symlink(self):
        frameworks = self.app / "Contents/Frameworks"
        frameworks.mkdir()
        (frameworks / "escape").symlink_to("/tmp/escape")
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)

    def test_bundle_rejects_parent_escape_symlink(self):
        frameworks = self.app / "Contents/Frameworks"
        frameworks.mkdir()
        (frameworks / "escape").symlink_to("../../../outside")
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)

    def test_bundle_requires_runtime_requirement(self):
        (self.app / "Contents/Resources/config/runtime-requirement.json").unlink()
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)

    def test_bundle_requires_at_least_one_arm64_macho(self):
        (self.app / "Contents/MacOS/Limen").unlink()
        with self.assertRaises(gate.GateError):
            gate.inspect_bundle(self.app)


class StorageTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="limen-storage-gate-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def test_storage_counts_regular_file_bytes(self):
        (self.root / "a").write_bytes(b"1234")
        result = gate.storage_inventory([self.root])
        self.assertEqual(result["logical_size"], 4)
        self.assertEqual(result["files"], 1)

    def test_storage_deduplicates_hardlinks(self):
        first = self.root / "a"
        second = self.root / "b"
        first.write_bytes(b"1234")
        os.link(first, second)
        result = gate.storage_inventory([self.root])
        self.assertEqual(result["logical_size"], 4)
        self.assertEqual(result["files"], 1)

    def test_storage_does_not_follow_symlinks(self):
        outside = self.root.parent / (self.root.name + "-outside")
        outside.mkdir()
        self.addCleanup(lambda: shutil.rmtree(outside, ignore_errors=True))
        (outside / "large").write_bytes(b"x" * 100)
        (self.root / "link").symlink_to(outside, target_is_directory=True)
        result = gate.storage_inventory([self.root])
        self.assertEqual(result["logical_size"], 0)
        self.assertEqual(result["symlinks"], 1)

    def test_storage_missing_path_fails(self):
        with self.assertRaises(gate.GateError):
            gate.storage_inventory([self.root / "missing"])


if __name__ == "__main__":
    unittest.main()
