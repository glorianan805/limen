"""The sealed runtime image must carry container owners and setid bits.

`mke2fs -d` copies a macOS staging tree's metadata, and unprivileged `tar -xf`
cannot keep UID 0, a non-login GID or any setuid/setgid bit, so the builder
writes the archives' intended metadata back with
`tools/ext4_image_metadata.py`. This reproduces that loss on a small
filesystem and checks the repair, including the file-type bits that
`set_inode_field mode` would otherwise clear.
"""
import io
import json
import re
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
TOOL = ROOT / 'tools/ext4_image_metadata.py'
E2FS = Path('/opt/homebrew/opt/e2fsprogs/sbin')
PAYLOAD = b'#!/bin/true\n' + b'x' * 64


class TrimMetadataTests(unittest.TestCase):
    def test_only_recorded_absent_paths_are_excluded_and_restored_headers_keep_owners(self):
        from tools.ext4_image_metadata import load
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            stage = root / 'stage'
            stage.mkdir()
            metadata = root / 'metadata.tsv'
            metadata.write_text('/usr/include/header.h\t0\t0\t33188\n'
                                '/usr/bin/unexplained\t0\t0\t33261\n')
            index = root / 'trim.json'
            index.write_text(json.dumps({'removed': [{'path': 'usr/include', 'bytes': 1}]}))
            excluded = []
            self.assertEqual(set(load([metadata], [], index, stage, excluded)), {'/usr/bin/unexplained'})
            self.assertEqual(excluded, ['/usr/include/header.h'])
            (stage / 'usr/include').mkdir(parents=True)
            (stage / 'usr/include/header.h').touch()
            self.assertEqual(len(load([metadata], [], index, stage)), 2)
            index.write_text(json.dumps({'removed': [{'path': '../outside', 'bytes': 1}]}))
            with self.assertRaises(ValueError):
                load([metadata], [], index, stage)

# path, mode, uid, gid, tar type, link target
ENTRIES = [
    ('usr/bin/', 0o755, 0, 0, tarfile.DIRTYPE, ''),
    ('etc/', 0o755, 0, 0, tarfile.DIRTYPE, ''),
    ('usr/bin/su', 0o4755, 0, 0, tarfile.REGTYPE, ''),
    ('usr/bin/wall', 0o2755, 0, 5, tarfile.REGTYPE, ''),
    ('usr/bin/plain', 0o755, 0, 0, tarfile.REGTYPE, ''),
    ('usr/bin/owned', 0o640, 104, 110, tarfile.REGTYPE, ''),
    ('etc/shadow', 0o640, 0, 42, tarfile.REGTYPE, ''),
    ('usr/bin/sulink', 0o777, 0, 0, tarfile.SYMTYPE, 'su'),
    ('usr/bin/suhard', 0o4755, 0, 0, tarfile.LNKTYPE, 'usr/bin/su'),
]


def write_archive(path):
    with tarfile.open(path, 'w') as archive:
        for name, mode, uid, gid, kind, link in ENTRIES:
            info = tarfile.TarInfo(name)
            info.mode, info.uid, info.gid, info.type, info.linkname = mode, uid, gid, kind, link
            info.uname = info.gname = ''
            info.size = len(PAYLOAD) if kind == tarfile.REGTYPE else 0
            archive.addfile(info, io.BytesIO(PAYLOAD) if kind == tarfile.REGTYPE else None)


def tool(*arguments):
    return subprocess.run(['python3', '-I', str(TOOL), *[str(value) for value in arguments]],
                          capture_output=True, text=True)


def debugfs(image, command):
    return subprocess.run([str(E2FS / 'debugfs'), '-R', command, str(image)],
                          capture_output=True, text=True).stdout


def stat_fields(image, path):
    """(type, permission bits, uid, gid): debugfs prints i_mode & 07777."""
    text = debugfs(image, f'stat {path}')
    mode = int(re.search(r'Mode:\s+0?(\d+)', text).group(1), 8)
    kind = re.search(r'Type:\s+(\w+)', text).group(1)
    owner = re.search(r'User:\s+(\d+)\s+Group:\s+(\d+)', text)
    return kind, mode, int(owner.group(1)), int(owner.group(2))


@unittest.skipUnless((E2FS / 'mke2fs').is_file(), 'Homebrew e2fsprogs is required')
class SealedImageMetadata(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.directory = Path(tempfile.mkdtemp(prefix='limen-ext4-metadata.'))
        cls.archive = cls.directory / 'layer.tar'
        cls.metadata = cls.directory / 'layer.tsv'
        write_archive(cls.archive)
        stage = cls.directory / 'stage'
        stage.mkdir()
        subprocess.run(['tar', '-xf', str(cls.archive), '-C', str(stage)], check=True)
        # A file the Mac side installs, which appears in no archive.
        (stage / 'opt/limen').mkdir(parents=True)
        (stage / 'opt/limen/installed').write_bytes(PAYLOAD)
        (stage / 'home/limen').mkdir(parents=True)
        (stage / 'home/limen/.bashrc').write_bytes(b'')
        cls.image = cls.directory / 'image.ext4'
        subprocess.run([str(E2FS / 'mke2fs'), '-q', '-F', '-t', 'ext4', '-b', '4096', '-m', '0',
                        '-d', str(stage), str(cls.image), '8192'], check=True)
        collected = tool('collect', '--tar', cls.archive, '--out', cls.metadata)
        assert collected.returncode == 0, collected.stderr

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.directory, ignore_errors=True)

    def test_staging_tree_loses_owners_and_setid_bits(self):
        """Without the repair the image is exactly as the bug report describes."""
        kind, mode, uid, _ = stat_fields(self.image, '/usr/bin/su')
        self.assertEqual(kind, 'regular')
        self.assertEqual(mode & 0o7000, 0, 'macOS tar kept a setuid bit')
        self.assertNotEqual(uid, 0, 'the staging tree already had UID 0')

    def test_repair_restores_owners_setid_bits_and_file_types(self):
        repaired = self.directory / 'repaired.ext4'
        shutil.copyfile(self.image, repaired)
        applied = tool('apply', '--image', repaired, '--metadata', self.metadata,
                       '--debugfs', E2FS / 'debugfs', '--dumpe2fs', E2FS / 'dumpe2fs',
                       '--default-owner', '0:0', '--report', self.directory / 'apply.json')
        self.assertEqual(applied.returncode, 0, applied.stderr)
        report = json.loads((self.directory / 'apply.json').read_text())
        self.assertEqual(report['missing_in_image'], 0)
        self.assertGreater(report['inodes_defaulted'], 0)

        self.assertEqual(stat_fields(repaired, '/usr/bin/su'), ('regular', 0o4755, 0, 0))
        self.assertEqual(stat_fields(repaired, '/usr/bin/wall'), ('regular', 0o2755, 0, 5))
        self.assertEqual(stat_fields(repaired, '/etc/shadow'), ('regular', 0o640, 0, 42))
        self.assertEqual(stat_fields(repaired, '/usr/bin/owned'), ('regular', 0o640, 104, 110))
        # A directory keeps its type: set_inode_field writes i_mode whole.
        self.assertEqual(stat_fields(repaired, '/usr/bin'), ('directory', 0o755, 0, 0))
        self.assertEqual(stat_fields(repaired, '/usr/bin/sulink')[0], 'symlink')
        # The hard link shares the repaired inode.
        self.assertEqual(stat_fields(repaired, '/usr/bin/suhard'), ('regular', 0o4755, 0, 0))
        # A Mac-installed file is in no archive, so the default owner covers it.
        self.assertEqual(stat_fields(repaired, '/opt/limen/installed')[2:], (0, 0))

        verified = tool('verify', '--image', repaired, '--metadata', self.metadata,
                        '--debugfs', E2FS / 'debugfs')
        self.assertEqual(verified.returncode, 0, verified.stdout + verified.stderr)
        self.assertEqual(json.loads(verified.stdout)['wrong'], 0)

        check = subprocess.run([str(E2FS / 'e2fsck'), '-fn', str(repaired)],
                               capture_output=True, text=True)
        self.assertEqual(check.returncode, 0, check.stdout)

    def test_verify_rejects_an_unrepaired_filesystem(self):
        verified = tool('verify', '--image', self.image, '--metadata', self.metadata,
                        '--debugfs', E2FS / 'debugfs')
        self.assertNotEqual(verified.returncode, 0)
        self.assertGreater(json.loads(verified.stdout)['wrong'], 0)

    def test_metadata_for_another_tree_is_refused(self):
        """A wrong extraction prefix must fail the build, not pass quietly."""
        stale = self.directory / 'stale.tsv'
        rows = [line for line in self.metadata.read_text().splitlines() if not line.startswith('#')]
        stale.write_text('\n'.join(row.replace('/usr/', '/opt/limen/x86-rootfs/usr/', 1)
                                   for row in rows) + '\n')
        applied = tool('apply', '--image', self.image, '--metadata', stale,
                       '--debugfs', E2FS / 'debugfs')
        self.assertNotEqual(applied.returncode, 0)
        self.assertIn('absent from the image', applied.stderr)


if __name__ == '__main__':
    unittest.main()
