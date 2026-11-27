"""Exercise the builder's real archive block with a renamed developer seed."""
import os
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]


@unittest.skipUnless(shutil.which('zstd'), 'seed archives require zstd')
class RuntimeSeedArchiveTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.seed = self.root / 'runtime-dev.ext4'
        self.payload = b'developer seed bytes\0' * 100
        self.seed.write_bytes(self.payload)
        self.stage = self.root / 'stage'
        (self.stage / 'guest-seed').mkdir(parents=True)
        source = (ROOT / 'scripts/build-runtime-package').read_text()
        self.archive_block = source.split('seed_archive=', 1)[1].split(
            'python3 - "$stage"', 1)[0]
        self.archive_block = 'set -eu\nseed_archive=' + self.archive_block

    def package_seed(self):
        subprocess.run(
            ['sh', '-c', self.archive_block],
            env=dict(os.environ, seed=str(self.seed), stage=str(self.stage),
                     temporary=str(self.root), project_dir=str(ROOT)),
            check=True,
            capture_output=True,
        )
        return self.stage / 'guest-seed/runtime-root.ext4.tar.zst'

    def test_developer_seed_has_the_installer_member_name_and_same_bytes(self):
        archive = self.package_seed()
        members = subprocess.check_output(['tar', '-tf', str(archive)], text=True)
        self.assertEqual(members.splitlines(), ['runtime-root.ext4'])
        extracted = subprocess.check_output(
            ['tar', '-xOf', str(archive), 'runtime-root.ext4'])
        self.assertEqual(extracted, self.payload)
        self.assertEqual(self.seed.read_bytes(), self.payload)

    def test_canonical_seed_bytes_ignore_source_name_and_timestamp(self):
        import io
        import tarfile
        from tools.runtime_seed import pack
        first = self.root / "first.zst"
        second = self.root / "second.zst"
        pack(self.seed, first)
        renamed = self.root / "another-name.ext4"
        renamed.write_bytes(self.payload)
        os.utime(renamed, (123, 123))
        pack(renamed, second)
        self.assertEqual(first.read_bytes(), second.read_bytes())
        data = subprocess.check_output(["zstd", "-qdc", str(first)])
        with tarfile.open(fileobj=io.BytesIO(data)) as archive:
            self.assertEqual(archive.getmember("runtime-root.ext4").mode, 0o600)
        header = tarfile.TarInfo("runtime-root.ext4")
        header.size = 32 * 1024**3
        parsed = tarfile.TarInfo.frombuf(header.tobuf(tarfile.GNU_FORMAT), "utf-8", "strict")
        self.assertEqual(parsed.size, header.size)

    def test_seed_cache_requires_current_compression_policy_and_exact_archive(self):
        from tools.runtime_seed import cache_matches, pack
        archive = self.root / "cached.tar.zst"
        self.assertFalse(cache_matches(archive))
        receipt = archive.with_name(archive.name + ".compression.json")
        pack(self.seed, archive, receipt)
        self.assertTrue(cache_matches(archive))
        record = json.loads(receipt.read_text())
        receipt.write_text(json.dumps({**record, "encoder_version": "1.5.5"}))
        self.assertFalse(cache_matches(archive))
        receipt.write_text(json.dumps(record))
        data = archive.read_bytes()
        archive.write_bytes(bytes([data[0] ^ 1]) + data[1:])
        self.assertFalse(cache_matches(archive))
        archive.write_bytes(data)
        receipt.write_text('{"policy":"old-level-3"}')
        self.assertFalse(cache_matches(archive))

    def test_optional_symbols_keep_bytes_with_neutral_archive_ownership(self):
        import io
        import tarfile
        from tools.runtime_seed import pack_symbols
        tree = self.root / "symbols"
        tree.mkdir()
        (tree / "index.json").write_bytes(b'{"fixture":true}\n')
        (tree / "file.debug").write_bytes(self.payload)
        output = self.root / "symbols.tar.zst"
        pack_symbols(tree, output)
        data = subprocess.check_output(["zstd", "-qdc", str(output)])
        with tarfile.open(fileobj=io.BytesIO(data)) as archive:
            for member in archive:
                self.assertEqual((member.uid, member.gid, member.uname, member.gname, member.mtime),
                                 (0, 0, "", "", 0))
                self.assertEqual(archive.extractfile(member).read(), (tree / member.name).read_bytes())


    def test_builder_manifest_binds_lossless_kernel_notices(self):
        import base64
        import io
        import json
        import sys
        import tarfile
        from types import SimpleNamespace
        from tools import third_party_notices as notices, runtime_release_gate as gate

        self.package_seed()
        for relative, data in (("kernel/Image", b"fixture kernel"), ("initrd/initramfs-limen", b"fixture initrd")):
            path = self.stage / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        build = self.root / "kernel-build"
        build.mkdir()
        (build / "config").write_text("fixture config\n")
        (build / "build-input.sha256").write_text("fixture build record\n")
        archive = self.root / "linux-0.1.tar.gz"
        original = b"Original licence\r\n\xff bytes\n"
        with tarfile.open(archive, "w:gz") as output:
            entry = tarfile.TarInfo("linux-0.1/COPYING")
            entry.size = len(original)
            output.addfile(entry, io.BytesIO(original))
        collection = self.root / "kernel-notices"
        collector = notices.Collector(ROOT, collection, {"components": {}})
        notices.kernel(collector, SimpleNamespace(
            build=build, image=self.stage / "kernel/Image", config=build / "config", source_archive=archive))
        collector.finish("kernel")
        graphics = self.root / "graphics.json"
        graphics.write_text("{}")
        script = (ROOT / "scripts/build-runtime-package").read_text()
        block = script.split('python3 - "$stage"', 1)[1].split("<<'PY'\n", 1)[1].split("\nPY\n", 1)[0]
        subprocess.run([sys.executable, "-B", "-c", block, str(self.stage), "notices-fixture",
                        str(graphics), str(ROOT), str(collection), "alpine-fixture/initramfs-limen"],
                       check=True, capture_output=True)
        package = self.root / "with-notices.tar.zst"
        result = gate.pack_stage(self.stage, package)
        self.assertEqual(set(result["members"]), set(gate.EXPECTED_MEMBERS) | {gate.NOTICES_PATH})
        payload = json.loads(subprocess.check_output(["tar", "-xOf", str(package), gate.NOTICES_PATH]))
        embedded = payload["kernel"]["original_files"]["texts/linux/source-archive/linux-0.1/COPYING"]
        self.assertEqual(base64.b64decode(embedded["data"]), original)
        manifest = json.loads((self.stage / "manifest.json").read_text())
        kernel = payload["kernel"]["inventory"]["components"][0]
        self.assertIn(manifest["files"]["kernel"], kernel["artifacts"])
        self.assertFalse(payload["notices_complete"])
        self.assertFalse(payload["initrd"]["notices_complete"])
        initrd_collection = self.root / "initrd-notices"
        initrd_collector = notices.Collector(ROOT, initrd_collection, {"components": {}})
        initrd_text = b"Exact Alpine notice\r\n\xff\n"
        initrd_notice = initrd_collector.add_text("fixture", "COPYING", initrd_text)
        initrd_collector.gap("fixture", "source_review", "pending source review")
        inventory = initrd_collector.finish("alpine-initrd")
        inventory["artifacts"] = [manifest["files"]["initrd"]]
        (initrd_collection / "inventory.json").write_text(json.dumps(inventory))
        subprocess.run([sys.executable, "-B", "-c", block, str(self.stage), "notices-fixture",
                        str(graphics), str(ROOT), str(collection), "alpine-fixture/initramfs-limen",
                        str(initrd_collection)], check=True, capture_output=True)
        package = self.root / "with-alpine-notices.tar.zst"
        gate.pack_stage(self.stage, package)
        payload = json.loads(subprocess.check_output(["tar", "-xOf", str(package), gate.NOTICES_PATH]))
        self.assertEqual(base64.b64decode(payload["initrd"]["original_files"][initrd_notice]["data"]), initrd_text)
        self.assertIn("source_review", {item["kind"] for item in payload["gaps"]})
        self.assertFalse(payload["corresponding_source_delivery_complete"])

    def test_a_noncanonical_seed_cache_is_not_reused(self):
        self.seed.with_suffix('.ext4.tar.zst').write_bytes(b'old noncanonical archive')
        archive = self.package_seed()
        extracted = subprocess.check_output(
            ['tar', '-xOf', str(archive), 'runtime-root.ext4'])
        self.assertEqual(extracted, self.payload)
