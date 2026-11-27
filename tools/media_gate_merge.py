#!/usr/bin/env python3
"""Join per-consumer media gate runs into the single-run evidence layout.

Fails unless every expected consumer produced its report and every row passed,
so a consumer that never ran cannot look like a pass.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import shutil
import sys


def merge(output: Path, consumers: list[str]) -> list[dict]:
    rows, problems = [], []
    for consumer in consumers:
        run = output / (".run-" + consumer)
        report = run / "results.json"
        if not report.is_file():
            problems.append(consumer + ": no report")
            continue
        found = json.loads(report.read_text())
        if not any(row.get("consumer") == consumer for row in found):
            problems.append(consumer + ": report lacks its own row")
        rows.extend(found)
        for child in sorted(run.iterdir()):
            if child.name != "results.json":
                shutil.move(str(child), str(output / child.name))
        report.unlink()
        run.rmdir()
    (output / "results.json").write_text(json.dumps(rows, indent=2) + "\n")
    problems += [str(row.get("consumer")) + ": failed" for row in rows if not row.get("passed")]
    if problems:
        raise SystemExit("media gate: " + "; ".join(problems))
    return rows


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("consumers", nargs="+")
    args = parser.parse_args()
    rows = merge(args.output, args.consumers)
    print(json.dumps(dict(passed=True, checks=len(rows), consumers=len(args.consumers))))
    return 0


if __name__ == "__main__":
    sys.exit(main())
