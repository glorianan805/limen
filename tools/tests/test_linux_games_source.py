"""The source release omits a credential core without altering program source."""
import hashlib
import io
from pathlib import Path
import tarfile
import tempfile
import unittest

from linux_games_source import GCC_ARCHIVE, GCC_DSC, GCC_INNER, OMITTED_CORE, repack_gcc_source, verify_dsc


class CorrespondingSourceTests(unittest.TestCase):
    def test_repacked_source_keeps_code_and_has_valid_unsigned_dsc(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            inner = io.BytesIO()
            code = b'int gcc_runtime_fixture(void) { return 1; }\n'
            with tarfile.open(fileobj=inner, mode='w:xz') as archive:
                for name, data in [('gcc-14.2.0/libgcc/fixture.c', code),
                                   (OMITTED_CORE, b'unrelated binary core fixture')]:
                    info = tarfile.TarInfo(name)
                    info.size = len(data)
                    archive.addfile(info, io.BytesIO(data))
            with tarfile.open(root / GCC_ARCHIVE, 'w:gz') as archive:
                info = tarfile.TarInfo(GCC_INNER)
                info.size = len(inner.getvalue())
                archive.addfile(info, io.BytesIO(inner.getvalue()))
            changes = root / 'gcc-14_14.2.0-19.debian.tar.xz'
            changes.write_bytes(b'unchanged Debian source changes')
            text = '-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA512\n\nFormat: 3.0 (quilt)\n'
            for title, algorithm in [('Files', 'md5'), ('Checksums-Sha1', 'sha1'), ('Checksums-Sha256', 'sha256')]:
                text += title + ':\n'
                for path in (root / GCC_ARCHIVE, changes):
                    data = path.read_bytes()
                    text += f' {hashlib.new(algorithm, data).hexdigest()} {len(data)} {path.name}\n'
            text += '\n-----BEGIN PGP SIGNATURE-----\nfixture signature\n'
            (root / GCC_DSC).write_text(text)
            record = repack_gcc_source(root)
            verify_dsc(root / GCC_DSC)
            self.assertFalse(record['published_dsc_signed'])
            self.assertNotEqual(record['original_archive_sha256'], record['published_archive_sha256'])
            self.assertEqual((root / 'original-records' / GCC_DSC).read_text(), text)
            self.assertNotIn('PGP', (root / GCC_DSC).read_text())
            self.assertEqual(changes.read_bytes(), b'unchanged Debian source changes')
            with tarfile.open(root / GCC_ARCHIVE) as outer:
                with tarfile.open(fileobj=outer.extractfile(GCC_INNER), mode='r:xz') as archive:
                    self.assertNotIn(OMITTED_CORE, archive.getnames())
                    self.assertEqual(archive.extractfile('gcc-14.2.0/libgcc/fixture.c').read(), code)


if __name__ == '__main__':
    unittest.main()
