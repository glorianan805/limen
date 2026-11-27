#!/usr/bin/env python3
"""Checks for measurement boundaries that could otherwise hide a gameplay stall."""
import tempfile
from pathlib import Path
import unittest
from unittest.mock import patch

import msc_warframe_measurement as measurement
from msc_warframe_measurement import complete_segment, presentations, snapshot


def event(frame, seconds, path="metal"):
    return (f"presentation completed: path={path}, frame={frame}, drawable={frame+50}, "
            f"flush_to_present_callback_us=2000, drawable_presented_time_seconds={seconds:.9f}\n")


class MeasurementTests(unittest.TestCase):
    def test_partial_boundary_lines_are_excluded_and_counted(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "host.log"
            path.write_bytes(b"before\nunfinished")
            before = snapshot(path)
            with path.open("ab") as stream:
                stream.write(b" tail\nwhole\npartial")
            after = snapshot(path)
            with path.open("ab") as stream:
                stream.write(b" after-finish\n")
            raw, detail = complete_segment(path, before, after)
            self.assertEqual(raw, b"whole\n")
            self.assertEqual(detail["leading_partial_bytes"], len(b" tail\n"))
            self.assertEqual(detail["trailing_partial_bytes"], len(b"partial"))

    def test_file_replacement_and_truncation_fail_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "host.log"
            path.write_bytes(b"one\ntwo\n")
            after = snapshot(path)
            before = {**after, "offset": 0, "inode": after["inode"] + 1}
            with self.assertRaisesRegex(ValueError, "identity changed"):
                complete_segment(path, before, after)
            before = {**after, "offset": 0}
            path.write_bytes(b"")
            with self.assertRaisesRegex(ValueError, "truncated"):
                complete_segment(path, before, after)

    def test_streams_gaps_and_duplicates_do_not_manufacture_intervals(self):
        parsed = presentations({
            "stderr.log": event(1, 1) + event(2, 1.01) + event(2, 1.01)
                          + event(4, 1.5) + event(5, 1.57)
                          + event(100, 2, "cpu") + event(101, 2.06, "cpu"),
            "stdout.log": event(1, 10) + event(2, 10.005)})
        self.assertEqual(parsed["duplicate_events"], 1)
        self.assertEqual(len(parsed["streams"]), 3)
        self.assertEqual(parsed["interval_count"], 4)
        self.assertEqual(parsed["intervals_over_50_ms"], 2)
        self.assertAlmostEqual(parsed["longest_interval_ms"], 70)
        self.assertAlmostEqual(parsed["frame_interval_p50_ms"], 10)
        self.assertEqual(sum(row["frame_id_gaps"] for row in parsed["streams"]), 1)
        self.assertEqual(sum(row["skipped_frame_ids"] for row in parsed["streams"]), 1)
        self.assertFalse(parsed["streams"][0]["trace_continuity_complete"])
        self.assertEqual(parsed["streams"][0]["longest_gap_between_observed_presentations_ms"], 490)

    def test_reused_ids_with_new_times_are_resets_not_duplicates(self):
        parsed = presentations({"stderr.log": event(1, 1) + event(2, 1.01)
                                + event(1, 10) + event(2, 10.01)})
        self.assertEqual(parsed["duplicate_events"], 0)
        self.assertEqual(parsed["interval_count"], 2)
        stream = parsed["streams"][0]
        self.assertFalse(stream["trace_continuity_complete"])
        self.assertEqual(stream["resets_or_repeated_frame_ids"], 1)
        self.assertEqual(stream["longest_gap_between_observed_presentations_ms"], 8990)

    def test_rotation_between_path_stat_and_open_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "host.log"
            replacement = Path(directory) / "replacement.log"
            path.write_bytes(b"original\n")
            old = snapshot(path)
            replacement.write_bytes(b"replaced\n")
            replacement.replace(path)
            with patch.object(measurement, "snapshot", return_value=old):
                with self.assertRaisesRegex(ValueError, "identity changed while opening"):
                    complete_segment(path, {**old, "offset": 0}, old)

    def test_unpresented_and_reversed_timestamps_are_not_intervals(self):
        parsed = presentations({"stderr.log": event(1, 0) + event(2, 1)
                                + event(3, .5) + event(4, .5) + event(5, .51)})
        self.assertEqual(parsed["interval_count"], 1)
        self.assertEqual(parsed["streams"][0]["nonpositive_or_reversed_pairs"], 3)
        self.assertAlmostEqual(parsed["longest_interval_ms"], 10)

    def test_empty_evidence_stays_unmeasured(self):
        parsed = presentations({"stderr.log": ""})
        self.assertEqual(parsed["interval_count"], 0)
        self.assertIsNone(parsed["frame_interval_p99_ms"])
        self.assertIsNone(parsed["fraction_over_50_ms"])


if __name__ == "__main__":
    unittest.main()
