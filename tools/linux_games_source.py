"""Prepare redistributable corresponding source without a credential core fixture."""
import copy
import gzip
import hashlib
import json
import lzma
from pathlib import Path
import re
import tarfile
import tempfile


GCC_ARCHIVE = 'gcc-14_14.2.0.orig.tar.gz'
GCC_DSC = 'gcc-14_14.2.0-19.dsc'
GCC_INNER = 'gcc-14-14.2.0/gcc-14.2.0-dfsg.tar.xz'
OMITTED_CORE = 'gcc-14.2.0/libgo/go/debug/elf/testdata/hello-world-core.gz'


def sha(path, algorithm='sha256'):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, algorithm).hexdigest()


def verify_dsc(path):
    """Check each source member against the .dsc SHA-256 and byte count."""
    text = path.read_text()
    section = text.split('Checksums-Sha256:\n', 1)[1].split('\n\n', 1)[0]
    rows = re.findall(r'^ ([0-9a-f]{64}) (\d+) (\S+)$', section, re.M)
    assert rows, path.name
    for expected, size, name in rows:
        member = path.parent / name
        assert member.parent == path.parent and member.is_file(), name
        assert member.stat().st_size == int(size) and sha(member) == expected, name


def repack_gcc_source(directory):
    """Omit one unrelated binary test core, preserving all program source files.

    GCC's Go ELF parser core fixture retains an upstream environment credential
    pair. It is unrelated to the libgcc/libstdc++ binaries shipped here. Keep
    the signed original .dsc as provenance; supply a clearly documented,
    unsigned .dsc with the repacked archive's actual checksums for extraction.
    """
    archive = directory / GCC_ARCHIVE
    dsc = directory / GCC_DSC
    verify_dsc(dsc)
    original_hash = sha(archive)
    original_dsc = dsc.read_bytes()
    omitted = []
    with tempfile.TemporaryDirectory(prefix='gcc-source-repack-', dir=directory.parent) as temporary:
        temporary = Path(temporary)
        inner_path = temporary / 'gcc.tar.xz'
        with tarfile.open(archive, 'r:gz') as outer:
            with lzma.open(inner_path, 'wb', preset=6) as compressed:
                with tarfile.open(fileobj=compressed, mode='w|', format=tarfile.GNU_FORMAT) as target:
                    with tarfile.open(fileobj=outer.extractfile(GCC_INNER), mode='r|xz') as source:
                        for member in source:
                            if member.name == OMITTED_CORE:
                                data = source.extractfile(member).read()
                                omitted.append({'path': member.name, 'sha256': hashlib.sha256(data).hexdigest(),
                                                'bytes': len(data)})
                                continue
                            target.addfile(copy.copy(member), source.extractfile(member) if member.isfile() else None)
        assert len(omitted) == 1, 'expected exactly one upstream core fixture'
        replacement = temporary / GCC_ARCHIVE
        with replacement.open('wb') as raw, gzip.GzipFile(fileobj=raw, mode='wb', filename='', mtime=0) as compressed:
            with tarfile.open(fileobj=compressed, mode='w|', format=tarfile.GNU_FORMAT) as target:
                with tarfile.open(archive, 'r:gz') as source:
                    for member in source:
                        info = copy.copy(member)
                        if member.name == GCC_INNER:
                            info.size = inner_path.stat().st_size
                            with inner_path.open('rb') as stream:
                                target.addfile(info, stream)
                        else:
                            target.addfile(info, source.extractfile(member) if member.isfile() else None)
        replacement.replace(archive)
    records = directory / 'original-records'
    records.mkdir()
    (records / GCC_DSC).write_bytes(original_dsc)
    text = original_dsc.decode()
    text = 'Format:' + text.split('Format:', 1)[1].split('\n-----BEGIN PGP SIGNATURE-----', 1)[0].rstrip() + '\n'
    algorithms = {32: 'md5', 40: 'sha1', 64: 'sha256'}
    def replace_checksum(match):
        return f' {sha(archive, algorithms[len(match[1])])} {archive.stat().st_size} {GCC_ARCHIVE}'
    text, count = re.subn(r'^ ([0-9a-f]{32}|[0-9a-f]{40}|[0-9a-f]{64}) \d+ '
                         + re.escape(GCC_ARCHIVE) + r'$', replace_checksum, text, flags=re.M)
    assert count == 3, 'expected all three .dsc checksum records'
    dsc.write_text(text)
    verify_dsc(dsc)
    record = {'source_package': 'gcc-14 14.2.0-19', 'archive': GCC_ARCHIVE,
              'original_archive_sha256': original_hash, 'published_archive_sha256': sha(archive),
              'original_dsc_sha256': hashlib.sha256(original_dsc).hexdigest(),
              'published_dsc_sha256': sha(dsc), 'published_dsc_signed': False,
              'omitted_binary_fixtures': omitted,
              'reason': 'Upstream ELF core fixture contains an environment credential pair. '
                        'All program source, Debian changes and build inputs for the shipped GCC runtime libraries are unchanged.'}
    (directory / 'SOURCE-REPACKS.json').write_text(json.dumps(record, indent=2, sort_keys=True) + '\n')
    return record
