#!/usr/bin/env python3
"""Reject kernels that cannot run the current guest's early memory setup."""
from pathlib import Path
import sys

REQUIRED = ('SWAP', 'ZRAM', 'ZRAM_BACKEND_ZSTD', 'PSI', 'LRU_GEN', 'LRU_GEN_ENABLED')


def verify(path):
    config = set(Path(path).read_text().splitlines())
    missing = [name for name in REQUIRED if 'CONFIG_' + name + '=y' not in config]
    if missing:
        raise ValueError('runtime kernel lacks built-in ' + ', '.join(missing) +
                         '; build the matching kernel with scripts/build-linux-4k')
    return config


if __name__ == '__main__':
    try:
        verify(sys.argv[1])
    except (OSError, ValueError, IndexError) as error:
        raise SystemExit(str(error))
    print('Verified runtime kernel memory prerequisites')
