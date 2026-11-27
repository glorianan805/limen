#!/usr/bin/env python3
"""Count KK source-library requests inside the serial GPL pixel fixture's phases.

Pass a combined stdout/stderr trace from kosmickrisp_gpl_guest with
LIMEN_GPL_COMPILE_PHASES=1 and the instrumented KK bridge. This counts API
requests, not Metal compiler-service work or elapsed time. Exit nonzero if
executable linking requests source libraries, or if the trace is incomplete.
"""
import argparse
import json
from pathlib import Path
import re


def summarize(text, *, direct=False):
    records, active, outside, observed = [], None, 0, 0
    for line in text.splitlines():
        marker = re.fullmatch(
            r"GPL_COMPILE_PHASE (begin|end) phase=(\S+) part=(\d+) lto=([01])(?: result=(-?\d+))?", line)
        if marker:
            event, phase, part, lto, result = marker.groups()
            key = (phase, int(part), int(lto))
            if event == "begin":
                if active is not None or result is not None:
                    raise ValueError("nested or malformed begin marker")
                active = dict(phase=phase, part=int(part), lto=int(lto), source_requests=0,
                              source_failures=0, body_source_requests=0,
                              body_binary_requests=0, body_binary_failures=0,
                              wrapper_source_requests=0, fallbacks=0, integrated_links=0)
            else:
                if active is None or key != (active["phase"], active["part"], active["lto"]) or result is None:
                    raise ValueError("unmatched end marker")
                active["result"] = int(result)
                records.append(active)
                active = None
        if "LIMEN_METAL_CACHE:source-library-request=1:" in line:
            observed += 1
            success = re.search(r":success=([01])(?:\s|$)", line)
            if success is None:
                raise ValueError("malformed source-library record")
            if active is None:
                outside += 1
            else:
                active["source_requests"] += 1
                active["source_failures"] += success[1] == "0"
        if active is not None:
            for marker, field in (("LIMEN_GPL:body-source-request=1", "body_source_requests"),
                                  ("LIMEN_GPL:body-binary-request=1", "body_binary_requests"),
                                  ("LIMEN_GPL:body-binary-request=1:success=0", "body_binary_failures"),
                                  ("LIMEN_GPL:wrapper-source-request=1", "wrapper_source_requests"),
                                  ("LIMEN_GPL:fallback=1", "fallbacks"),
                                  ("LIMEN_GPL:executable=1", "integrated_links")):
                active[field] += marker in line
    if active is not None:
        raise ValueError("unterminated phase")
    expected = [(phase, part, lto) for lto in (0, 1) for _ in range(3)
                for phase, part in [("library", 0), ("library", 1), ("library", 2),
                                    ("library", 3), ("combined-library", 4), ("executable-link", 5)]]
    if direct:
        expected = [key for key in expected if key[0] != "combined-library"]
    if [(r["phase"], r["part"], r["lto"]) for r in records] != expected:
        raise ValueError("expected all four libraries, combined library and executable link for each of six draws")
    if any(r["result"] or r["source_failures"] for r in records):
        raise ValueError("pipeline or source-library creation failed")
    if not observed:
        raise ValueError("no source-request records; trace instrumentation hasn't been established")
    lifetime = r"(?:library-inputs-destroyed-before-draw|nested-library-inputs-destroyed-before-link)"
    if set(re.findall(rf"GPL_GUEST_OK:lto=([01]) {lifetime} pixels=48", text)) != {"0", "1"}:
        raise ValueError("missing completed GPU pixel controls")
    totals = {phase: sum(r["source_requests"] for r in records if r["phase"] == phase)
              for phase in ("library", "combined-library", "executable-link")}
    body_totals = {phase: sum(r["body_source_requests"] for r in records if r["phase"] == phase)
                   for phase in totals}
    binary_bodies = (sum(r["body_binary_requests"] for r in records) == 12 and
                     body_totals == dict(library=12, **{"combined-library": 0, "executable-link": 0}) and
                     not any(r["fallbacks"] or r["body_binary_failures"] for r in records) and
                     sum(r["integrated_links"] for r in records) == 6)
    wrappers_only = all(r["source_requests"] == r["wrapper_source_requests"]
                        for r in records if r["phase"] != "library")
    return dict(totals=totals, body_source_totals=body_totals,
                integrated_binary_bodies=binary_bodies, wrappers_only=wrappers_only,
                outside_phase_source_requests=outside, phases=records,
                no_link_source_requests=totals["executable-link"] == 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trace", type=Path)
    parser.add_argument("--direct", action="store_true")
    parser.add_argument("--require-binary-bodies", action="store_true")
    parser.add_argument("--allow-wrapper-sources", action="store_true")
    args = parser.parse_args()
    result = summarize(args.trace.read_text(), direct=args.direct)
    print(json.dumps(result, indent=2))
    passed = (result["wrappers_only"] and result["integrated_binary_bodies"]
              if args.allow_wrapper_sources else result["no_link_source_requests"])
    if args.require_binary_bodies:
        passed &= result["integrated_binary_bodies"]
    raise SystemExit(0 if passed else 1)


if __name__ == "__main__":
    main()
