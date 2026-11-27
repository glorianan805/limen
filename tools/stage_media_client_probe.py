#!/usr/bin/env python3
"""Stage the pinned, unmodified loopback-CDP dependency; never run pip."""
import argparse
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import subprocess
import tarfile

ROOT = Path(__file__).resolve().parents[1]


def stage(archive, output, lock):
    if hashlib.sha256(archive).hexdigest() != lock['archive_sha256']:
        raise ValueError('CDP qualification source archive changed')
    output.mkdir(parents=True, exist_ok=True)
    if any(output.iterdir()):
        raise ValueError('CDP source output must be empty')
    files = {}
    with tarfile.open(fileobj=io.BytesIO(archive)) as source:
        for member in source:
            name = PurePosixPath(member.name)
            if not name.parts or (name.parts[0] != 'websocket' and member.name != 'LICENSE'):
                continue
            if name.is_absolute() or '..' in name.parts or not (member.isfile() or member.isdir()):
                raise ValueError('unsafe CDP source member')
            # Ship the importable package, not upstream's network test tools
            # or their synthetic authentication/cookie fixtures.
            if len(name.parts) > 2 or (len(name.parts) == 2 and name.parts[1] in ('tests', '_wsdump.py')):
                continue
            if member.isdir():
                continue
            target = output / ('websocket-client.LICENSE' if member.name == 'LICENSE' else str(name))
            target.parent.mkdir(parents=True, exist_ok=True)
            data = source.extractfile(member).read()
            target.write_bytes(data)
            target.chmod(0o644)
            files[str(target.relative_to(output))] = hashlib.sha256(data).hexdigest()
    if 'websocket/__init__.py' not in files or 'websocket-client.LICENSE' not in files:
        raise ValueError('CDP source archive is incomplete')
    (output / 'source.json').write_text(json.dumps(dict(lock, files=files,
        scope='unmodified Python source, explicit local Steam qualification only; no ordinary client debugging'), indent=2) + '\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    lock = json.loads((ROOT / 'config/media-client-probe.lock.json').read_text())
    cache = ROOT / 'build/upstream/websocket-client-1.10.0'
    if not cache.exists():
        cache.mkdir(parents=True)
        subprocess.run(['git', 'init', '-q', str(cache)], check=True)
    if subprocess.run(['git', '-C', str(cache), 'cat-file', '-e', lock['revision'] + '^{commit}'],
                      capture_output=True).returncode:
        subprocess.run(['git', '-C', str(cache), 'fetch', '--depth', '1', lock['repository'], lock['revision']], check=True)
    archive = subprocess.check_output(['git', '-C', str(cache), 'archive', '--format=tar', lock['revision']])
    stage(archive, args.output.resolve(), lock)
    print('Staged pinned local Steam qualification dependency')


if __name__ == '__main__':
    main()
