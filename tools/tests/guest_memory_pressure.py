#!/usr/bin/env python3
"""Disposable 8 GiB guest only: grow an explicitly killable working set in steps.

Run as the desktop user, never on the Mac or a personal disk. The mixed pattern
keeps half of each allocation incompressible so zram fills as well as RAM.
No synthetic input, frame-rate benchmark, or full command-line sampling.
"""
import argparse
import ctypes
import os
from pathlib import Path
import time


def main():
    if not Path('/proc/pressure/memory').exists() or not Path('/sys/block/zram0/mm_stat').exists():
        raise SystemExit('Requires a Linux disposable guest with PSI and active zram')
    if os.getuid() == 0:
        raise SystemExit('Run as limen; earlyoom deliberately ignores root')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--step-mib', type=int, default=128)
    parser.add_argument('--steps', type=int, default=192)
    parser.add_argument('--pause', type=float, default=0.5)
    parser.add_argument('--pattern', choices=['mixed', 'random', 'zero'], default='mixed')
    args = parser.parse_args()
    if not 1 <= args.step_mib <= 256 or not 1 <= args.steps <= 512 or args.pause < 0.1:
        parser.error('step must be 1..256 MiB, steps 1..512, pause >= 0.1 s')
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(15, b'limen-mem-load', 0, 0, 0) != 0:
        raise OSError(ctypes.get_errno(), 'PR_SET_NAME')
    Path('/proc/self/oom_score_adj').write_text('300')
    allocations = []
    size = args.step_mib * 1024 * 1024
    # Reuse a 1 MiB zero block rather than doubling peak RSS for each step.
    zero = bytes(1024 * 1024)
    print(f'LIMEN_MEMORY_TEST_START:pattern={args.pattern}:step_mib={args.step_mib}', flush=True)
    for step in range(args.steps):
        block = bytearray(size)
        for offset in range(0, size, len(zero)):
            random = args.pattern == 'random' or (args.pattern == 'mixed' and offset % (2 * len(zero)) == 0)
            block[offset:offset + len(zero)] = os.urandom(len(zero)) if random else zero
        allocations.append(block)
        print(f'LIMEN_MEMORY_TEST_ALLOCATED:mib={(step + 1) * args.step_mib}', flush=True)
        time.sleep(args.pause)
    print('LIMEN_MEMORY_TEST_LIMIT_REACHED:no-early-oom-kill', flush=True)
    time.sleep(60)


if __name__ == '__main__':
    main()
