#!/usr/bin/env python3
"""Can a runtime refresh actually deliver what it carries?

An update may only write paths on `runtime_migration.rs`'s `ROOTS` allowlist,
and nothing else on an existing disk changes. So a library that a carried
binary needs must either be on that list too or already exist on the disk
being refreshed. Otherwise refresh installs something that cannot load.

This resolves every carried Debian path's dynamic dependencies inside the
pinned container image, subtracts the allowlist, and — with
`--baseline-image` — subtracts what an older sealed image already has. What
remains is a real delivery gap, and the audit exits nonzero.

  tools/audit_refresh_closure.py --image limen-runtime-arm64:debian-trixie \
      --baseline-image build/guest/runtime-root.ext4

The container is only read: one `docker run` resolves dependencies with its
own loader, which is the only correct resolver for its ABI.
"""
import argparse
import json
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / 'crates/limen-app/src/runtime_migration.rs'
# Paths the macOS builder installs; they do not exist in the container image.
HOST_INSTALLED = ('/opt/limen', '/usr/local')


def allowlist():
    text = SOURCE.read_text()
    block = text[text.index('const ROOTS: &[&str] = &['):]
    return re.findall(r'"([^"]+)"', block[:block.index('\n];')])


def carried(path, roots):
    return any(path == root or path.startswith(root.rstrip('/') + '/') for root in roots)


def merged(path):
    """Debian's /lib, /bin and /sbin are symlinks into /usr."""
    return '/usr' + path if path.startswith(('/lib/', '/bin/', '/sbin/')) else path


def resolve_in_image(image, paths):
    """Each carried ELF file and the libraries its own loader resolves."""
    script = ['set -eu', 'for path in \\'] + [f'  {path} \\' for path in paths] + ['  ; do', '''
  test -e "$path" || continue
  if test -d "$path"; then files=$(find "$path" -type f 2>/dev/null); else files="$path"; fi
  for file in $files; do
    head -c 4 "$file" 2>/dev/null | grep -q 'ELF' || continue
    ldd "$file" 2>/dev/null | sed -n 's/.*=> \\(\\/[^ ]*\\).*/\\1/p' | while read -r lib; do
      printf '%s|%s\\n' "$file" "$lib"
    done
  done
done''']
    completed = subprocess.run(
        ['docker', 'run', '-i', '--rm', '--platform', 'linux/arm64', image, 'sh', '-s'],
        input='\n'.join(script), capture_output=True, text=True, check=True)
    pairs = defaultdict(set)
    for line in completed.stdout.splitlines():
        consumer, library = line.split('|', 1)
        pairs[merged(library)].add(consumer)
    return pairs


def present_in_image(image, paths, debugfs):
    """Paths an already-sealed ext4 image holds, by either merged name."""
    def missing(candidates):
        if not candidates:
            return set()
        done = subprocess.run([debugfs, '-f', '-', str(image)],
                              input='\n'.join(f'stat {path}' for path in candidates) + '\n',
                              capture_output=True, text=True)
        return {match.group(1) for match in
                re.finditer(r'^(.*?): File not found by ext2_lookup\s*$', done.stderr, re.MULTILINE)}

    absent = missing(paths)
    alternate = {path: path.replace('/usr/lib/', '/lib/', 1)
                 for path in absent if path.startswith('/usr/lib/')}
    unresolved = missing(sorted(alternate.values()))
    return {path for path in absent if alternate.get(path, path) in unresolved or path not in alternate}


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--image', default='limen-runtime-arm64:debian-trixie')
    parser.add_argument('--baseline-image', type=Path,
                        help='an older sealed ext4 image whose contents a refresh would keep')
    parser.add_argument('--debugfs', default='/opt/homebrew/opt/e2fsprogs/sbin/debugfs')
    parser.add_argument('--report', type=Path)
    args = parser.parse_args()

    roots = allowlist()
    pairs = resolve_in_image(args.image, [r for r in roots if not r.startswith(HOST_INSTALLED)])
    uncarried = {path: sorted(consumers) for path, consumers in pairs.items()
                 if not carried(path, roots)}
    gap = sorted(uncarried)
    if args.baseline_image:
        gap = sorted(present_in_image(args.baseline_image, gap, args.debugfs))

    result = {
        'roots': len(roots),
        'resolved_dependencies': len(pairs),
        'not_carried_by_roots': len(uncarried),
        'baseline_image': str(args.baseline_image) if args.baseline_image else None,
        'undeliverable': {path: uncarried[path] for path in gap},
    }
    print(json.dumps(result, indent=2, sort_keys=True))
    if args.report:
        args.report.write_text(json.dumps(result, indent=2, sort_keys=True) + '\n')
    if gap:
        raise SystemExit(f'{len(gap)} dependencies can reach neither the allowlist nor an old disk')


if __name__ == '__main__':
    sys.exit(main())
