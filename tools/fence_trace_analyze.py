#!/usr/bin/env python3
"""Stream Limen fence/control-stall logs; only live fence state is disk-backed.

Examples:
  python3 tools/fence_trace_analyze.py session/stderr.log > fences.jsonl
  zstdcat session/stderr.log.zst | python3 tools/fence_trace_analyze.py - > fences.jsonl

A response alone is not evidence that a guest still waits. Use
--guest-wait-context only when a contemporaneous guest capture establishes that
observation. Contexts, fence IDs, and raw/normalized ring IDs are kept distinct.
"""
from __future__ import annotations

import argparse
from collections import Counter, OrderedDict
import json
import re
import sqlite3
import sys
import tempfile

TRACE = re.compile(
    r"LIMEN_FENCE_TRACE time_ns=(\d+) event=([a-z_]+) "
    r"context=(\d+) ring=(\d+) fence=(\d+) detail=(\d+)"
)
ACTIVITY = "LIMEN_RENDERER_ACTIVITY:"
OWNER = "LIMEN_GRAPHICS_CONTEXT_OWNER:"
STALL = "LIMEN_GPU_CONTROL_STALL:"
MAX_LINE = 65536
BRANCHES = (
    "registered_without_callback",
    "callback_without_retire_or_consume",
    "consumed_without_response",
    "response_with_guest_wait",
)


def bounded_lines(stream, stats):
    """Discard overlong records without allocating an arbitrarily long line."""
    while True:
        line = stream.readline(MAX_LINE + 1)
        if not line:
            return
        if len(line) > MAX_LINE:
            stats["overlong_lines"] += 1
            while line and not line.endswith("\n"):
                line = stream.readline(MAX_LINE + 1)
            continue
        if not line.endswith("\n"):
            stats["partial_final_lines"] += 1
            # An interrupted multi-writer record is not trustworthy evidence.
            return
        yield line


class Analyzer:
    def __init__(self, database, emit):
        self.db = sqlite3.connect(database)
        self.db.row_factory = sqlite3.Row
        self.db.execute("PRAGMA cache_size=-2048")
        self.db.execute("PRAGMA temp_store=FILE")
        self.db.execute("PRAGMA journal_mode=OFF")
        self.db.executescript("""
            CREATE TABLE fences (
                context INTEGER, generation INTEGER, ring INTEGER, fence TEXT,
                ordinal INTEGER, registered INTEGER DEFAULT 0,
                callback INTEGER DEFAULT 0, retired INTEGER DEFAULT 0,
                consumed INTEGER DEFAULT 0, first_ns TEXT, last_ns TEXT,
                PRIMARY KEY(context, generation, ring, fence)
            );
            CREATE INDEX fence_queue ON fences(context, generation, ring, ordinal);
        """)
        self.emit = emit
        self.contexts = {}
        self.generations = Counter()
        self.stats = Counter()
        self.ordinal = 0
        # Bound recent completion deduplication; never retain the entire trace.
        self.completed = OrderedDict()
        self.completed_limit = 4096

    def close(self):
        self.db.close()

    def context(self, context):
        if context not in self.contexts:
            self.generations[context] += 1
            self.contexts[context] = {
                "context": context, "generation": self.generations[context],
                "name": "", "created_observed": False, "events": Counter(),
                "last_response": None, "last_stall": None, "stall_count": 0,
                "cancelled": False, "destroyed": False,
                "lifecycle": [],
            }
        return self.contexts[context]

    def event(self, event, context, ring, fence, ns, detail=0):
        state = self.context(context)
        state["events"][event] += 1
        key = (context, state["generation"], ring, str(fence))
        if event in {"destroy_enqueue", "destroy_held", "destroy_dispatch",
                     "destroy_joined", "context_cancel"}:
            if len(state["lifecycle"]) == 8:
                state["lifecycle"].pop(0)
            state["lifecycle"].append({"event": event, "time_ns": ns, "detail": detail})
            if event == "context_cancel":
                state["cancelled"] = True
            return
        if event not in {"register", "callback", "retire", "consume", "response"}:
            return  # received/queue_held include immediate and non-renderer fences.
        row = self.db.execute(
            "SELECT * FROM fences WHERE context=? AND generation=? AND ring=? AND fence=?",
            key,
        ).fetchone()
        if event == "register":
            self.completed.pop(key, None)  # The guest may reuse a completed ID.
        elif row is None and key in self.completed:
            self.stats["duplicate_completed_events"] += 1
            return
        if event == "response":
            if row is None:
                # received/response log the wire ring. Registry events normalize
                # unspecified rings to zero; normalize only when unambiguous.
                candidates = self.db.execute(
                    "SELECT * FROM fences WHERE context=? AND generation=? AND fence=? LIMIT 2",
                    (key[0], key[1], key[3]),
                ).fetchall()
                if len(candidates) == 1:
                    row = candidates[0]
                    key = (key[0], key[1], row["ring"], key[3])
                    self.stats["normalized_response_rings"] += 1
                elif len(candidates) > 1:
                    self.stats["ambiguous_response_rings"] += 1
            state["last_response"] = {
                "ring": key[2], "wire_ring": ring, "fence": fence,
                "time_ns": ns, "failed": bool(detail),
                "registered_observed": bool(row and row["registered"]),
                "consumed_observed": bool(row and row["consumed"]),
            }
            if row is not None:
                self.completed[key] = None
                while len(self.completed) > self.completed_limit:
                    self.completed.popitem(last=False)
                self.db.execute(
                    "DELETE FROM fences WHERE context=? AND generation=? AND ring=? AND fence=?",
                    key,
                )
            else:
                self.stats["responses_without_registry_match"] += 1
            return
        if row is None:
            self.ordinal += 1
            self.db.execute(
                "INSERT INTO fences(context,generation,ring,fence,ordinal,first_ns,last_ns)"
                " VALUES(?,?,?,?,?,?,?)", (*key, self.ordinal, str(ns), str(ns)),
            )
            row = self.db.execute(
                "SELECT * FROM fences WHERE context=? AND generation=? AND ring=? AND fence=?",
                key,
            ).fetchone()
        if event == "register":
            if row["registered"]:
                self.stats["duplicate_registers"] += 1
            self.db.execute(
                "UPDATE fences SET registered=1,last_ns=?"
                " WHERE context=? AND generation=? AND ring=? AND fence=?",
                (str(ns), *key),
            )
        elif event == "callback":
            # The callback names the last fence in an ordered ring submission.
            # Do not compare numeric fence values (they can wrap).
            self.db.execute(
                "UPDATE fences SET callback=1,last_ns=?"
                " WHERE context=? AND generation=? AND ring=?"
                " AND (ordinal=? OR (ordinal<? AND ?)) AND retired=0",
                (str(ns), key[0], key[1], key[2], row["ordinal"], row["ordinal"], row["registered"]),
            )
        elif event == "retire":
            pending = self.db.execute(
                "SELECT COUNT(*) FROM fences WHERE context=? AND generation=? AND ring=?"
                " AND ordinal<=? AND registered=1 AND retired=0",
                (key[0], key[1], key[2], row["ordinal"]),
            ).fetchone()[0]
            if pending != detail:
                self.stats["retire_count_mismatches"] += 1
            # A retire record is direct evidence that these earlier entries were
            # covered; callback text can interleave with another stderr writer.
            self.db.execute(
                "UPDATE fences SET callback=1,retired=1,last_ns=?"
                " WHERE context=? AND generation=? AND ring=? AND ordinal<=? AND retired=0",
                (str(ns), key[0], key[1], key[2], row["ordinal"]),
            )
        elif event == "consume":
            self.db.execute(
                "UPDATE fences SET consumed=1,last_ns=?"
                " WHERE context=? AND generation=? AND ring=? AND fence=?",
                (str(ns), *key),
            )

    def feed(self, line):
        self.stats["lines"] += 1
        match = TRACE.search(line)
        if match:
            ns, event, context, ring, fence, detail = match.groups()
            self.stats["fence_records"] += 1
            self.event(event, int(context), int(ring), int(fence), int(ns), int(detail))
            return
        if "LIMEN_FENCE_TRACE" in line:
            self.stats["malformed_fence_records"] += 1
        for prefix in (ACTIVITY, OWNER):
            if prefix in line:
                try:
                    value, _ = json.JSONDecoder().raw_decode(line.split(prefix, 1)[1].lstrip())
                    context = int(value["context"])
                    if prefix == ACTIVITY and value.get("kind") == "created":
                        if context in self.contexts:
                            self.flush(context, "context_recreated")
                        state = self.context(context)
                        state["created_observed"] = True
                        state["name"] = str(value.get("name", ""))[:512]
                    elif prefix == ACTIVITY and value.get("kind") == "destroyed":
                        self.context(context)["destroyed"] = True
                        # Cancellation and failed responses follow this record.
                        # Flush only on the next create or end of input.
                    elif prefix == OWNER:
                        self.context(context)["owner"] = value
                except (ValueError, TypeError, KeyError):
                    self.stats["malformed_context_records"] += 1
                return
        if STALL in line:
            text = line.split(STALL, 1)[1].rstrip()
            self.stats["stall_records"] += 1
            contexts = {int(x) for x in re.findall(r"/ctx=(\d+)/", text)}
            # pending_first contains (command, context, timeline, fence).
            pending = text.split("pending_first=", 1)[-1].split("held_first=", 1)[0]
            contexts.update(int(x) for x in re.findall(r"\(\d+,\s*(\d+),", pending))
            counts = dict(re.findall(r"(pending_count|held_count)=(\d+)", text))
            for context in contexts:
                state = self.context(context)
                state["stall_count"] += 1
                state["last_stall"] = {
                    "line": self.stats["lines"],
                    "pending_count": int(counts.get("pending_count", 0)),
                    "held_count": int(counts.get("held_count", 0)),
                    "record": text[:8192],
                }

    def flush(self, context, reason, guest_wait=False):
        state = self.contexts.pop(context)
        counts = Counter()
        for row in self.db.execute(
            "SELECT * FROM fences WHERE context=? AND generation=? ORDER BY ordinal",
            (context, state["generation"]),
        ):
            if row["consumed"]:
                branch = BRANCHES[2]
            elif row["callback"] or row["retired"]:
                branch = BRANCHES[1]
            elif row["registered"]:
                branch = BRANCHES[0]
            else:
                branch = "incomplete_capture"
            if state["cancelled"] or state["destroyed"]:
                branch = "cancelled_context_fence"
            counts[branch] += 1
            self.emit({
                "type": "fence", "context": context, "generation": state["generation"],
                "ring": row["ring"], "fence": int(row["fence"]), "branch": branch,
                "registered": bool(row["registered"]), "callback": bool(row["callback"]),
                "retired": bool(row["retired"]), "consumed": bool(row["consumed"]),
                "first_ns": int(row["first_ns"]), "last_ns": int(row["last_ns"]),
                "observation_end": reason,
            })
        if (guest_wait and not state["cancelled"] and not state["destroyed"]
                and state["last_response"] and not state["last_response"]["failed"]):
            counts[BRANCHES[3]] += 1
            self.emit({
                "type": "guest_wait", "context": context,
                "generation": state["generation"], "branch": BRANCHES[3],
                "last_response": state["last_response"],
                "observation": "user supplied --guest-wait-context at this capture boundary",
                "limit": "Context-level correlation; identity of the guest's waited object is not proved.",
            })
        state.update(type="context", observation_end=reason, branches=dict(counts))
        state["events"] = dict(state["events"])
        self.emit(state)
        self.db.execute("DELETE FROM fences WHERE context=? AND generation=?",
                        (context, state["generation"]))

    def finish(self, guest_wait_contexts=()):
        requested = set(guest_wait_contexts)
        for context in list(self.contexts):
            self.flush(context, "end_of_capture", context in requested)
            requested.discard(context)
        self.stats["guest_wait_contexts_not_seen"] = len(requested)
        self.emit({"type": "summary", **dict(self.stats),
                   "note": "Outstanding states are investigation branches, not proof of a hang."})


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trace", help="plain text trace or - for stdin; pipe zstdcat for .zst")
    parser.add_argument("--guest-wait-context", type=int, action="append", default=[],
                        help="context observed still waiting at the capture boundary (repeatable)")
    args = parser.parse_args(argv)
    emit = lambda record: print(json.dumps(record, separators=(",", ":")), flush=True)
    with tempfile.TemporaryDirectory(prefix="limen-fence-state-") as temporary:
        analyzer = Analyzer(temporary + "/live.sqlite", emit)
        stream = sys.stdin if args.trace == "-" else open(args.trace, encoding="utf-8", errors="replace")
        try:
            for line in bounded_lines(stream, analyzer.stats):
                analyzer.feed(line)
            analyzer.finish(args.guest_wait_context)
            return 0 if analyzer.stats["fence_records"] else 2
        finally:
            if stream is not sys.stdin:
                stream.close()
            analyzer.close()


if __name__ == "__main__":
    raise SystemExit(main())
