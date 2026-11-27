"""Offline Alpine initrd inventory fixtures; never execute guest programs."""
from collections import defaultdict
import gzip
import hashlib
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from tools import alpine_initrd_notices as alpine
from tools import third_party_notices as notices

ROOT = Path(__file__).resolve().parents[2]
RESULTS = ROOT / "build/results/prerelease-notices-20261023/tests"


def cpio(entries):
    result = bytearray()
    for index, (name, data, mode) in enumerate([*entries, ("TRAILER!!!", b"", 0)]):
        encoded = name.encode() + b"\0"
        fields = [index, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(encoded), 0]
        result.extend(b"070701" + b"".join(f"{field:08x}".encode() for field in fields))
        result.extend(encoded)
        result.extend(b"\0" * (-len(result) % 4))
        result.extend(data)
        result.extend(b"\0" * (-len(result) % 4))
    return bytes(result)


class AlpineNoticeTests(unittest.TestCase):
    def setUp(self):
        RESULTS.mkdir(parents=True, exist_ok=True)
        temporary = tempfile.TemporaryDirectory(dir=RESULTS)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def initrd(self, entries):
        path = self.root / "initrd.gz"
        path.write_bytes(gzip.compress(cpio(entries)))
        return path

    def test_cpio_preserves_bytes_without_extracting_guest_symlinks(self):
        image = self.initrd([("./usr/bin/busybox", b"ELF\0\xff", 0o100755),
                             ("./bin", b"/usr/bin", 0o120777)])
        rows = alpine.read_newc(image)
        self.assertEqual(rows["usr/bin/busybox"]["data"], b"ELF\0\xff")
        self.assertEqual(rows["bin"]["data"], b"/usr/bin")
        self.assertFalse((self.root / "usr").exists())

    def test_cpio_rejects_traversal_duplicate_and_truncation(self):
        for entries in ([("../escape", b"x", 0o100644)],
                        [("/absolute", b"x", 0o100644)],
                        [("name", b"x", 0o100644), ("./name", b"y", 0o100644)]):
            with self.subTest(entries=entries), self.assertRaises(ValueError):
                alpine.read_newc(self.initrd(entries))
        image = self.initrd([("name", b"content", 0o100644)])
        raw = gzip.decompress(image.read_bytes())
        image.write_bytes(gzip.compress(raw[:120]))
        with self.assertRaises(ValueError):
            alpine.read_newc(image)

    def test_cpio_rejects_second_archive_and_decompression_limit(self):
        image = self.initrd([("name", b"x", 0o100644)])
        image.write_bytes(gzip.compress(gzip.decompress(image.read_bytes()) + cpio([])))
        with self.assertRaisesRegex(ValueError, "additional"):
            alpine.read_newc(image)
        image = self.initrd([("name", b"x", 0o100644)])
        with patch.object(alpine, "MAX_CPIO_BYTES", 10):
            with self.assertRaisesRegex(ValueError, "size limit"):
                alpine.read_newc(image)

    def test_apk_identity_requires_actual_matching_bytes(self):
        apk = self.root / "fixture.apk"
        data = b"guest executable\0"
        metadata = b"pkgname = fixture\npkgver = 1.2-r0\norigin = fixture\ncommit = " + b"a" * 40 + b"\n"
        with tarfile.open(apk, "w:gz") as archive:
            for name, body in ((".PKGINFO", metadata), ("bin/fixture", data),
                               (".post-install", b"exit 99\n")):
                member = tarfile.TarInfo(name)
                member.size = len(body)
                archive.addfile(member, io.BytesIO(body))
        wanted = defaultdict(list)
        wanted[hashlib.sha256(data).hexdigest()].append(("usr/bin/fixture", data))
        row = alpine.apk_matches(apk, wanted)
        self.assertEqual(row["matches"][0]["apk_member"], "bin/fixture")
        self.assertEqual(row["metadata"], metadata)
        self.assertIsNone(alpine.apk_matches(apk, {}))
        wanted[hashlib.sha256(data).hexdigest()] = [("usr/bin/fixture", b"changed")]
        self.assertIsNone(alpine.apk_matches(apk, wanted))

    def test_source_recipe_must_match_pinned_git_blob(self):
        directory = self.root / "source"
        directory.mkdir()
        original = b'pkgver=1.2\nlicense="MIT"\n'
        (directory / "APKBUILD").write_bytes(original)
        blob = hashlib.sha1(b"blob " + str(len(original)).encode() + b"\0" + original).hexdigest()
        commit = "a" * 40
        listing = self.root / "listing.json"
        listing.write_text(json.dumps([dict(name="APKBUILD", type="file", sha=blob,
            download_url=f"https://raw.githubusercontent.com/alpinelinux/aports/{commit}/main/fixture/APKBUILD")]))
        source = dict(aports_commit=commit, aports_listing=str(listing),
                      aports_directory=str(directory), source_archives=[])
        (directory / "APKBUILD").write_bytes(b"changed")
        collector = notices.Collector(self.root, self.root / "output", {"components": {}})
        with self.assertRaisesRegex(ValueError, "Git blob"):
            alpine.collect_source(collector, "fixture", commit, source)

    def source_fixture(self):
        directory = self.root / "source"
        directory.mkdir()
        original = b'license="GPL-2.0-only"\n'
        (directory / "APKBUILD").write_bytes(original)
        commit = "a" * 40
        blob = hashlib.sha1(b"blob " + str(len(original)).encode() + b"\0" + original).hexdigest()
        listing = self.root / "listing.json"
        listing.write_text(json.dumps([dict(name="APKBUILD", type="file", sha=blob,
            download_url=f"https://raw.githubusercontent.com/alpinelinux/aports/{commit}/main/fixture/APKBUILD")]))
        text = self.root / "licence.txt"
        text.write_bytes(b"Original licence bytes\n")
        source = dict(aports_commit=commit, aports_listing=str(listing),
            aports_directory=str(directory), source_archives=[], notice_review_required=True,
            supplemental_notices=[dict(license="GPL-2.0-only", path=str(text),
                sha256=hashlib.sha256(text.read_bytes()).hexdigest(),
                url="https://www.gnu.org/licenses/old-licenses/gpl-2.0.txt",
                checked_at="2026-10-23", scope="The selected fixture executable")])
        return source, commit, text

    def test_supplement_preserves_original_bytes_and_requires_scope_review(self):
        source, commit, original = self.source_fixture()
        collector = notices.Collector(self.root, self.root / "output", {"components": {}})
        paths = alpine.collect_source(collector, "fixture", commit, source)
        self.assertEqual((collector.output / paths[0]).read_bytes(), original.read_bytes())
        self.assertEqual(collector.gaps[0]["kind"], "inline_notice_applicability_review")
        source["notice_review"] = dict(checked_at="2026-10-23", scope="Selected member",
                                     sources=["https://example.test/pinned-source"])
        second = notices.Collector(self.root, self.root / "reviewed", {"components": {}})
        alpine.collect_source(second, "fixture", commit, source)
        self.assertEqual(second.gaps, [])

    def test_supplement_rejects_changed_original_text(self):
        source, commit, original = self.source_fixture()
        original.write_bytes(b"replacement text")
        collector = notices.Collector(self.root, self.root / "output", {"components": {}})
        with self.assertRaisesRegex(ValueError, "recorded original bytes"):
            alpine.collect_source(collector, "fixture", commit, source)
