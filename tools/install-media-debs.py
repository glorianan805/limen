#!/usr/bin/env python3
"""Install exact Debian media packages, checking bytes across archive mirrors."""
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import urllib.error
import urllib.request


def main():
    lock = json.loads(Path('/tmp/debian-media-packages.lock.json').read_text())
    with tempfile.TemporaryDirectory(prefix='limen-media-debs-') as directory:
        paths = []
        for row in lock['packages']:
            path = Path(directory) / Path(row['Filename']).name
            errors = []
            for base in ('https://deb.debian.org/debian/',
                         f"https://snapshot.debian.org/archive/debian/{lock['snapshot']}/"):
                try:
                    with urllib.request.urlopen(base + row['Filename'], timeout=45) as response:
                        data = response.read()
                    if hashlib.sha256(data).hexdigest() != row['SHA256']:
                        raise ValueError('Debian media package hash mismatch: ' + row['Package'])
                    path.write_bytes(data)
                    break
                except (urllib.error.URLError, TimeoutError) as error:
                    errors.append(str(error))
            else:
                raise RuntimeError(row['Package'] + ': ' + '; '.join(errors))
            paths.append(str(path))
        subprocess.run(['dpkg', '--install', *paths], check=True)


if __name__ == '__main__':
    main()
