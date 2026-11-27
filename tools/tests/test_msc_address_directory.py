#!/usr/bin/env python3
"""Check exact address-directory lookup against a separate linear interval oracle."""
import argparse
import hashlib
import itertools
import json
from pathlib import Path
import random

U64 = (1 << 64) - 1
CHUNK = 1 << 31
OVERLAP = 256

def directory(ranges):
    ordered = sorted(ranges)
    result, prefix = [], 0
    for base, end in ordered:
        assert 0 <= base < end <= U64
        prefix = max(prefix, end)
        result.append((base, end, prefix))
    return result

def old_lookup(records, address, width):
    needed_end = (address + width) & U64
    lo, hi = 0, len(records)
    while lo < hi:
        mid = lo + (hi - lo) // 2
        if address >= records[mid][0]:
            lo = mid + 1
        else:
            hi = mid
    while lo:
        index = lo - 1
        base, end, prefix = records[index]
        if prefix < needed_end:
            break
        if address >= base and end >= needed_end and needed_end >= address:
            return index
        lo = index
    return None

def first_prefix_lookup(records, address, width):
    needed_end = (address + width) & U64
    lo, hi = 0, len(records)
    while lo < hi:
        mid = lo + (hi - lo) // 2
        if records[mid][2] >= needed_end:
            hi = mid
        else:
            lo = mid + 1
    if lo < len(records):
        base, end, _ = records[lo]
        if address >= base and end >= needed_end and needed_end >= address:
            return lo
    return None

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.output.exists():
        parser.error("output already exists")
    counts = {"queries": 0, "directories": 0, "valid": 0, "invalid": 0,
              "different_valid_alias_selection": 0}
    def check(ranges, queries):
        records = directory(ranges)
        counts["directories"] += 1
        for address, width in queries:
            assert 0 <= address <= U64 and 1 <= width <= OVERLAP
            valid = [i for i, (base, end, _) in enumerate(records)
                     if base <= address and address + width <= end]
            before = old_lookup(records, address, width)
            after = first_prefix_lookup(records, address, width)
            assert (before is not None) == bool(valid), (ranges, address, width, before, valid)
            assert (after is not None) == bool(valid), (ranges, address, width, after, valid)
            assert after is None or after in valid
            if before is not None and before != after:
                counts["different_valid_alias_selection"] += 1
            if after is not None:
                assert address - records[after][0] < 1 << 32
            counts["queries"] += 1
            counts["valid" if valid else "invalid"] += 1

    small = [(base, end) for base in range(6) for end in range(base + 1, 7)]
    for size in range(4):
        for ranges in itertools.combinations_with_replacement(small, size):
            check(ranges, itertools.product(range(9), (1, 2, 4, 8)))

    directed = [
        [], [(20, 100), (40, 60)], [(20, 40), (40, 60)],
        [(20, 80), (20, 100), (40, 60)], [(20, 80), (40, 80), (60, 80)],
        [(1, 2), (100, 200)], [(U64 - 256, U64)],
        [(CHUNK, CHUNK * 2 + OVERLAP), (CHUNK * 2, CHUNK * 3 + OVERLAP),
         (CHUNK * 3, CHUNK * 3 + 1024)],
    ]
    for ranges in directed:
        addresses = {0, 1, U64 - 256, U64 - 1, U64}
        for base, end in ranges:
            addresses.update(x for point in (base, end) for x in range(point - 2, point + 3)
                             if 0 <= x <= U64)
        check(ranges, itertools.product(sorted(addresses), (1, 2, 4, 8, 16, 32, 64, 128, 256)))

    rng = random.Random(0x00890087)
    for _ in range(2500):
        origin = rng.choice((0, 1 << 32, U64 - 2 * CHUNK))
        ranges = []
        for _ in range(rng.randrange(1, 41)):
            base = origin + rng.randrange(CHUNK)
            end = min(U64, base + rng.randrange(1, CHUNK + OVERLAP))
            ranges.append((base, end))
        queries = []
        for _ in range(32):
            base, end = rng.choice(ranges)
            address = rng.choice((base, end, rng.randrange(base, end)))
            address = min(U64, max(0, address + rng.randrange(-256, 257)))
            queries.append((address, rng.randrange(1, OVERLAP + 1)))
        check(ranges, queries)

    result = {"schema": 1, "method": "exhaustive small interval sets, directed boundaries, fixed-seed randomized aliases, independent unbounded-integer linear oracle",
              "source_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
              "counts": counts, "passed": True, "gpu_submissions": 0,
              "output_verified": False, "directory_abi_changed": False,
              "seed": "0x00890087"}
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result, indent=2))
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
