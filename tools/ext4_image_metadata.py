#!/usr/bin/env python3
"""Restore container numeric owners and setid bits in a finished ext4 image.

`mke2fs -d` copies owner and mode from a macOS staging tree, and `tar -xf`
as an unprivileged macOS user cannot keep UID 0, a non-login GID such as
`shadow`, or any setuid/setgid bit. The image therefore ships every inode
owned by the builder's UID with those bits stripped. This tool reads the
intended metadata out of the same container archives the stage was extracted
from and writes it into the completed filesystem with debugfs, where those
numeric IDs have their guest meaning.

  collect --tar ARCHIVE --out TSV        record intended metadata (streamed)
  apply --image IMG --metadata TSV...    write it into the filesystem
  verify --image IMG --metadata TSV...   read it back for the same entries

`collect` reads a `docker export` stream without extracting it, so it needs
no privileges and no second copy of the tree. Later `--metadata` files win,
matching the order the archives were extracted. The archives already own the
guest account's home (uid 1000), so nothing is excluded by default; a caller
that wants a subtree left alone passes it to `--preserve`.
"""
import argparse
import json
import os
from pathlib import Path, PurePosixPath
import random
import re
import subprocess
import sys
import tarfile

# A hard link shares its target's inode, and a symlink's own mode is not
# meaningful; both are owned through the entry that carries the metadata.
SKIP_MODE = {tarfile.SYMTYPE, tarfile.LNKTYPE}
SKIP_ENTIRELY = {tarfile.LNKTYPE}

# debugfs writes i_mode whole, so a mode without its file-type bits turns a
# directory into an unknown type and breaks every path below it. The recorded
# mode therefore always carries the type, exactly as the inode stores it.
FILE_TYPE_BITS = {
    tarfile.REGTYPE: 0o100000,
    tarfile.AREGTYPE: 0o100000,
    tarfile.CONTTYPE: 0o100000,
    tarfile.DIRTYPE: 0o040000,
    tarfile.FIFOTYPE: 0o010000,
    tarfile.CHRTYPE: 0o020000,
    tarfile.BLKTYPE: 0o060000,
}
TYPE_MASK = 0o170000


def normalize(name, prefix=''):
    path = '/' + (prefix.strip('/') + '/' if prefix else '') + name.strip('/').replace('//', '/')
    return '/' if path == '/' else path.rstrip('/') or '/'


def collect(args):
    rows = []
    with tarfile.open(args.tar, mode='r|*') as archive:
        for member in archive:
            if member.type in SKIP_ENTIRELY:
                continue
            path = normalize(member.name, args.prefix)
            if path == '/':
                continue
            if member.type in SKIP_MODE:
                mode = -1
            elif member.type in FILE_TYPE_BITS:
                mode = FILE_TYPE_BITS[member.type] | (member.mode & 0o7777)
            else:
                # An unknown entry type would need a guessed i_mode; own it
                # rather than writing a type bit that isn't in the archive.
                raise SystemExit(f'{args.tar}: unsupported tar entry type {member.type!r} at {path}')
            rows.append((path, member.uid, member.gid, mode))
    with open(args.out, 'w', encoding='utf-8') as handle:
        handle.write('# path\tuid\tgid\tmode (-1 keeps the image mode)\n')
        for path, uid, gid, mode in rows:
            handle.write(f'{path}\t{uid}\t{gid}\t{mode}\n')
    setid = sum(1 for row in rows if row[3] > 0 and row[3] & 0o6000)
    print(f'{len(rows)} entries, {setid} setuid/setgid, from {args.tar}', flush=True)


def used_inodes(dumpe2fs, image):
    """Inode numbers in use, from the group descriptors' free-inode ranges."""
    completed = subprocess.run([dumpe2fs, image], capture_output=True, text=True)
    if completed.returncode != 0:
        raise SystemExit(f'{dumpe2fs} could not read {image}')
    total = re.search(r'^Inode count:\s+(\d+)', completed.stdout, re.MULTILINE)
    if not total:
        raise SystemExit(f'{image}: no inode count in the superblock dump')
    free = set()
    # Only the per-group lines are indented; the superblock's own
    # `Free inodes:` is a count. `[ \t]*` keeps the match on one line, since
    # `\s*` would run past the newline into the next group's heading.
    for line in re.findall(r'^[ \t]+Free inodes:[ \t]*(.*)$', completed.stdout, re.MULTILINE):
        for span in line.split(','):
            span = span.strip()
            if not span:
                continue
            bounds = span.split('-')
            if not all(bound.isdigit() for bound in bounds) or len(bounds) > 2:
                raise SystemExit(f'{image}: unexpected free-inode range {span!r}')
            free.update(range(int(bounds[0]), int(bounds[-1]) + 1))
    return [number for number in range(1, int(total.group(1)) + 1) if number not in free]


def beneath_removed(name, removed):
    while name:
        if name in removed:
            return True
        name = name.rpartition('/')[0]
    return False


def load(metadata, preserve, removed_index=None, stage_root=None, excluded=None):
    removed = set()
    if removed_index:
        if not stage_root:
            raise ValueError('trim metadata requires its staged root')
        for row in json.loads(Path(removed_index).read_text())['removed']:
            name = row['path']
            path = PurePosixPath(name)
            if not name or path.is_absolute() or '..' in path.parts:
                raise ValueError('invalid trimmed metadata path')
            removed.add('/' + name)
    intended = {}
    for path in metadata:
        with open(path, encoding='utf-8') as handle:
            for line in handle:
                if line.startswith('#'):
                    continue
                name, uid, gid, mode = line.rstrip('\n').split('\t')
                if any(name == root or name.startswith(root.rstrip('/') + '/') for root in preserve):
                    continue
                # Developer overlays can restore player headers/manuals. Only
                # skip a recorded removal while it is still absent; unrelated
                # missing paths must keep failing the normal consistency check.
                if (beneath_removed(name, removed)
                        and not os.path.lexists(Path(stage_root) / name.lstrip('/'))):
                    if excluded is not None:
                        excluded.append(name)
                    continue
                intended[name] = (int(uid), int(gid), int(mode))
    return intended


def addressable(path):
    # debugfs splits its command line on whitespace and has no quoting, so a
    # path containing any cannot be named; such a path is addressed by inode.
    return not re.search(r'\s', path)


def resolve_inode(debugfs, image, path):
    """Return the inode number for a path debugfs cannot address by name."""
    inode = 2
    for component in path.strip('/').split('/'):
        listing = subprocess.run([debugfs, '-R', f'ls -p <{inode}>', image],
                                 capture_output=True, text=True)
        found = None
        for line in listing.stdout.splitlines():
            fields = line.split('/')
            # /inode/mode/uid/gid/name/size/
            if len(fields) >= 6 and fields[5] == component:
                found = int(fields[1])
                break
        if found is None:
            return None
        inode = found
    return inode


def address(debugfs, image, path, cache):
    if addressable(path):
        return path
    if path not in cache:
        inode = resolve_inode(debugfs, image, path)
        cache[path] = None if inode is None else f'<{inode}>'
    return cache[path]


def apply_metadata(args):
    excluded = []
    intended = load(args.metadata, args.preserve, args.removed_index, args.stage_root, excluded)
    script, unresolved, cache = [], [], {}
    defaulted = 0
    if args.default_owner:
        # Files the staging tree installed from the Mac appear in no archive,
        # so give every inode the root ownership a Linux root filesystem
        # expects first; the archive metadata below then restores the few
        # non-root owners and the setid bits, the guest account's home
        # included.
        uid, gid = (int(value) for value in args.default_owner.split(':'))
        inodes = used_inodes(args.dumpe2fs, args.image)
        defaulted = len(inodes)
        for number in inodes:
            script.append(f'set_inode_field <{number}> uid {uid}')
            script.append(f'set_inode_field <{number}> gid {gid}')
    for path, (uid, gid, mode) in sorted(intended.items()):
        quoted = address(args.debugfs, args.image, path, cache)
        if quoted is None:
            # Absent, or present under a name this debugfs cannot reach.
            unresolved.append(path)
            continue
        script.append(f'set_inode_field {quoted} uid {uid}')
        script.append(f'set_inode_field {quoted} gid {gid}')
        if mode >= 0:
            if not mode & TYPE_MASK:
                raise SystemExit(f'{path}: recorded mode 0{mode:o} has no file-type bits')
            script.append(f'set_inode_field {quoted} mode 0{mode:o}')
    completed = subprocess.run([args.debugfs, '-w', '-f', '-', args.image],
                               input='\n'.join(script) + '\n', capture_output=True, text=True)
    output = completed.stdout + completed.stderr
    # debugfs reports a missing path as `<path>: File not found by ext2_lookup`.
    missing = sorted({match.group(1) for match in
                      re.finditer(r'^(.*?): File not found by ext2_lookup\s*$', output, re.MULTILINE)})
    echoed = re.compile(r'^(debugfs [0-9]|debugfs: set_inode_field |debugfs: ls |debugfs: $)')
    other = [line for line in output.splitlines()
             if line.strip() and not echoed.match(line) and 'File not found by ext2_lookup' not in line]
    report = {
        'image': args.image,
        'entries': len(intended),
        'trimmed_entries': len(excluded),
        'inodes_defaulted': defaulted,
        'commands': len(script),
        'missing_in_image': len(missing),
        'by_inode': sorted(value for value in cache.values() if value),
        'unresolved_paths': unresolved,
        'other_errors': other[:20],
        'exit': completed.returncode,
    }
    if args.report:
        with open(args.report, 'w', encoding='utf-8') as handle:
            json.dump(report | {'missing_sample': missing[:50]}, handle, indent=2, sort_keys=True)
    print(json.dumps(report, sort_keys=True), flush=True)
    if completed.returncode != 0 or other:
        raise SystemExit('debugfs rejected one or more metadata writes')
    if len(unresolved) > args.max_missing_fraction * max(len(intended), 1):
        raise SystemExit(f'{len(unresolved)} entries could not be addressed in the image')
    if len(missing) > args.max_missing_fraction * max(len(intended), 1):
        raise SystemExit(f'{len(missing)} of {len(intended)} entries are absent from the image; '
                         'check the archive order and extraction prefixes')



def verify(args):
    intended = load(args.metadata, args.preserve, args.removed_index, args.stage_root)
    names = sorted(path for path, value in intended.items() if value[2] > 0 and value[2] & 0o6000)
    names += sorted(path for path, value in intended.items() if value[0] or value[1])
    remaining = sorted(set(intended) - set(names))
    random.Random(args.seed).shuffle(remaining)
    names = list(dict.fromkeys(names + remaining[:args.sample]))
    cache = {}
    requested = [(path, address(args.debugfs, args.image, path, cache)) for path in names]
    requested = [pair for pair in requested if pair[1]]
    script = '\n'.join(f'stat {token}' for _, token in requested) + '\n'
    completed = subprocess.run([args.debugfs, '-f', '-', args.image],
                               input=script, capture_output=True, text=True)
    # debugfs echoes each command on stdout but reports a lookup failure on
    # stderr, and the two streams are buffered differently, so take the echoes
    # for ordering and the failures by name rather than relying on interleaving.
    blocks = re.split(r'debugfs: +stat ', completed.stdout)[1:]
    not_found = {match.group(1) for match in
                 re.finditer(r'^(.*?): File not found by ext2_lookup\s*$', completed.stderr, re.MULTILINE)}
    seen, wrong, absent = 0, [], []
    for index, block in enumerate(blocks):
        if index >= len(requested):
            break
        path = requested[index][0]
        mode = re.search(r'Mode:\s+0?(\d+)', block)
        kind = re.search(r'Type:\s+(\w+)', block)
        owner = re.search(r'User:\s+(\d+)\s+Group:\s+(\d+)', block)
        if (path in not_found or requested[index][1] in not_found
                or 'File not found by ext2_lookup' in block):
            # Absence is `apply`'s business; this step only judges what is there.
            absent.append(path)
            continue
        if path not in intended or not mode or not owner:
            wrong.append({'path': path, 'unreadable': block.splitlines()[0].strip()})
            continue
        seen += 1
        want_uid, want_gid, want_mode = intended[path]
        # debugfs prints only the permission bits, so compare on those and
        # check the type it resolved separately.
        have = (int(owner.group(1)), int(owner.group(2)), int(mode.group(1), 8) & 0o7777)
        expected_kind = {0o100000: 'regular', 0o040000: 'directory', 0o010000: 'FIFO',
                         0o020000: 'character', 0o060000: 'block'}.get(want_mode & TYPE_MASK)
        if want_mode >= 0 and expected_kind and kind and not kind.group(1).startswith(expected_kind[:4]):
            wrong.append({'path': path, 'want_type': expected_kind, 'have_type': kind.group(1)})
            continue
        if have[0] != want_uid or have[1] != want_gid or (want_mode >= 0 and have[2] != want_mode & 0o7777):
            wrong.append({'path': path,
                          'want': [want_uid, want_gid, f'0{want_mode & 0o7777:o}' if want_mode >= 0 else 'any'],
                          'have': [have[0], have[1], f'0{have[2]:o}']})
    result = {'image': args.image, 'checked': seen, 'requested': len(requested),
              'absent': len(absent), 'wrong': len(wrong), 'wrong_sample': wrong[:20]}
    print(json.dumps(result, sort_keys=True), flush=True)
    if args.report:
        with open(args.report, 'w', encoding='utf-8') as handle:
            json.dump(result | {'wrong_all': wrong, 'absent_all': absent}, handle, indent=2, sort_keys=True)
    if wrong or not seen:
        raise SystemExit('the filesystem does not carry the intended metadata')


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest='command', required=True)

    gather = commands.add_parser('collect')
    gather.add_argument('--tar', required=True)
    gather.add_argument('--out', required=True)
    gather.add_argument('--prefix', default='',
                        help='directory the archive is extracted into, as the guest sees it')
    gather.set_defaults(function=collect)

    for name, function in (('apply', apply_metadata), ('verify', verify)):
        action = commands.add_parser(name)
        action.add_argument('--image', required=True)
        action.add_argument('--metadata', required=True, nargs='+')
        action.add_argument('--debugfs', default='/opt/homebrew/opt/e2fsprogs/sbin/debugfs')
        action.add_argument('--preserve', nargs='*', default=[],
                            help='subtrees to leave exactly as the image has them')
        action.add_argument('--removed-index', help='exact player trim ledger')
        action.add_argument('--stage-root', help='staged tree, including any developer overlay')
        action.add_argument('--report')
        action.add_argument('--dumpe2fs', default='/opt/homebrew/opt/e2fsprogs/sbin/dumpe2fs')
        action.add_argument('--default-owner',
                            help='UID:GID for every inode before the archive metadata is applied')
        action.add_argument('--max-missing-fraction', type=float, default=0.02,
                            help='entries the image may legitimately lack, as a fraction')
        if name == 'verify':
            action.add_argument('--sample', type=int, default=400)
            action.add_argument('--seed', type=int, default=0)
        action.set_defaults(function=function)

    args = parser.parse_args()
    args.function(args)


if __name__ == '__main__':
    sys.exit(main())
