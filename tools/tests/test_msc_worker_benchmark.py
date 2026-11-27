#!/usr/bin/env python3
"""CPU tests for B1 trace validity, balanced plans and acceptance calculations."""
import ast
import json
from pathlib import Path
import re
import sys
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
import msc_worker_benchmark as bench


def record(phase, **values):
    return bench.PREFIX + "phase=" + phase + " " + " ".join(
        f"{key}={value}" for key, value in values.items()) + "\n"


def good_trace():
    parent = "LIMEN_KK_MSC worker_request pid=222 bytes=64\n"
    parent += record("parent", pid=111, worker=222, thread=33, start_ns=100,
                     serialize_ns=5, acquire_ns=5, roundtrip_ns=70, finalize_ns=15,
                     cleanup_ns=5, total_ns=100, request_bytes=64, response_bytes=128,
                     ok=1, stage=0)
    worker = record("startup", pid=222, requested_qos=17, before_load_ns=2,
                    driver_load_ns=6, entry_lookup_ns=2, helper_ns=10)
    worker += record("ready", pid=222, requested_qos=17, converter_load_ns=5)
    worker += record("child", pid=222, sequence=1, start_ns=120, prepare_ns=5,
                     compile_ns=40, encode_ns=5, send_ns=5, service_ns=55,
                     request_bytes=64, response_bytes=128, ok=1, sent=1, stage=0)
    return parent, {222: worker}


class ProfileTests(unittest.TestCase):
    def test_valid_trace(self):
        result = bench.parse_worker_profile(*good_trace(), parent_pid=111)
        self.assertTrue(result["verified"])
        self.assertEqual((result["requests"], result["workers"], result["caller_threads"]), (1, 1, 1))
        self.assertEqual(result["nanoseconds"]["parent"]["roundtrip_ns"]["median"], 70)
        self.assertEqual(result["peak_concurrent_parent_requests"], 1)

    def test_empty_warm_cache_hit(self):
        result = bench.parse_worker_profile("", {}, parent_pid=111)
        self.assertTrue(result["verified"])
        self.assertEqual(result["requests"], 0)

    def test_reused_worker_and_overlapping_distinct_callers(self):
        parent, workers = good_trace()
        parent2 = parent.replace("start_ns=100", "start_ns=210")
        _, original = good_trace()
        child = bench.PREFIX + "phase=child" + original[222].split(bench.PREFIX + "phase=child")[1]
        workers[222] += child.replace("sequence=1", "sequence=2").replace("start_ns=120", "start_ns=220")
        third_parent = parent.replace("pid=222", "pid=223").replace("worker=222", "worker=223").replace("thread=33", "thread=34")
        workers[223] = original[222].replace("pid=222", "pid=223")
        result = bench.parse_worker_profile(parent + parent2 + third_parent, workers, parent_pid=111)
        self.assertEqual((result["requests"], result["workers"], result["peak_concurrent_parent_requests"]), (3, 2, 2))

    def test_rejects_parent_corruption(self):
        parent, workers = good_trace()
        for before, after in (
            ("pid=111", "pid=999"), ("ok=1", "ok=0"), ("total_ns=100", "total_ns=99"),
            ("thread=33", "thread=0"), ("response_bytes=128", "response_bytes=0"),
            ("stage=0", "stage=1"), ("request_bytes=64", "request_bytes=65"),
            ("serialize_ns=5", "serialize_ns=-5"),
        ):
            with self.subTest(change=after), self.assertRaises(ValueError):
                bench.parse_worker_profile(parent.replace(before, after), workers, parent_pid=111)

    def test_rejects_child_corruption(self):
        parent, workers = good_trace()
        for before, after in (
            ("sequence=1", "sequence=2"), ("pid=222", "pid=223"), ("sent=1", "sent=0"),
            ("ok=1", "ok=0"), ("service_ns=55", "service_ns=54"),
            ("start_ns=120", "start_ns=99"), ("stage=0", "stage=1"),
            ("requested_qos=17", "requested_qos=21"),
        ):
            with self.subTest(change=after), self.assertRaises(ValueError):
                bench.parse_worker_profile(parent, {222: workers[222].replace(before, after)})

    def test_missing_and_duplicate_records(self):
        parent, workers = good_trace()
        lines = workers[222].splitlines(True)
        for text in ("".join(lines[1:]), "".join(lines[:-1]), workers[222] + lines[-1],
                     lines[0] + workers[222]):
            with self.subTest(text=text), self.assertRaises(ValueError):
                bench.parse_worker_profile(parent, {222: text})
        with self.assertRaises(ValueError):
            bench.parse_worker_profile(parent + parent, workers)
        with self.assertRaises(ValueError):
            bench.parse_worker_profile(parent, {})

    def test_interleaved_and_unknown_fields(self):
        parent, workers = good_trace()
        for broken in (parent.replace(bench.PREFIX, "dyld[222]: " + bench.PREFIX),
                       parent.replace("stage=0", "stage=0 stage=0"),
                       parent.replace("stage=0", "extra=0"),
                       parent.replace("phase=parent", "phase=unknown"),
                       parent.replace("bytes=64\n", "bytes=64dyld[222]\n", 1)):
            with self.subTest(text=broken), self.assertRaises(ValueError):
                bench.parse_worker_profile(broken, workers)

    def test_shared_worker_thread_and_overlapping_calls_rejected(self):
        parent, workers = good_trace()
        child = bench.PREFIX + "phase=child" + workers[222].split(bench.PREFIX + "phase=child")[1]
        workers[222] += child.replace("sequence=1", "sequence=2").replace("start_ns=120", "start_ns=220")
        for second in (parent.replace("start_ns=100", "start_ns=210").replace("thread=33", "thread=44"),
                       parent.replace("start_ns=100", "start_ns=150")):
            with self.assertRaises(ValueError):
                bench.parse_worker_profile(parent + second, workers)

    def test_actual_production_format_fields_match_parser(self):
        patch = (ROOT / "patches/kosmickrisp/0122-msc-worker-qos-and-profiling.patch").read_text()
        added = "\n".join(line[1:] for line in patch.splitlines()
                          if line.startswith("+") and not line.startswith("+++"))
        helper = (ROOT / "tools/msc_compile_worker.c").read_text()
        formats = []
        for source in (added, helper):
            for match in re.finditer(r'fprintf\(stderr,\s*((?:"(?:[^"\\]|\\.)*"\s*)+)', source):
                value = "".join(ast.literal_eval(part) for part in re.findall(
                    r'"(?:[^"\\]|\\.)*"', match[1]))
                if value.startswith(bench.PREFIX):
                    formats.append(value)
        self.assertEqual(len(formats), 4)
        self.assertEqual({re.search(r"phase=(\w+)", text)[1] for text in formats}, set(bench.FIELDS))
        for text in formats:
            phase = re.search(r"phase=(\w+)", text)[1]
            keys = set(re.findall(r"(\w+)=%", text))
            self.assertEqual(keys, bench.FIELDS[phase])


class PlanTests(unittest.TestCase):
    def setUp(self):
        self.paths = dict(isolated_driver="/results/build18/driver",
                          build17_driver="/results/build17/driver", converter="/sdk/libmetalirconverter.dylib",
                          replay="/results/fossilize-replay", corpus="/results/warframe.foz",
                          output="/repo/build/results/b1-quiet")

    def test_balanced_default_matrix_and_distinct_profile_appendix(self):
        rows = bench.make_rows(self.paths)
        self.assertEqual(len(rows), 80)
        speed = [row for row in rows if not row["profile"]]
        profile = [row for row in rows if row["profile"]]
        self.assertEqual(len(speed), 72)
        self.assertEqual(len(profile), 8)
        self.assertEqual({row["arm"] for row in profile}, {"isolated-msc"})
        self.assertEqual({row["workers"] for row in rows}, set(bench.WORKERS))
        for repetition in (1, 2, 3):
            for workers in bench.WORKERS:
                group = [row for row in speed if row["repetition"] == repetition and row["workers"] == workers]
                self.assertEqual(len(group), 6)
                self.assertEqual({(row["arm"], row["phase"]) for row in group},
                                 {(arm, phase) for arm in bench.ARMS for phase in ("cold", "warm")})

    def test_warm_pairs_share_only_their_own_nonce_and_caches(self):
        rows = bench.make_rows(self.paths)
        nonces, caches = set(), set()
        for cold, warm in zip(rows[::2], rows[1::2]):
            self.assertEqual((cold["phase"], warm["phase"]), ("cold", "warm"))
            self.assertEqual(cold["nonce"], warm["nonce"])
            self.assertEqual(cold["cache"], warm["cache"])
            self.assertNotIn(cold["nonce"], nonces)
            self.assertNotIn(cold["cache"], caches)
            nonces.add(cold["nonce"])
            caches.add(cold["cache"])
            for row in (cold, warm):
                env = row["environment"]
                self.assertNotIn(":", env["VK_DRIVER_FILES"])
                self.assertTrue(env["DYLD_LIBRARY_PATH"].startswith(row["driver"] + "/lib:"))
                self.assertNotIn("/opt/homebrew/lib", env["DYLD_LIBRARY_PATH"])
                self.assertEqual(env["LIMEN_KK_MSC_COMPARE"], "1")
                self.assertEqual(env["LIMEN_KK_MSC_WORKER_PROFILE"], str(int(row["profile"])))
                self.assertEqual(row["command"], [self.paths["replay"], "--num-threads",
                                                  str(row["workers"]), self.paths["corpus"]])

    def test_rotated_order(self):
        rows = bench.make_rows(self.paths)
        first_arms = [next(row["arm"] for row in rows if row["repetition"] == r and row["workers"] == 16)
                      for r in (1, 2, 3)]
        self.assertEqual(set(first_arms), set(bench.ARMS))

    def test_run_refuses_without_approval_before_opening_plan(self):
        args = type("Args", (), dict(quiet_approved=False, approval_note=None))()
        with self.assertRaisesRegex(RuntimeError, "explicit user Quiet approval"):
            bench.run(args, ROOT)

    def test_pending_candidate_refused_before_any_process(self):
        plan = mock.Mock()
        plan.read_text.return_value = json.dumps(dict(candidate_identity_pending=["driver"]))
        args = type("Args", (), dict(quiet_approved=True, approval_note="unit-test only", plan=plan))()
        with mock.patch.object(bench.subprocess, "Popen") as process:
            with self.assertRaisesRegex(RuntimeError, "candidate identity pending"):
                bench.run(args, ROOT)
            process.assert_not_called()


class CorpusAccountingTests(unittest.TestCase):
    def test_selected_corpus_and_exact_guest_profile_control_acceptance(self):
        import struct
        import tempfile

        def entry(tag, key, flags):
            section = "graphicsPipelines" if tag == 6 else "computePipelines"
            payload = json.dumps({section: {f"{key:016x}": {"flags": flags}}}).encode()
            return (f"{tag:024x}{key:016x}".encode()
                    + struct.pack("<IIII", len(payload), 1, 0, len(payload)) + payload)

        with self.assertRaisesRegex(RuntimeError, "profile and registry are required"):
            bench.captured_profile({})
        guest_profile = {"capture_sha256": "a" * 64}
        proof = dict(schema=1, capture_sha256=guest_profile["capture_sha256"], game="warframe",
                     vkCreateDevice_result=0, exact_features=True, exact_extensions=True)
        marker = "LIMEN_MSC_GUEST_PROFILE " + json.dumps(proof) + "\n"
        partial = "LIMEN_MSC_GUEST_PROFILE " + json.dumps(dict(proof, exact_extensions=False)) + "\n"
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            corpus = root / "selected.foz"
            corpus.write_bytes(b"\x81FOSSILIZEDB\0\0\0\x06"
                               + b"".join(entry(6, key, 0x800) for key in range(1, 21))
                               + entry(6, 21, 0) + entry(6, 22, 0) + entry(7, 23, 0))
            classes = bench.corpus_pipeline_classes(corpus)
            self.assertEqual({kind: len(values) for kind, values in classes.items()},
                             {"graphics": 22, "compute": 1})
            cases = (
                ("complete", 22, 1, 22, 1, "", marker),
                ("failed-executable", 21, 1, 22, 1,
                 "Fossilize ERROR: Failed to create graphics pipeline for hash 0x15.\n", marker),
                ("stale-totals", 5546, 79, 5546, 79, "", marker),
                ("missing-profile", 22, 1, 22, 1, "", ""),
                ("mismatched-profile", 22, 1, 22, 1, "", marker.replace("a" * 64, "b" * 64)),
                ("partial-extensions", 22, 1, 22, 1, "", partial),
            )
            for name, graphics, compute, total_graphics, total_compute, failure, profile_marker in cases:
                with self.subTest(name):
                    trace = (
                        f"Fossilize INFO: Playing back {graphics} graphics pipelines took 1.0 s\n"
                        f"Fossilize INFO: Playing back {compute} compute pipelines took 0.1 s\n"
                        f"Fossilize INFO:   graphics pipelines: {total_graphics}\n"
                        f"Fossilize INFO:   compute pipelines: {total_compute}\n"
                        "Fossilize INFO: Playing back 99999 shader modules took 2.0 s\n"
                        "LIMEN_KK_SHADER_COMPILER path=msc\n"
                        "LIMEN_TEST_COLD_SOURCE:tag=synthetic:\n" + failure + profile_marker)

                    def replay_stub(command, *, stderr, **kwargs):
                        stderr.write(trace)
                        stderr.flush()
                        return mock.Mock(pid=123, wait=mock.Mock(return_value=0))

                    row = dict(name=name, arm="build17-msc", mode="msc", phase="cold",
                               driver=str(root / "driver"), cache=str(root / "caches" / name),
                               environment={"LIMEN_KK_MSC_DYLIB": str(root / "converter")},
                               command=["stub-replay", str(corpus)], nonce="synthetic", profile=False)
                    with mock.patch.object(bench, "preflight", return_value={}), \
                         mock.patch.object(bench, "verify_loaded_libraries", return_value={"verified": True}), \
                         mock.patch.object(bench.subprocess, "Popen", side_effect=replay_stub):
                        result = bench.execute_row(row, root, root, classes, guest_profile)
                    self.assertEqual(result["complete"], name == "complete")
                    self.assertEqual(result["speed_eligible"], name == "complete")
                    self.assertEqual(result["coverage_gate"], name == "complete")
                    self.assertEqual(result["guest_profile"]["verified"],
                                     name not in ("missing-profile", "mismatched-profile", "partial-extensions"))
                    self.assertNotIn("created_fraction", result)
                    self.assertIsNone(result["native_shader_conversion_coverage"])
                    if name == "failed-executable":
                        self.assertGreater(result["creation_object_fraction"], .95)
                        self.assertEqual(result["minimum_class_creation_fraction"], .5)
                    elif name == "stale-totals":
                        self.assertIsNone(result["creation_object_fraction"])
                        self.assertIsNone(result["minimum_class_creation_fraction"])
                    else:
                        self.assertEqual(result["minimum_class_creation_fraction"], 1.0)
                        self.assertEqual(
                            {key: value["expected"] for key, value
                             in result["coverage_by_pipeline_class"].items()},
                            {"graphics_library": 20, "graphics_pipeline": 2, "compute_pipeline": 1})


class AcceptanceTests(unittest.TestCase):
    def rows(self):
        return [dict(arm=arm, phase=phase, workers=16, repetition=r, speed_eligible=True,
                     wall_seconds={"isolated-msc": 60, "build17-msc": 59, "msl": 86}[arm])
                for r in (1, 2, 3) for phase in ("cold", "warm") for arm in bench.ARMS]

    def test_complete_pairs_pass(self):
        self.assertTrue(all(row["accepted"] for row in bench.speed_summary(self.rows()).values()))

    def test_incomplete_or_profile_only_cannot_pass(self):
        rows = self.rows()
        rows[0]["speed_eligible"] = False
        self.assertFalse(bench.speed_summary(rows)["cold"]["accepted"])

    def test_single_slower_pair_fails_despite_fast_median(self):
        rows = self.rows()
        rows[0]["wall_seconds"] = 87
        self.assertFalse(bench.speed_summary(rows)["cold"]["accepted"])

    def test_insufficient_margin_fails(self):
        rows = self.rows()
        for row in rows:
            if row["arm"] == "isolated-msc":
                row["wall_seconds"] = 80
        self.assertFalse(bench.speed_summary(rows)["cold"]["accepted"])


if __name__ == "__main__":
    unittest.main()
